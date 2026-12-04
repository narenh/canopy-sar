//! An FFmpeg demuxer over a `ByteSource`.
use super::io::ByteSource;
use crate::ffi::{self, sys};
use anyhow::{anyhow, bail};
use std::ffi::c_void;

struct IoState { src: Box<dyn ByteSource>, pos: u64 }

unsafe extern "C" fn read_cb(opaque: *mut c_void, buf: *mut u8, size: i32) -> i32 {
    let st = unsafe { &mut *(opaque as *mut IoState) };
    let out = unsafe { std::slice::from_raw_parts_mut(buf, size as usize) };
    match st.src.read_at(st.pos, out) {
        Ok(0) => ffi::AVERROR_EOF,
        Ok(n) => { st.pos += n as u64; n as i32 }
        Err(e) => { log::warn!("source read at {} failed: {e}", st.pos); ffi::averror(5) }
    }
}

unsafe extern "C" fn seek_cb(opaque: *mut c_void, offset: i64, whence: i32) -> i64 {
    let st = unsafe { &mut *(opaque as *mut IoState) };
    const AVSEEK_SIZE: i32 = 0x10000;
    match whence & !0x20000 {
        AVSEEK_SIZE => st.src.size() as i64,
        0 => { st.pos = offset as u64; offset }
        1 => { st.pos = (st.pos as i64 + offset) as u64; st.pos as i64 }
        2 => { st.pos = (st.src.size() as i64 + offset) as u64; st.pos as i64 }
        _ => -1,
    }
}

#[allow(dead_code)]
pub struct Packet { pub stream: usize, pub pts: i64, pub dts: i64, pub duration: i64, pub pos: i64, pub key: bool, pub data: Vec<u8> }

pub struct Demuxer {
    pub fmt: *mut sys::AVFormatContext,
    avio: *mut sys::AVIOContext,
    state: *mut IoState,
    pkt: *mut sys::AVPacket,
}
unsafe impl Send for Demuxer {}

impl Drop for Demuxer {
    fn drop(&mut self) {
        unsafe {
            sys::av_packet_free(&mut self.pkt);
            sys::avformat_close_input(&mut self.fmt);
            if !self.avio.is_null() {
                sys::av_freep(&mut (*self.avio).buffer as *mut *mut u8 as *mut c_void);
                sys::avio_context_free(&mut self.avio);
            }
            drop(Box::from_raw(self.state));
        }
    }
}

impl Demuxer {
    /// Opens and probes. `probe` false skips avformat_find_stream_info (the header is enough for
    /// Matroska and MP4).
    pub fn open(src: Box<dyn ByteSource>, probe: bool) -> anyhow::Result<Self> { Self::open_with(src, probe, false) }

    /// `noparse`: packets exactly as the container stores them. FFmpeg's TrueHD parser, which
    /// Matroska enables, re-frames from the first major sync after a seek and stamps that access
    /// unit with the PTS of the first (dropped) one, putting the audio up to ~100 ms late.
    pub fn open_with(src: Box<dyn ByteSource>, probe: bool, noparse: bool) -> anyhow::Result<Self> {
        unsafe {
            let state = Box::into_raw(Box::new(IoState { src, pos: 0 }));
            const BUF: usize = 1 << 18;
            let buffer = sys::av_malloc(BUF) as *mut u8;
            let avio = sys::avio_alloc_context(buffer, BUF as i32, 0, state as *mut c_void, Some(read_cb), None, Some(seek_cb));
            let mut fmt = sys::avformat_alloc_context();
            (*fmt).pb = avio;
            (*fmt).flags |= sys::AVFMT_FLAG_CUSTOM_IO as i32;
            if noparse { (*fmt).flags |= sys::AVFMT_FLAG_NOPARSE as i32; }
            let r = sys::avformat_open_input(&mut fmt, std::ptr::null(), std::ptr::null(), std::ptr::null_mut());
            let mut d = Demuxer { fmt, avio, state, pkt: sys::av_packet_alloc() };
            if r < 0 { d.fmt = std::ptr::null_mut(); bail!("avformat_open_input: {}", ffi::err_text(r)); }
            if probe {
                let r = sys::avformat_find_stream_info(d.fmt, std::ptr::null_mut());
                if r < 0 { bail!("avformat_find_stream_info: {}", ffi::err_text(r)); }
            }
            Ok(d)
        }
    }

    pub fn stream(&self, i: usize) -> &sys::AVStream {
        unsafe { &**(*self.fmt).streams.add(i) }
    }
    pub fn stream_ptr(&self, i: usize) -> *mut sys::AVStream { unsafe { *(*self.fmt).streams.add(i) } }
    pub fn nb_streams(&self) -> usize { unsafe { (*self.fmt).nb_streams as usize } }
    pub fn codecpar(&self, i: usize) -> &sys::AVCodecParameters { unsafe { &*self.stream(i).codecpar } }
    pub fn time_base(&self, i: usize) -> sys::AVRational { self.stream(i).time_base }

    /// Only these streams produce packets.
    pub fn select(&mut self, keep: &[usize]) {
        for i in 0..self.nb_streams() {
            unsafe { (*self.stream_ptr(i)).discard = if keep.contains(&i) { sys::AVDiscard::AVDISCARD_DEFAULT } else { sys::AVDiscard::AVDISCARD_ALL }; }
        }
    }

    pub fn read(&mut self) -> anyhow::Result<Option<Packet>> {
        unsafe {
            let r = sys::av_read_frame(self.fmt, self.pkt);
            if r == ffi::AVERROR_EOF { return Ok(None); }
            if r < 0 { return Err(anyhow!("av_read_frame: {}", ffi::err_text(r))); }
            let p = &*self.pkt;
            let data = if p.size > 0 { std::slice::from_raw_parts(p.data, p.size as usize).to_vec() } else { Vec::new() };
            let out = Packet { stream: p.stream_index as usize, pts: p.pts, dts: p.dts, duration: p.duration, pos: p.pos,
                key: p.flags & sys::AV_PKT_FLAG_KEY as i32 != 0, data };
            sys::av_packet_unref(self.pkt);
            Ok(Some(out))
        }
    }

    /// Seek so the next packets of `stream` start at or before `ts` (stream time base).
    pub fn seek(&mut self, stream: usize, ts: i64) -> anyhow::Result<()> { self.seek_flags(stream, ts, false) }

    /// `any`: land on the index entry at or before `ts` without waiting for a keyframe of `stream`
    /// (used to position another stream's reader by the video index).
    pub fn seek_flags(&mut self, stream: usize, ts: i64, any: bool) -> anyhow::Result<()> {
        let flags = sys::AVSEEK_FLAG_BACKWARD as i32 | if any { sys::AVSEEK_FLAG_ANY as i32 } else { 0 };
        let r = unsafe { sys::av_seek_frame(self.fmt, stream as i32, ts, flags) };
        if r < 0 { bail!("av_seek_frame: {}", ffi::err_text(r)); }
        Ok(())
    }

    pub fn format_name(&self) -> String {
        unsafe { std::ffi::CStr::from_ptr((*(*self.fmt).iformat).name) }.to_string_lossy().into_owned()
    }

    pub fn duration_us(&self) -> i64 { unsafe { (*self.fmt).duration } }
    pub fn start_time_us(&self) -> i64 { unsafe { (*self.fmt).start_time } }
}

pub fn rescale(ts: i64, from: sys::AVRational, to: sys::AVRational) -> i64 {
    unsafe { sys::av_rescale_q(ts, from, to) }
}
pub const TB48K: sys::AVRational = sys::AVRational { num: 1, den: 48_000 };
