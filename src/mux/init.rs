//! The init segment (ftyp + moov), written by FFmpeg's movenc with an empty moov, plus the edit
//! list that shifts video composition times back by the reorder allowance.

use super::boxes::{children, W};
use crate::ffi::{self, sys};
use crate::render::layout::Layout;
use anyhow::{bail, Context};
use std::ffi::CString;

pub struct Init {
    pub bytes: Vec<u8>,
    /// Timescales movenc chose: video (track 1), audio (track 2).
    pub video_timescale: u32,
    #[allow(dead_code)]
    pub audio_timescale: u32,
}

/// The output channel order: FFmpeg's native order (ascending AVChannel) where the layout is a
/// named native layout, Aether's order for 9.1.6, which goes out as a custom layout because
/// FFmpeg's own `9.1.6` uses FLC/FRC instead of wides. Entries index Aether's channel order.
pub fn output_order(layout: Layout) -> Vec<usize> {
    let sp = layout.speakers();
    let mut idx: Vec<usize> = (0..sp.len()).collect();
    if layout != Layout::L916 { idx.sort_by_key(|&i| sp[i].av_channel() as i32); }
    idx
}

fn set_layout(par: &mut sys::AVCodecParameters, layout: Layout) -> anyhow::Result<()> {
    let sp = layout.speakers();
    let order = output_order(layout);
    unsafe {
        if layout == Layout::L916 {
            let r = sys::av_channel_layout_custom_init(&mut par.ch_layout, sp.len() as i32);
            if r < 0 { bail!("av_channel_layout_custom_init: {}", ffi::err_text(r)); }
            for (k, &i) in order.iter().enumerate() {
                (*par.ch_layout.u.map.add(k)).id = sp[i].av_channel();
            }
        } else {
            let mask = sp.iter().fold(0u64, |m, s| m | 1u64 << (s.av_channel() as u32));
            let r = sys::av_channel_layout_from_mask(&mut par.ch_layout, mask);
            if r < 0 { bail!("av_channel_layout_from_mask: {}", ffi::err_text(r)); }
        }
    }
    Ok(())
}

const fn tag(s: &[u8; 4]) -> u32 { (s[0] as u32) | (s[1] as u32) << 8 | (s[2] as u32) << 16 | (s[3] as u32) << 24 }

