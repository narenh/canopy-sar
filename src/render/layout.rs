//! Port of AetherEngine's `SpatialSpeakerLayout` / `SpatialSpeaker` (Audio/Spatial/SpatialSpeakerLayout.swift).
//!
//! Positions are allocentric: x left (0) to right (1), y front (0) to back (1), z ear level (0) to
//! ceiling (1). Channel order is CoreAudio's for the matching `kAudioChannelLayoutTag_Atmos_*` tag.

use crate::ffi::sys::AVChannel;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Speaker {
    Left, Right, Center, Lfe,
    SurroundLeft, SurroundRight,
    SideLeft, SideRight,
    RearLeft, RearRight,
    WideLeft, WideRight,
    TopFrontLeft, TopFrontRight,
    TopMiddleLeft, TopMiddleRight,
    TopRearLeft, TopRearRight,
}

impl Speaker {
    pub fn position(self) -> [f32; 3] {
        use Speaker::*;
        match self {
            Left => [0.0, 0.0, 0.0],
            Right => [1.0, 0.0, 0.0],
            Center => [0.5, 0.0, 0.0],
            Lfe => [0.5, 0.0, 0.0],
            SurroundLeft => [0.0, 0.5, 0.0],
            SurroundRight => [1.0, 0.5, 0.0],
            SideLeft => [0.0, 0.5, 0.0],
            SideRight => [1.0, 0.5, 0.0],
            RearLeft => [0.0, 1.0, 0.0],
            RearRight => [1.0, 1.0, 0.0],
            WideLeft => [0.0, 0.25, 0.0],
            WideRight => [1.0, 0.25, 0.0],
            TopFrontLeft => [0.25, 0.25, 1.0],
            TopFrontRight => [0.75, 0.25, 1.0],
            TopMiddleLeft => [0.25, 0.5, 1.0],
            TopMiddleRight => [0.75, 0.5, 1.0],
            TopRearLeft => [0.25, 0.75, 1.0],
            TopRearRight => [0.75, 0.75, 1.0],
        }
    }

    pub fn is_lfe(self) -> bool { self == Speaker::Lfe }

    /// libavutil's channel for this position (`SpatialSpeaker.avChannel` in SpatialBedOutput.swift):
    /// what movenc writes into the `chnl` box and FFmpeg reports when it demuxes the output.
    pub fn av_channel(self) -> AVChannel {
        use Speaker::*;
        match self {
            Left => AVChannel::AV_CHAN_FRONT_LEFT,
            Right => AVChannel::AV_CHAN_FRONT_RIGHT,
            Center => AVChannel::AV_CHAN_FRONT_CENTER,
            Lfe => AVChannel::AV_CHAN_LOW_FREQUENCY,
            SurroundLeft | SideLeft => AVChannel::AV_CHAN_SIDE_LEFT,
            SurroundRight | SideRight => AVChannel::AV_CHAN_SIDE_RIGHT,
            RearLeft => AVChannel::AV_CHAN_BACK_LEFT,
            RearRight => AVChannel::AV_CHAN_BACK_RIGHT,
            WideLeft => AVChannel::AV_CHAN_WIDE_LEFT,
            WideRight => AVChannel::AV_CHAN_WIDE_RIGHT,
            TopFrontLeft => AVChannel::AV_CHAN_TOP_FRONT_LEFT,
            TopFrontRight => AVChannel::AV_CHAN_TOP_FRONT_RIGHT,
            TopMiddleLeft => AVChannel::AV_CHAN_TOP_SIDE_LEFT,
            TopMiddleRight => AVChannel::AV_CHAN_TOP_SIDE_RIGHT,
            TopRearLeft => AVChannel::AV_CHAN_TOP_BACK_LEFT,
            TopRearRight => AVChannel::AV_CHAN_TOP_BACK_RIGHT,
        }
    }

