//! `ObjectAudioDecoding`: an object-audio bitstream in, blocks of element signals + metadata out.
use super::layout::DecodedBlock;

pub trait ObjectDecoder: Send {
    /// Queue demuxed bytes, any chunking.
    fn push(&mut self, bytes: &[u8]) -> anyhow::Result<()>;
    /// The next complete block, or None when more input is needed.
    fn next_block(&mut self) -> anyhow::Result<Option<DecodedBlock>>;
    /// Drop all state; decoding resumes at the next major sync (TrueHD) or frame (DTS:X).
    fn reset(&mut self);
    /// Blocks held back come out of the next `next_block` calls.
    fn release_held_blocks(&mut self) {}
    /// How often the decoder reset itself after an internal failure.
    fn self_reset_count(&self) -> usize { 0 }
}