/// Builds the init segment. `video` is the source stream's codec parameters and time base;
/// `edit_media_time` is the video edit list's media time in the video track's timescale units
/// of `video_tb` (rescaled here).
pub fn build(video: *const sys::AVCodecParameters, video_tb: sys::AVRational, layout: Layout, reorder_allowance_s: f64) -> anyhow::Result<Init> {
    unsafe {
        let mut oc: *mut sys::AVFormatContext = std::ptr::null_mut();
        let fmt = CString::new("mp4")?;
        let r = sys::avformat_alloc_output_context2(&mut oc, std::ptr::null(), fmt.as_ptr(), std::ptr::null());
        if r < 0 || oc.is_null() { bail!("avformat_alloc_output_context2: {}", ffi::err_text(r)); }
        struct Guard(*mut sys::AVFormatContext);
        impl Drop for Guard { fn drop(&mut self) { unsafe { sys::avformat_free_context(self.0); } } }
        let _g = Guard(oc);
        (*oc).strict_std_compliance = -1; // FF_COMPLIANCE_UNOFFICIAL: lets movenc write dvcC/dvvC

        let vs = sys::avformat_new_stream(oc, std::ptr::null());
        let r = sys::avcodec_parameters_copy((*vs).codecpar, video);
        if r < 0 { bail!("avcodec_parameters_copy: {}", ffi::err_text(r)); }
        let vp = &mut *(*vs).codecpar;
        vp.codec_tag = match vp.codec_id {
            sys::AVCodecID::AV_CODEC_ID_HEVC => {
                let dv5 = (0..vp.nb_coded_side_data as usize).any(|i| {
                    let sd = &*vp.coded_side_data.add(i);
                    sd.type_ == sys::AVPacketSideDataType::AV_PKT_DATA_DOVI_CONF
                        && (*(sd.data as *const sys::AVDOVIDecoderConfigurationRecord)).dv_profile == 5
                });
                if dv5 { tag(b"dvh1") } else { tag(b"hvc1") }
            }
            sys::AVCodecID::AV_CODEC_ID_H264 => tag(b"avc1"),
            _ => 0,
        };
        (*vs).time_base = video_tb;

        let as_ = sys::avformat_new_stream(oc, std::ptr::null());
        let ap = &mut *(*as_).codecpar;
        ap.codec_type = sys::AVMediaType::AVMEDIA_TYPE_AUDIO;
        ap.codec_id = sys::AVCodecID::AV_CODEC_ID_PCM_S24LE;
        ap.sample_rate = 48_000;
        ap.bits_per_coded_sample = 24;
        set_layout(ap, layout)?;
        ap.block_align = layout.channel_count() as i32 * 3;
        ap.frame_size = 1024;
        (*as_).time_base = sys::AVRational { num: 1, den: 48_000 };

        let mut pb: *mut sys::AVIOContext = std::ptr::null_mut();
        if sys::avio_open_dyn_buf(&mut pb) < 0 { bail!("avio_open_dyn_buf"); }
        (*oc).pb = pb;
        let mut opts: *mut sys::AVDictionary = std::ptr::null_mut();
        let k = CString::new("movflags")?; let v = CString::new("empty_moov+frag_custom+default_base_moof")?;
        sys::av_dict_set(&mut opts, k.as_ptr(), v.as_ptr(), 0);
        let r = sys::avformat_write_header(oc, &mut opts);
        sys::av_dict_free(&mut opts);
        sys::avio_flush(pb);
        let mut buf: *mut u8 = std::ptr::null_mut();
        let n = sys::avio_close_dyn_buf(pb, &mut buf);
        (*oc).pb = std::ptr::null_mut();
        let bytes = std::slice::from_raw_parts(buf, n.max(0) as usize).to_vec();
        sys::av_free(buf as *mut std::ffi::c_void);
        if r < 0 { bail!("movenc header: {}", ffi::err_text(r)); }
        let vts = (*vs).time_base; let ats = (*as_).time_base;
        if vts.num != 1 || ats.num != 1 { bail!("unexpected movenc timescales {}/{} {}/{}", vts.num, vts.den, ats.num, ats.den); }
        let media_time = (reorder_allowance_s * vts.den as f64).round() as u32;
        let bytes = insert_video_edit(&bytes, media_time).context("patching the edit list")?;
        Ok(Init { bytes, video_timescale: vts.den as u32, audio_timescale: ats.den as u32 })
    }
}

/// Puts `edts/elst` (one edit: whole duration, media time `media_time`) after the first trak's tkhd.
fn insert_video_edit(b: &[u8], media_time: u32) -> anyhow::Result<Vec<u8>> {
    let top = children(b, 0, b.len());
    let &(_, moov, mh, msize) = top.iter().find(|c| &c.0 == b"moov").context("no moov")?;
    let &(_, trak, th, tsize) = children(b, moov + mh, moov + msize).iter().find(|c| &c.0 == b"trak").context("no trak")?;
    let &(_, tkhd, _, tksize) = children(b, trak + th, trak + tsize).iter().find(|c| &c.0 == b"tkhd").context("no tkhd")?;
    if mh != 8 || th != 8 { bail!("64-bit box sizes in the init segment"); }
    let mut e = W::new();
    e.begin(b"edts", None).begin(b"elst", Some((0, 0))).u32(1)
        .u32(0) // segment duration: 0 = the whole (fragmented) track
        .u32(media_time).u16(1).u16(0).end().end();
    let at = tkhd + tksize;
    let mut out = Vec::with_capacity(b.len() + e.len());
    out.extend_from_slice(&b[..at]);
    out.extend_from_slice(&e.b);
    out.extend_from_slice(&b[at..]);
    let grow = e.len() as u32;
    for p in [moov, trak] {
        let s = u32::from_be_bytes(out[p..p + 4].try_into()?) + grow;
        out[p..p + 4].copy_from_slice(&s.to_be_bytes());
    }
    Ok(out)
}
