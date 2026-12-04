//! Choosing and driving a renderer for one audio track.
use crate::ffi::sys;
use crate::render::bridge::Bridge;
use crate::render::decoder::ObjectDecoder;
use crate::render::dtsx::{DtsxDecoder, Verdict};
use crate::render::layout::Layout;
use crate::render::truehd::TrueHDDecoder;
use anyhow::bail;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ObjectCodec { TrueHD, Dtsx }

impl ObjectCodec {
    pub fn from_codec_id(id: sys::AVCodecID) -> Option<ObjectCodec> {
        match id {
            sys::AVCodecID::AV_CODEC_ID_TRUEHD => Some(ObjectCodec::TrueHD),
            sys::AVCodecID::AV_CODEC_ID_DTS => Some(ObjectCodec::Dtsx),
            _ => None,
        }
    }
    pub fn parse(s: &str) -> Option<ObjectCodec> {
        match s { "truehd" => Some(ObjectCodec::TrueHD), "dtsx" | "dts" => Some(ObjectCodec::Dtsx), _ => None }
    }
    pub fn name(self) -> &'static str { match self { ObjectCodec::TrueHD => "truehd", ObjectCodec::Dtsx => "dtsx" } }
}

/// The layout the bed is rendered in: DTS:X renders into `dtsxBed` (7.1.4 for layouts that cannot
/// carry it one to one), TrueHD into the requested layout.
pub fn render_layout(codec: ObjectCodec, requested: Layout) -> Layout {
    match codec { ObjectCodec::TrueHD => requested, ObjectCodec::Dtsx => requested.dtsx_bed() }
}

/// Decides whether the first packets of a DTS-HD track are DTS:X Aether renders, as
/// `HLSVideoEngine.dtsxVerdict` does (512 packets / 24 MiB budget), and returns the decoder reset
/// for the bridge.
pub fn dtsx_decoder_for<'a>(head: impl Iterator<Item = &'a [u8]>) -> anyhow::Result<DtsxDecoder> {
    let mut dec = DtsxDecoder::new()?;
    let mut verdict = None;
    let mut held = 0usize;
    for (i, p) in head.enumerate() {
        held += p.len();
        if i >= 512 || held > 24 << 20 { break; }
        verdict = dec.verdict(p);
        if verdict.is_some() { break; }
    }
    match verdict {
        Some(Verdict::Renders(_)) => { dec.reset(); Ok(dec) }
        Some(Verdict::Refused(why)) => bail!("not DTS:X this renderer renders: {why}"),
        None => bail!("no DTS:X verdict within the first 512 packets / 24 MiB"),
    }
}

pub fn new_bridge(codec: ObjectCodec, layout: Layout, dtsx: Option<DtsxDecoder>) -> anyhow::Result<Bridge> {
    let decoder: Box<dyn ObjectDecoder> = match codec {
        ObjectCodec::TrueHD => Box::new(TrueHDDecoder::new()?),
        ObjectCodec::Dtsx => Box::new(match dtsx { Some(d) => d, None => DtsxDecoder::new()? }),
    };
    Ok(Bridge::new(render_layout(codec, layout), decoder))
}
