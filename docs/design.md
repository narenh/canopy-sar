# Design: output contract, API and byte layout

## What it does

canopy-sar takes one TrueHD Atmos or DTS:X track from a Matroska file on a Plex server and
serves the file back as a fragmented MP4. The video stream is copied unchanged, and the object
audio track is replaced by a rendered 7.1.4 or 9.1.6 speaker bed in 24-bit 48 kHz PCM. The
renderer is a port of AetherEngine 7.78.0's PCM path: LibTrueHD or FFmpeg's DTS:X decoder, then
ObjectMetadataHold, placement and panning, BedRegression and the PeakLimiter. Played from the
start, its output is bit-identical to Aether's own Swift renderer (see validation.md).

## Engine contract (what AetherEngine's `pcm-multichannel-source` branch reads)

| | |
|---|---|
| Container | MP4 (ISO BMFF), fragmented: `ftyp` `moov` (empty sample tables, `mvex`) `sidx` then `moof`/`mdat`/`free` per fragment |
| Track 1 | the source video, stream-copied (HEVC tagged `hvc1`, or `dvh1` for Dolby Vision profile 5; H.264 `avc1`); `dvcC`/`dvvC` kept |
| Track 2 | `ipcm` sample entry with `pcmC` (24 bit, little endian) and `chnl`; codec `pcm_s24le`, 48000 Hz; samples of 1024 frames |
| 7.1.4 | 12 channels, custom layout FL FR FC LFE SL SR BL BR TFL TFR TBL TBR: Aether's order, which is CoreAudio's `Atmos_7_1_4` (L R C LFE Ls Rs Rls Rrs Vhl Vhr Ltr Rtr). FFmpeg's native order would put BL BR before SL SR, and AVFoundation then reads the track as unordered channel descriptions |
| 9.1.6 | 16 channels, custom layout FL FR FC LFE SL SR BL BR WL WR TFL TFR TSL TSR TBL TBR: Aether's order, which is CoreAudio's `Atmos_9_1_6`. FFmpeg's own `9.1.6` uses FLC/FRC instead of WL/WR and is not used |

Checked with ffprobe: 7.1.4 reads back as `12 channels (FL+FR+FC+LFE+SL+SR+BL+BR+TFL+TFR+TBL+TBR)`
and 9.1.6 as `16 channels (FL+FR+FC+LFE+SL+SR+BL+BR+WL+WR+TFL+TFR+TSL+TSR+TBL+TBR)`, each channel
listed once. AVFoundation (macOS 27, AVURLAsset on a downloaded piece of the output) reads the
layout tags `Atmos_7_1_4` and `Atmos_9_1_6`. The `chnl` box lists explicit speaker positions in
channel order (ISO/IEC 23091-3: SL/SR are Ls/Rs 4/5, BL/BR are Lsr/Rsr 8/9).
The mapping from Aether's `SpatialSpeaker` positions to FFmpeg channels is in
`src/render/layout.rs` (`av_channel`): side = SL/SR, rear = BL/BR, top middle = TSL/TSR.

Timing: video composition times run 0.5 s ahead of decode times, and an edit list in the video
track (`elst` media_time = 0.5 s) removes the offset again. Presentation times equal the
source's, and both tracks start where the source does. Audio sample times are the source's
timeline at 48 kHz.

## HTTP API

Default listen address `0.0.0.0:32402`, set with `--listen` or `CANOPY_SAR_LISTEN`. Plex uses
32400, 32401 (local), 32410-32414 and 32600, so avoid those. If the port is taken, the server
logs `port N is in use` and exits.

```
GET|HEAD /v1/render.mp4?src=<URL-encoded part URL>&audio=<stream index>&layout=7.1.4|9.1.6
GET|HEAD /v1/render.mp4?server=<Plex base URL>&part=<part key>&audio=..&layout=..
         header  X-Plex-Token: <token>
GET      /v1/identity    JSON: service, version, FFmpeg/LibTrueHD versions, DSP backend,
                         baseURL, layouts, codecs, output format
GET      /healthz        "ok"
```

