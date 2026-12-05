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

`PORTABLE=<binary>` also runs a `--features portable-dsp` build on the same packets: its
decision logs are compared with the reference too (a difference fails the run), and its PCM
difference is reported.

The test clips are about 60 s cut from the user's Plex library (first video track plus the
object audio track, stream copy). They stay outside the repository.

## Choosing the clips

Three clips were picked by hand first (Aladdin, Battleship, A Beautiful Planet). Fifteen more
were picked by measuring:

1. Candidates: every TrueHD Atmos and DTS:X track in the movie and TV libraries (564 Atmos
   tracks, 32 DTS:X, two of them IMAX). 23 titles were probed: well-known Atmos/DTS:X demo
   material across studios, genres, live action and animation, film and TV, and both DTS:X
   IMAX titles in the library.
2. Probes: 25 windows of 10 s per title, spread from 3 % to 97 % of the runtime, cut by
   range reads through the Cues (audio track only), rendered with canopy-sar in 7.1.4 (575
   probes).
3. Measure: **top share** = energy of the four top channels / energy of the seven ear-level
   bed channels plus the tops (LFE left out). Also recorded: top RMS against bed RMS per
   channel, limiter transitions, the largest placement (roles = bed + objects), seconds in
   which the tops are within 6 dB of the bed, and how fast the top-energy centroid moves.
4. Pick: the best-ranked windows, at most two per title, then three 60 s placements around
   each probe (start 50, 25 and 5 s before it), keeping the one with the highest top share.
   Edge of Tomorrow and Godzilla Minus One were taken for the limiter (most transitions of
   all probes), not for their top share.

Top share across all 575 probes: 0 % (87 probes have exactly silent tops) to 58.7 %. Over the
chosen 60 s clips: 4.4 % to 51.3 %. All the Atmos tracks are 7.1-bed (bed = 8 roles); no
5.1-bed Atmos track turned up among the candidates. The DTS:X tracks use three
presentations: standard (1), IMAX 0xD0 (unity fold) and IMAX 0xD1 (standard fold).

## Results

18 clips, each in 7.1.4 and 9.1.6. Decision log and PCM are the packet render against the
Swift reference. MP4 is the PCM track of the served MP4 against the same reference. Portable
is the `portable-dsp` build against the reference.

| Clip | Track (presentation) | Window | Top share | Limiter on | Roles | Decision log (7.1.4 / 9.1.6 lines) | PCM, MP4 | Portable: decisions; max LSB; differing samples 7.1.4 / 9.1.6 |
|---|---|---|---|---|---|---|---|---|
| Aladdin (1992) | TrueHD Atmos 7.1 | (original clip) | 0.6 % | 0 | 14 | identical 5714 / 5714 | bit-identical | identical; 2; 184,687 / 184,815 |
| Blade Runner 2049 | TrueHD Atmos 7.1 | 0:42:12-0:43:12 | 45.7 % | 0 | 12 | identical 5710 / 5710 | bit-identical | identical; 2; 1,183,031 / 1,183,962 |
| Blade Runner 2049 | TrueHD Atmos 7.1 | 2:24:20-2:25:20 | 51.3 % | 30 | 12 | identical 5707 / 5707 | bit-identical | identical; 3 / 4; 3,180,691 / 3,181,230 |
| Game of Thrones S8E3 | TrueHD Atmos 7.1 | 0:01:36-0:02:36 | 34.6 % | 0 | 16 | identical 5712 / 5712 | bit-identical | **one decision differs in 9.1.6**; 2; 583,351 / 583,374 |
| Gravity | TrueHD Atmos 7.1 | 1:20:32-1:21:32 | 36.6 % | 0 | 12 | identical 5672 / 5672 | bit-identical | **one decision differs in 7.1.4**; 2; 803,081 / 818,793 |
| Ready Player One | TrueHD Atmos 7.1 | 0:41:09-0:42:09 | 16.8 % | 0 | 12 | identical 5657 / 5657 | bit-identical | identical; 1; 188,409 / 181,734 |
| Dune (2021) | TrueHD Atmos 7.1 | 1:10:39-1:11:39 | 14.8 % | 0 | 12 | identical 5661 / 5661 | bit-identical | identical; 1; 183,618 / 189,335 |
| Godzilla Minus One | TrueHD Atmos 7.1 | 0:27:20-0:28:20 | 12.6 % | 30 | 12 | identical 5771 / 5769 | bit-identical | identical; 16 / 17; 1,003,280 / 1,008,243 |
| Top Gun: Maverick | TrueHD Atmos 7.1 | 0:07:43-0:08:43 | 6.2 % | 0 | 12 | identical 5719 / 5719 | bit-identical | identical; 3; 2,100,098 / 2,013,330 |
| Edge of Tomorrow | TrueHD Atmos 7.1 | 1:36:20-1:37:20 | 4.4 % | 314 | 12 | identical 6273 / 6295 | bit-identical | identical; 15 / 16; 2,597,207 / 2,648,004 |
| Battleship | DTS:X 7.1 (standard) | (original clip) | 0.2 % | 0 | 4 | identical 11342 / 11342 | bit-identical | identical; 2; 764,698 / 764,698 |
| A Beautiful Planet | DTS:X IMAX (0xD0, unity fold) | (original clip) | 0.4 % | 5 | 4 | identical 11332 / 11332 | bit-identical | identical; 2; 505,469 / 505,469 |
| Independence Day | DTS:X IMAX (0xD1) | 0:49:08-0:50:08 | 32.5 % | 50 | 4 | identical 11428 / 11428 | bit-identical | identical; 3; 2,042,559 / 2,042,559 |
| Independence Day | DTS:X IMAX (0xD1) | 2:08:02-2:09:02 | 20.8 % | 1 | 4 | identical 11390 / 11390 | bit-identical | identical; 3; 746,928 / 746,928 |
| How to Train Your Dragon 2 | DTS:X 7.1 (standard) | 0:34:13-0:35:13 | 28.4 % | 0 | 4 | identical 11324 / 11324 | bit-identical | identical; 2; 362,563 / 362,563 |
| Harry Potter and the Deathly Hallows: Part 2 | DTS:X 7.1 (standard) | 1:44:49-1:45:49 | 14.2 % | 0 | 4 | identical 11328 / 11328 | bit-identical | identical; 3; 413,623 / 413,623 |
| Harry Potter and the Deathly Hallows: Part 2 | DTS:X 7.1 (standard) | 0:49:08-0:50:08 | 7.0 % | 0 | 4 | identical 11354 / 11354 | bit-identical | identical; 2; 169,282 / 169,282 |
| King Kong (2005) | DTS:X 7.1 (standard) | 2:49:41-2:50:41 | 6.6 % | 0 | 4 | identical 11396 / 11396 | bit-identical | identical; 2; 73,601 / 73,601 |

