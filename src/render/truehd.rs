//! Port of AetherEngine's `TrueHDObjectAudioDecoder` over LibTrueHD (linked as the Rust crate it
//! is built from, same tag as the TrueHD.xcframework AetherEngine 7.78.0 resolves: 3.2.0).

use super::decoder::ObjectDecoder;
use super::hold::MetadataHold;
use super::layout::{DecodedBlock, Bed, ElementState, MetadataUpdate, Role, Speaker, swift_max_f32};
use super::trace;
use anyhow::anyhow;
use truehd_atmos::types as t;
use truehd_atmos::*;

pub struct TrueHDDecoder {
    handle: *mut TrueHDAtmosDecoder,
    roles: Vec<Role>,
    roles_serial: Option<u32>,
    bed_roles: Vec<Role>,
    bed_roles_serial: Option<u32>,
    self_resets: usize,
    hold: MetadataHold,
}

unsafe impl Send for TrueHDDecoder {}

impl Drop for TrueHDDecoder {
    fn drop(&mut self) { unsafe { truehd_atmos_decoder_destroy(self.handle) } }
}

impl TrueHDDecoder {
    pub fn new() -> anyhow::Result<Self> {
        let handle = truehd_atmos_decoder_create(t::PRESENTATION_HIGHEST);
        if handle.is_null() { return Err(anyhow!("TrueHDObjectAudioDecoder: create failed")); }
        unsafe {
            truehd_atmos_decoder_set_bed_companion(handle, true);
            truehd_atmos_decoder_set_ignore_interpolation(handle, true);
        }
        Ok(TrueHDDecoder { handle, roles: vec![], roles_serial: None, bed_roles: vec![], bed_roles_serial: None, self_resets: 0, hold: MetadataHold::new() })
    }

    pub fn version() -> String {
        unsafe { std::ffi::CStr::from_ptr(truehd_atmos_version_string()) }.to_string_lossy().into_owned()
    }

    fn error(&self, status: i32) -> anyhow::Error {
        let msg = unsafe { truehd_atmos_decoder_last_error(self.handle) };
        let msg = if msg.is_null() { String::new() } else { unsafe { std::ffi::CStr::from_ptr(msg) }.to_string_lossy().into_owned() };
        anyhow!("TrueHDObjectAudioDecoder: status {status} {msg}")
    }

    fn pull(&mut self) -> anyhow::Result<Option<(DecodedBlock, Option<Vec<Option<ElementState>>>)>> {
        let mut block: t::Block = unsafe { std::mem::zeroed() };
        let status = unsafe { truehd_atmos_decoder_pull(self.handle, &mut block) };
        if status == t::NEED_MORE_DATA { return Ok(None); }
        if status == t::ERR_PANIC {
            let e = self.error(status);
            self.reset();
            self.self_resets += 1;
            trace::log(|| "truehd self-reset (pull panic)".into());
            return Err(e);
        }
        if status != t::OK { return Err(self.error(status)); }
        let channels = block.channel_count as usize;
        let frames = block.frame_count as usize;
        if self.roles_serial != Some(block.layout_serial) {
            self.roles_serial = Some(block.layout_serial);
            self.roles = (0..channels).map(|c| role_for_speaker(unsafe { *block.speakers.add(c) })).collect();
        }
        let planes: Vec<Vec<f32>> = (0..channels).map(|c| unsafe { std::slice::from_raw_parts(*block.channels.add(c), frames) }.to_vec()).collect();
        let mut bed = None;
        let bed_channels = block.bed_channel_count as usize;
        if bed_channels > 0 && !block.bed_channels.is_null() && !block.bed_speakers.is_null() {
            if self.bed_roles_serial != Some(block.layout_serial) || self.bed_roles.len() != bed_channels {
                self.bed_roles_serial = Some(block.layout_serial);
                self.bed_roles = (0..bed_channels).map(|c| role_for_speaker(unsafe { *block.bed_speakers.add(c) })).collect();
            }
            let bed_planes = (0..bed_channels).map(|c| unsafe { std::slice::from_raw_parts(*block.bed_channels.add(c), frames) }.to_vec()).collect();
            bed = Some(Bed { roles: self.bed_roles.clone(), planes: bed_planes, folds: vec![] });
        }
        let mut updates = Vec::new();
        let mut first_states = None;
        if block.flags & t::BLOCK_METADATA_UPDATED != 0 && !block.metadata.is_null() {
            let md = unsafe { &*block.metadata };
            let count = (md.element_count as usize).min(channels);
            for u in 0..md.update_count as usize {
                let update = unsafe { &*md.updates.add(u) };
                let el = |e: usize| unsafe { &*update.elements.add(e) };
                if u == 0 { first_states = Some((0..count).map(|e| Some(point_source(el(e)))).collect()); }
                let states = (0..count).map(|e| if el(e).flags & t::EL_CHANGED != 0 { Some(point_source(el(e))) } else { None }).collect();
                updates.push(MetadataUpdate { frame_offset: update.frame_offset as usize, states });
            }
        }
        Ok(Some((DecodedBlock {
            sample_rate: block.sample_rate, frame_count: frames,
            input_frame_offset: block.input_frame_offset as i64,
            configuration_generation: block.layout_serial as i64,
            is_discontinuity: block.flags & t::BLOCK_DISCONTINUITY != 0,
            roles: self.roles.clone(), planes, updates, bed,
        }, first_states)))
    }
}