- `part` is the Part `key` from Plex metadata (`/library/parts/<id>/<ts>/file.mkv`). `audio` is
  the audio Stream's `index`, which for Matroska is FFmpeg's stream index.
- Responses use 200 or 206, `Content-Length`, `Accept-Ranges: bytes` and a stable `ETag`. A
  single byte range is supported (for a multi-range request, the first range is served). Bad
  ranges get 416.
- Errors: 400 for bad parameters or a disallowed host. 401 when Plex refuses the token with
  401 or 403. Some Plex servers answer a bad token on a part URL with 503 (seen on a server that
  allows its LAN in without a token); that is retried twice and then returned as 502, after about
  3.5 s. 422
  when the file or track cannot be rendered (not Matroska, no Cues, not TrueHD or DTS, or a
  DTS track that is not DTS:X Aether renders). 502 when reading from Plex fails.
- `--allow-host` (or `CANOPY_SAR_ALLOW_HOSTS`, comma-separated; `.suffix` matches subdomains)
  limits which servers are fetched. Without it, any host is allowed and a warning is logged.
- `--base-url` (or `CANOPY_SAR_BASE_URL`) is reported by `/v1/identity`. For discovery, a
  client can read a line `_canopy_renderer: https://…` from a Plex collection description and
  check that URL's `/v1/identity`.

Access: canopy-sar adds no access control of its own. A request reads whatever Plex lets it
read with the token it brings, or with none. If Plex allows the canopy-sar host's network in
without a token, anyone who can reach canopy-sar can read that server's files through it.
`--allow-host` only limits which servers it reads from.

AVFoundation: AVURLAsset and AVPlayer can't stream the render URL. Before reporting tracks,
AVURLAsset reads every `moof` of the file (about 1,100 range requests a minute, each making the
server render a fragment) and fails with -12190 after about 110 s; a `mehd` box does not change
this. Clients that seek through the `sidx` (AetherEngine, FFmpeg) are fine. AVURLAsset does send
headers given with `AVURLAssetHTTPHeaderFieldsKey` (an undocumented key).

Tokens: the token is sent only to the source host, in the `X-Plex-Token` header. It is kept
in memory while an output is open and dropped after `--idle-secs` (default 900) without use.
It is never written to disk. URLs are logged with any `X-Plex-Token` query parameter replaced
by `REDACTED`. Each new token is checked with Plex (a 1-byte range read) before it may use an
output that is already open.

## Subtitles

```
GET|HEAD /v1/subtitle?server=<Plex base URL>&part=<part key>&stream=<stream index>[&format=sup|srt|ass|vtt]
GET|HEAD /v1/subtitle?src=<URL-encoded part URL>&stream=..
         header  X-Plex-Token: <token>
```

One subtitle track of a Matroska file as a sidecar file, so a player can show it next to
`/v1/render.mp4` (which carries no subtitles). Same token handling, `--allow-host` rules,
single ranges and `ETag` as the render URL; the token is checked with Plex on every request,
cached track or not.

| Track codec | Served as | Notes |
|---|---|---|
| `S_HDMV/PGS` | `.sup` | Each block's segments with a `PG` header: PTS in 90 kHz, DTS 0. Byte-identical to `mkvextract`; FFmpeg's `.sup` differs only in writing DTS = PTS. |
| `S_TEXT/UTF8`, `S_TEXT/ASCII` | `.srt` | UTF-8 with a BOM, LF line ends, cues sorted by start. A cue ends at start + BlockDuration (or CueDuration), else at the next cue. Identical to `mkvextract` on the files tried; FFmpeg's differs only in having no BOM and keeping CRLF inside cues. |
| `S_TEXT/ASS`, `S_TEXT/SSA`, `S_ASS`, `S_SSA` | `.ass` | The CodecPrivate header, then one `Dialogue:` line per block in ReadOrder. |
| `D_WEBVTT/*`, `S_TEXT/WEBVTT` | `.vtt` | Cue id and settings kept. |

`format` is optional; when given it must be the track's own format. VobSub, encrypted tracks
and anything else get 422, as does a stream that is not a subtitle track. `stream` is the
Plex Stream `index`, FFmpeg's stream index: canopy-sar maps it to a Matroska track number the
way FFmpeg's demuxer numbers streams. Header-stripping and zlib content compression are undone.