Windows are the requested start and end; the stream copy starts at the keyframe before. Top
share, limiter transitions ("limiter on" lines) and roles are from the 7.1.4 reference render
of the clip.

Totals (Accelerate build, the default on macOS): 36 renders, 297,000 decision log lines, all
identical; 1,464,064,896 PCM samples, all bit-identical; all 36 MP4 PCM tracks bit-identical.
The DTS:X tolerance that was allowed (±1 LSB) was never needed.

### Portable DSP (`--features portable-dsp`, on this Mac)

- Decisions: identical in 34 of 36 renders. In two, one regression band at one hop goes the
  other way: Game of Thrones 9.1.6 hop 2005 band 50 (lower bound) and Gravity 7.1.4 hop 2962
  band 55 (upper bound). Both are near-ties: the energy ratio is 0.9000011 (Accelerate) against
  0.8999999 (portable) at the 0.9 bound, and 1.59981 against 1.60012 at the 1.6 bound. The
  portable vDSP replacements (realfft instead of vDSP's DFT, plain loops for the rest) round
  differently, and the ratio crosses the bound. The Swift code path is the same in both builds,
  so this is floating-point sensitivity at a threshold, not a porting error. Neither changes the
  PCM by more than 2 LSB.
- PCM: max 1-3 LSB on 14 of the 18 clips; 4 LSB on Blade Runner 2049 (2:24:20) in 9.1.6;
  15-17 LSB on Edge of Tomorrow and Godzilla Minus One. In Edge of Tomorrow the large
  differences are not where the limiter is on (at most 5 LSB there). They sit in loud bed
  channels (mostly the centre, at about −6 dBFS); the cause was not isolated further. 15-17
  LSB of 24-bit is about −114 dBFS.
- So "within 2 LSB" held for the first three clips only. Measured over the 18: within 17 LSB
  (about −114 dBFS), and within 4 LSB except in the two loudest, limiter-heavy clips.

## Porting notes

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
- Rendering every fragment from a seek (last to first) gives identical video.
- AVFoundation reads the audio layout as `Atmos_7_1_4` and `Atmos_9_1_6` (AVURLAsset on a
  downloaded piece of the output, macOS 27).

## Seeks

After a seek, canopy-sar's audio is compared with Aether's own renderer restarted from the same
packets: `canopy-sar render clip.mkv out.mp4 --from K --dump-packets seek.pkts`, then
`tools/aether-reference seek.pkts …` and `tools/compare-span.py` against the PCM in `out.mp4`.
Six new 60 s clips (Gravity, Blade Runner 2049 and Dune (2021) in TrueHD Atmos; A Beautiful
Planet and Independence Day in DTS:X IMAX; How to Train Your Dragon 2 in DTS:X), cut from the
library on 2026-12-04, also pass `tools/validate.sh` bit for bit in both layouts.

| Seek | vs Aether from the same packets | vs Aether played from the start |
|---|---|---|
| Gravity, TrueHD, 7.1.4, fragment 10 | bit-identical | 8 frames off; never identical (36 s) |
| Gravity, TrueHD, 9.1.6, fragment 20 | bit-identical | 24 frames off; identical from 0.40 s |
| Blade Runner 2049, TrueHD, 7.1.4, fragment 12 | bit-identical | 24 frames off; identical from 0.43 s |
| Dune, TrueHD, 9.1.6, fragment 15 | bit-identical | never identical (27 s) |
| A Beautiful Planet, DTS:X IMAX, 7.1.4, fragment 10 | bit-identical | identical from 0.44 s |
| Independence Day, DTS:X IMAX, 9.1.6, fragment 14 | bit-identical | 16 frames off; identical from 0.47 s |
| How to Train Your Dragon 2, DTS:X, 7.1.4, fragment 20 | bit-identical | 16 frames off; identical from 0.41 s |

The one-pass renders start at each clip's second packet: the stream copy left a 43-103 ms
timestamp jump after the first one, which a one-pass render does not follow (design.md).

Why TrueHD differs: BedRegression's 512-frame hops are counted from where the renderer starts,
and TrueHD restarts on a 40-frame access unit. In the Gravity clip, Aether restarted at two
major syncs whose distance from the one-pass start is a multiple of 512 frames, with exact
timestamps, matched the one-pass render from 0.44 s and 0.50 s; restarted at a major sync 248
frames off the grid, it never matched. The difference that stays is about -25 to -60 dB below
the signal per channel, with the LFE identical. On the full 90 minute Gravity file through the
server, none of 4 seeks (at 10, 50 and 90 % and the last fragment) matched the one-pass render
(offsets +16 and -8 frames). So TrueHD matched after 2 of 8 seeks in all.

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
