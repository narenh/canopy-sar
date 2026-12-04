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
| 7.1.4 | 12 channels, FFmpeg's named `7.1.4`: FL FR FC LFE BL BR SL SR TFL TFR TBL TBR (native order) |
| 9.1.6 | 16 channels, custom layout FL FR FC LFE SL SR BL BR WL WR TFL TFR TSL TSR TBL TBR. This is Aether's order; FFmpeg's own `9.1.6` uses FLC/FRC instead of WL/WR and is not used |

Checked with ffprobe: 7.1.4 reads back as `channels=12 channel_layout=7.1.4` and 9.1.6 as
`16 channels (FL+FR+FC+LFE+SL+SR+BL+BR+WL+WR+TFL+TFR+TSL+TSR+TBL+TBR)`, each channel listed once.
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
- Errors: 400 for bad parameters or a disallowed host. 401 when Plex refuses the token. 422
  when the file or track cannot be rendered (not Matroska, no Cues, not TrueHD or DTS, or a
  DTS track that is not DTS:X Aether renders). 502 when reading from Plex fails.
- `--allow-host` (or `CANOPY_SAR_ALLOW_HOSTS`, comma-separated; `.suffix` matches subdomains)
  limits which servers are fetched. Without it, any host is allowed and a warning is logged.
- `--base-url` (or `CANOPY_SAR_BASE_URL`) is reported by `/v1/identity`. For discovery, a
  client can read a line `_canopy_renderer: https://…` from a Plex collection description and
  check that URL's `/v1/identity`.

Tokens: the token is sent only to the source host, in the `X-Plex-Token` header. It is kept
in memory while an output is open and dropped after `--idle-secs` (default 900) without use.
It is never written to disk. URLs are logged with any `X-Plex-Token` query parameter replaced
by `REDACTED`. Each new token is checked with Plex (a 1-byte range read) before it may use an
output that is already open.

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
  before the fragment is discarded. Audio after a seek can differ from the one-pass output:
  - When the restart lands on the same sample grid, the renderer state has converged by the
    fragment start and the output is bit-identical.
  - Otherwise the audio is offset by the Matroska millisecond rounding of the first packet's
    timestamp (seen: 16 frames, 0.33 ms, in a DTS:X clip).
  - In a source whose audio timestamps jump (one test clip has a 63 ms gap after its first
    packet), the one-pass render follows the sample count (as Aether does) while a seek
    follows the timestamp.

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