Timeline: event times are the source's (cluster time + block time, or the CueTime), not
shifted. `/v1/render.mp4` plays on the same timeline: its edit list cancels the 0.5 s
composition offset, so FFmpeg (and AetherEngine through it) report video presentation times
equal to the source's.

### Reading only the subtitle blocks

The Cues of most files list every subtitle block (mkvmerge does this by default): one
CuePoint per block, with CueClusterPosition and CueRelativePosition. canopy-sar reads each
block with one range request, 16 threads at a time: 16 KB for PGS (a second request when a
display set is larger), 2 KB for text. The cluster header length, needed to turn the relative
position into a file offset, is read once from the first cluster. Requests are random reads on
the Plex host's disk, so the time is mostly seek time.

On a library of 1,275 Matroska files (1,151 written by mkvmerge), sampled across every writing
application:

- Cues list every subtitle block: mkvmerge (all versions seen except one v4.0 file whose text
  track had none), FFmpeg (Lavf57 to Lavf63), files with an empty WritingApp, `no_variable_data`,
  WKSmerge. Checked against a full read of 42 tracks in 5 files: cue count = block count on every
  track.
- No subtitle Cues: MakeMKV (4 of 4 files) and HandBrake 0.10.2. Files from Lavf58.29.100 had no
  Cues at all (so `/v1/render.mp4` refuses them too).

A track whose Cues list only some of its blocks would come back short; that cannot be seen
without reading the whole file, and none was found.

### Files without subtitle Cues

The whole file is read once, in order, 8 MB at a time with 4 requests in flight, and every
subtitle track's events are written to `--subtitle-dir` (kept up to 2 GB, oldest removed
first). Until that is done, requests for that file get 503 with `Retry-After: 30` and a line
saying how far the read is. A read that fails answers 502 until the server restarts.

### Cost

Measured against Plex over the LAN, cold (track not built before; the Plex host's disk cache
noted where it mattered):

