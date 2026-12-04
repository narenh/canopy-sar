# Validation

The reference is AetherEngine 7.78.0's own Swift renderer, built for macOS with `-O` like a
shipping build (`tools/aether-reference`). It is built from the Swift sources in AetherEngine's
SwiftPM checkout, with log-only instrumentation of every discrete decision. It uses
LibTrueHD 3.2.0 (truehd pin superuser404notfound/truehdd@33bae1657ceb, interpolation off) and
FFmpegBuild's FFmpeg with the x_heights patch.

`tools/validate.sh <checkouts> clip.mkv:index:codec ...` runs these steps for each clip and
layout (7.1.4 and 9.1.6):

1. Dump the audio packets, render them with Swift and with canopy-sar, and diff the decision
   logs (regression band decisions per hop, hold, limiter on/off, DTS:X verdict and
   presentation/fold choice) and the PCM byte by byte.
2. Render the clip to the served MP4, extract its PCM track (`tools/mp4-pcm.py`, back to
   Aether's channel order), and compare it with the Swift PCM over the frames both cover
   (`tools/compare-span.py`).

The test clips are about 60 s cut from the user's Plex library. They stay outside the
repository.

| Clip | Track | Layout | Decision log | PCM | MP4 PCM track |
|---|---|---|---|---|---|
| Aladdin (1992) | TrueHD Atmos 7.1 | 7.1.4 | identical, 5714 lines | bit-identical, 35,063,520 samples | bit-identical |
| | | 9.1.6 | identical | bit-identical, 46,751,360 | bit-identical |
| Battleship | DTS:X 7.1 (standard presentation) | 7.1.4 | identical, 11342 lines | bit-identical, 34,811,904 | bit-identical |
| | | 9.1.6 | identical | bit-identical, 46,415,872 | bit-identical |
| Beautiful Planet | DTS:X IMAX (alternate presentation 0xD0, unity fold) | 7.1.4 | identical, 11332 lines | bit-identical, 34,750,464 | bit-identical |
| | | 9.1.6 | identical | bit-identical, 46,333,952 | bit-identical |

The DTS:X tolerance that was allowed (±1 LSB) was not needed: DTS:X is bit-identical too. The
limiter engaged 5 times in Beautiful Planet, and those transitions match.

Requirements found along the way, all kept in the port:

- Swift's `Float.pi` is π rounded toward zero (0x40490FDA), not to nearest.
- Swift `-O` fuses adjacent `sin`/`cos` into `__sincosf_stret`; the port calls it on macOS. An
  Aether Debug (`-Onone`) build differs from shipping builds in 9.1.6 because of this.
- `vDSP_DFT_Execute` rounds differently when both outputs are 64-byte aligned (see
  platforms.md).

Also checked on the MP4 output:

- ffprobe reports the contract channel layouts (design.md).
- Video packets read back identical to the MKV's (order, pts, size, flags, CRC32 per packet).
- Seeking through the sidx lands on fragment keyframes.
- Rendering every fragment from a seek (last to first) gives identical video. Audio is
  bit-identical where the restart lands on the one-pass sample grid; elsewhere it is offset
  by the Matroska timestamp rounding (design.md).

## Speed (this Apple silicon Mac, one core per stream)

| | real-time factor |
|---|---|
| Renderer alone (packets → PCM), TrueHD / DTS:X / DTS:X IMAX | ~21x / ~26x / ~23x |
| Offline MKV → MP4, 7.1.4, one pass (render + mux, local file) | 17-21x |
| Every fragment from a seek (1 s preroll each, 2 s fragments) | ~7x |
| Through the server from the real Plex server (LAN, HTTPS), 60 s stream copy after a seek | ~6x (network-bound; 2.2 s fragments in 210-380 ms) |

Seek start through the server: a range in the middle of a 58.8 GB file, on a fresh server,
answered in about 1 s (open + Cues + 1 s preroll + first fragment). An output that is already
open answers a seek in about 0.25 s.