    /// FFmpeg's abbreviation, as ffprobe prints it.
    #[allow(dead_code)]
    pub fn ff_name(self) -> &'static str {
        use Speaker::*;
        match self {
            Left => "FL", Right => "FR", Center => "FC", Lfe => "LFE",
            SurroundLeft | SideLeft => "SL", SurroundRight | SideRight => "SR",
            RearLeft => "BL", RearRight => "BR", WideLeft => "WL", WideRight => "WR",
            TopFrontLeft => "TFL", TopFrontRight => "TFR", TopMiddleLeft => "TSL", TopMiddleRight => "TSR",
            TopRearLeft => "TBL", TopRearRight => "TBR",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Layout { L512, L514, L712, L714, L916 }

impl Layout {
    pub fn parse(s: &str) -> Option<Layout> {
        match s {
            "5.1.2" => Some(Layout::L512), "5.1.4" => Some(Layout::L514), "7.1.2" => Some(Layout::L712),
            "7.1.4" => Some(Layout::L714), "9.1.6" => Some(Layout::L916), _ => None,
        }
    }

    pub fn name(self) -> &'static str {
        match self { Layout::L512 => "5.1.2", Layout::L514 => "5.1.4", Layout::L712 => "7.1.2", Layout::L714 => "7.1.4", Layout::L916 => "9.1.6" }
    }

    pub fn speakers(self) -> &'static [Speaker] {
        use Speaker::*;
        match self {
            Layout::L512 => &[Left, Right, Center, Lfe, SurroundLeft, SurroundRight, TopMiddleLeft, TopMiddleRight],
            Layout::L514 => &[Left, Right, Center, Lfe, SurroundLeft, SurroundRight, TopFrontLeft, TopFrontRight, TopRearLeft, TopRearRight],
            Layout::L712 => &[Left, Right, Center, Lfe, SideLeft, SideRight, RearLeft, RearRight, TopMiddleLeft, TopMiddleRight],
            Layout::L714 => &[Left, Right, Center, Lfe, SideLeft, SideRight, RearLeft, RearRight, TopFrontLeft, TopFrontRight, TopRearLeft, TopRearRight],
            Layout::L916 => &[Left, Right, Center, Lfe, SideLeft, SideRight, RearLeft, RearRight, WideLeft, WideRight,
                              TopFrontLeft, TopFrontRight, TopMiddleLeft, TopMiddleRight, TopRearLeft, TopRearRight],
        }
    }

    pub fn channel_count(self) -> usize { self.speakers().len() }

    pub fn lfe_index(self) -> usize { self.speakers().iter().position(|s| *s == Speaker::Lfe).unwrap() }

    /// `carriesDTSXOneToOne`: every channel of DTS:X's standard presentation has its own speaker.
    pub fn carries_dtsx_one_to_one(self) -> bool {
        use Speaker::*;
        [Left, Right, Center, Lfe, SideLeft, SideRight, RearLeft, RearRight, TopFrontLeft, TopFrontRight, TopRearLeft, TopRearRight]
            .iter().all(|s| self.speakers().contains(s))
    }

    /// `dtsxBed`: the layout itself when it carries DTS:X one to one, otherwise 7.1.4.
    pub fn dtsx_bed(self) -> Layout { if self.carries_dtsx_one_to_one() { self } else { Layout::L714 } }
}

/// `ObjectAudioRole`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Role { Bed(Speaker), Fixed([f32; 3]), Lfe, Object }

/// `ObjectAudioElementState`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct ElementState { pub position: [f32; 3], pub gain: f32 }
impl Default for ElementState {
    fn default() -> Self { ElementState { position: [0.5, 0.5, 0.0], gain: 1.0 } }
}

/// `ObjectAudioMetadataUpdate`.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct MetadataUpdate { pub frame_offset: usize, pub states: Vec<Option<ElementState>> }

/// `ObjectAudioBedFold`.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct BedFold { pub element: usize, pub plane: usize, pub gain: f32 }

/// `ObjectAudioBed`, owning its planes.
#[derive(Clone, Debug)]
pub struct Bed { pub roles: Vec<Role>, pub planes: Vec<Vec<f32>>, pub folds: Vec<BedFold> }

/// `ObjectAudioDecodedBlock`, owning its planes.
#[derive(Clone, Debug)]
#[allow(dead_code)]
pub struct DecodedBlock {
    pub sample_rate: u32,
    pub frame_count: usize,
    pub input_frame_offset: i64,
    pub configuration_generation: i64,
    pub is_discontinuity: bool,
    pub roles: Vec<Role>,
    pub planes: Vec<Vec<f32>>,
    pub updates: Vec<MetadataUpdate>,
    pub bed: Option<Bed>,
}

/// Swift's `max(x, y)`: `y >= x ? y : x`.
#[inline] pub fn swift_max_f32(x: f32, y: f32) -> f32 { if y >= x { y } else { x } }

/// Swift's `Float.pi`, which is π rounded toward zero (0x1.921fb4p1), one ulp below Rust's
/// `std::f32::consts::PI` (rounded to nearest). The port uses Swift's value everywhere.
pub const SWIFT_FLOAT_PI: f32 = f32::from_bits(0x4049_0FDA);