| File | Track | Events | Requests | Bytes read | Time |
|---|---|---|---|---|---|
| A Beautiful Planet (18.6 GB, mkvmerge) | PGS | 1,413 | 1,877 | 34 MB | 6.2 s (2.3 s with the Plex host's disk cache warm) |
| Ice Age: Collision Course (12.3 GB, `no_variable_data`, compressed) | PGS | 3,886 | 3,895 | 75 MB | 22 s |
| Ice Age: Collision Course | SRT | 1,538 | 1,538 | 25 MB | 9.9 s |
| The Birdcage (9.4 GB, Lavf57) | ASS | 1,701 | 1,708 | 37 MB | 10.1 s |
| Alien³ (26.4 GB, MakeMKV, no subtitle Cues) | all 20 tracks, whole-file read | 43,926 | 3,143 | 26.4 GB | 288 s (92 MB/s) |

The text rows were measured with a 16 KB first read (2 KB now: the same number of requests, a
tenth of the bytes). The Alien³ read was measured with one request at a time; with 4 in flight,
another file read at about 85 MB/s, so over this LAN the limit is Plex or the network, not
latency. At that rate an 88 GB file takes about 17 minutes. A built track is kept in memory
(`--subtitle-cache-mb`, default 256) and served again in about 15 ms; a track from a
whole-file read is built from `--subtitle-dir` in about 0.1 s.

## Byte layout

```
[ftyp][moov + video edts]   init segment, written by FFmpeg's movenc (empty_moov)
[sidx]                      one complete index: every fragment's size and duration
[moof][mdat][free]  × N     fragment k: exactly size_k bytes at offset_k
```

Every offset is known before any media is rendered. That is what lets any byte range be
answered without rendering from the start:

1. The video's Matroska Cues are read directly (`src/mux/ebml.rs`), with `CueRelativePosition`,
   which FFmpeg's demuxer drops. This gives the time and byte position of each indexed
   keyframe. A fragment starts at a cue and lasts at least 2 s.
2. Fragment k reserves:
   `moof bound (156 + 16 × max video samples + 8 × PCM samples) + 8 + video bound + PCM bytes + 8`
   - The video bound is the source bytes between this fragment's first keyframe block and
     the next fragment's, plus 16. Matroska stores a GOP's blocks between those two positions,
     and a packet is never larger than its block.
   - The PCM bytes are fixed: frames × channels × 3. Frames are the cue times rounded to
     48 kHz.
   - The maximum video sample count is 2 × frame rate × duration + 64.
3. When a fragment is rendered, its moof and mdat are written and the rest of the reservation
   becomes a `free` box. If the real data ever exceeded the reservation, the request fails
   with an error rather than producing bad bytes. The cost of reserving is padding: mostly
   the bytes of the source's other tracks (the original audio and subtitles) plus a few KB per
   fragment.
4. The `sidx` lists each fragment's size and duration, so FFmpeg (and Aether) seek through it
   without scanning (FFmpegBuild's mov-lazy-frag-index patch keeps that path when the sidx is
   complete). Its earliest presentation time is after the edit list, which is what FFmpeg
   compares seek targets against.

### Serving a range

The fragments a range overlaps are rendered (or taken from a small per-output cache), and the
next fragment is rendered in the background. One renderer runs per output:

- Consecutive fragments continue the same demuxers and renderer state, so a sequential read
  gives exactly the one-pass output.
- Any other fragment restarts the renderer, as Aether does on a seek (`startSegment`): the
  audio demuxer is positioned through the video Cues 1 s before the fragment and the output
  before the fragment is discarded. The renderer starts producing at the first major sync
  (TrueHD) or frame (DTS) it is given, placed at that packet's timestamp.
  - Against Aether: rendered from the same packets after the same restart, Aether's Swift
    renderer and canopy-sar's served fragments are bit-identical (7 seeks: 4 TrueHD, 3 DTS:X,
    both layouts; `render --from K --dump-packets` writes the packets for
    `tools/aether-reference`).
  - Against playing from the start, the output can differ in two ways. Its position can be off
    by Matroska's millisecond rounding of the first packet's timestamp (seen: -8 and +16 frames).
    And BedRegression works in 512-frame hops counted from where the renderer started: a DTS
    frame is 512 frames, so a DTS:X restart stays on the one-pass hop grid and becomes
    bit-identical about 0.4-0.5 s after the restart (3 of 3 seeks, after any 16-frame offset).
    A TrueHD access unit is 40 frames, so a restart at a major sync is on the grid only when
    its distance from the one-pass start is a multiple of 512 frames. Then it becomes
    bit-identical after about 0.4-0.5 s; otherwise it never does (2 of 8 seeks were on the
    grid). Off the grid, Gravity's difference stayed at -25 to -60 dB below the signal per
    channel (LFE identical) for 36 s. Aether's own seeks on Apple TV behave the same way.
  - In a source whose audio timestamps jump (a stream-copied clip can have a gap of about
    50 ms after its first packet), the one-pass render follows the sample count (as Aether
    does) while a seek follows the timestamp.

  So a range fetched again after its fragment left the cache can hold slightly different PCM
  values. The box structure and the video bytes are always the same.
- The audio demuxer runs with FFmpeg's parsers off. With the Matroska TrueHD parser on, the
  first major sync after a seek is stamped with the PTS of the first access unit the parser
  dropped, which puts the audio up to about 100 ms late. Aether's own demux path may have this
  issue (not checked).

### Limits

- Matroska sources with Cues only. MP4 and M2TS sources are refused. MP4 could use its sample
  tables directly; M2TS has no index and would need a full scan.
- TrueHD Atmos (LibTrueHD, highest presentation, bed companion, interpolation off) and DTS:X
  as Aether renders it. Other tracks are refused with 422.
- Fragments start at indexed keyframes. A file whose Cues list only some keyframes gets
  longer fragments; a file with no Cues is refused.
- Matroska header-stripping compression on the video track would make packets larger than
  their blocks. That is not detected in advance: the fragment fails with an error.
- One renderer per output. Players that alternate between distant ranges make it restart
  each time (about 1 s of preroll per restart).