impl ObjectDecoder for TrueHDDecoder {
    fn push(&mut self, bytes: &[u8]) -> anyhow::Result<()> {
        if bytes.is_empty() { return Ok(()); }
        let status = unsafe { truehd_atmos_decoder_push(self.handle, bytes.as_ptr(), bytes.len(), i64::MIN) };
        if status == t::ERR_PANIC {
            let e = self.error(status);
            self.reset();
            self.self_resets += 1;
            trace::log(|| "truehd self-reset (push panic)".into());
            return Err(e);
        }
        if status != t::OK { return Err(self.error(status)); }
        Ok(())
    }

    fn next_block(&mut self) -> anyhow::Result<Option<DecodedBlock>> {
        loop {
            if let Some(released) = self.hold.next_released() { return Ok(Some(released)); }
            let Some((block, first)) = self.pull()? else { return Ok(None) };
            if let Some(b) = self.hold.admit(block, first) { return Ok(Some(b)); }
        }
    }

    fn reset(&mut self) {
        unsafe { truehd_atmos_decoder_reset(self.handle) };
        self.hold.arm();
    }

    fn release_held_blocks(&mut self) { self.hold.release_all(); }
    fn self_reset_count(&self) -> usize { self.self_resets }
}

/// `TrueHDObjectAudioDecoder.role(forSpeaker:)`.
pub fn role_for_speaker(code: u8) -> Role {
    match code {
        3 | 23 => Role::Lfe,
        0 => Role::Bed(Speaker::Left), 1 => Role::Bed(Speaker::Right), 2 => Role::Bed(Speaker::Center),
        4 => Role::Bed(Speaker::SideLeft), 5 => Role::Bed(Speaker::SideRight),
        14 => Role::Bed(Speaker::RearLeft), 15 => Role::Bed(Speaker::RearRight),
        20 => Role::Bed(Speaker::WideLeft), 21 => Role::Bed(Speaker::WideRight),
        6 => Role::Bed(Speaker::TopFrontLeft), 7 => Role::Bed(Speaker::TopFrontRight),
        8 => Role::Bed(Speaker::TopMiddleLeft), 9 => Role::Bed(Speaker::TopMiddleRight),
        10 => Role::Bed(Speaker::TopRearLeft), 11 => Role::Bed(Speaker::TopRearRight),
        12 => Role::Fixed([0.25, 0.0, 0.0]), 13 => Role::Fixed([0.75, 0.0, 0.0]),
        16 => Role::Fixed([0.5, 1.0, 0.0]),
        18 => Role::Fixed(Speaker::SideLeft.position()), 19 => Role::Fixed(Speaker::SideRight.position()),
        17 => Role::Fixed([0.5, 0.5, 1.0]), 22 => Role::Fixed([0.5, 0.25, 1.0]),
        _ => Role::Object,
    }
}

/// `TrueHDObjectAudioDecoder.pointSource(for:)`.
fn point_source(e: &t::Element) -> ElementState {
    let active = e.flags & t::EL_ACTIVE != 0;
    let p = if e.kind == t::ELEMENT_ISF { [0.5f32, 0.5, 0.5] } else { e.position };
    ElementState { position: [p[0], p[1], swift_max_f32(0.0, p[2])], gain: if active { e.gain } else { 0.0 } }
}
