# canopy-sar

**Canopy+ Spatial Audio Renderer.** A small server that runs next to Plex. It renders object-based surround tracks to a fixed speaker layout, so Apple TV apps built on AetherEngine can play them with their height channels.

Apple TV cannot pass a lossless object track through to a receiver. While AetherEngine can render these tracks on the Apple TV itself, not all client apps enable this feature. canopy-sar does the same rendering on a machine you run instead, and the Apple TV only receives multichannel PCM. Your receiver gets what it would get from AetherEngine's own renderer, bit for bit on macOS (see [Accuracy](#accuracy)).

> **Status:** work in progress. The renderer is validated bit for bit (see [Accuracy](#accuracy)). The server works against a real Plex server on macOS. Not yet done: a built Docker image, a test with Canopy+ on an Apple TV, and Canopy+ support itself. Not ready for general use.

## What it does

- **Input:** a title on your Plex server with a TrueHD track carrying Atmos objects, or a DTS-HD MA track carrying DTS:X.
- **Output:** the same title with the video stream-copied untouched and that one audio track replaced by **24-bit, 48 kHz PCM** rendered to **7.1.4** (12 channels) or **9.1.6** (16 channels).
- canopy-sar reads from Plex over HTTP with the token of whoever is playing. It never mounts your media, never writes tokens to disk (they stay in memory while a title is in use), and cannot read anything the person asking couldn't already play. It adds no access control of its own: whatever Plex lets a request read, canopy-sar serves. If your Plex server allows some networks in without a token, anyone who can reach canopy-sar there can use it without one too.

## Who runs it

- **Plex server owners**, alongside Plex, for everyone who uses their server.
- **Anyone who uses a Plex server**, at home on their own network, even if they don't own the server. canopy-sar only needs to reach Plex the way the Apple TV already does. It reads files the same way direct play does, so it should work wherever you can direct-play from that server (not yet tested on a server you don't own).

## Running it

> A [Dockerfile](Dockerfile) (linux amd64/arm64) exists but has not been built or tested yet. For now, build from source (below). Platform notes: [docs/platforms.md](docs/platforms.md).

```sh
canopy-sar serve
```

| Option | Environment | Default | |
|---|---|---|---|
| `--listen` | `CANOPY_SAR_LISTEN` | `0.0.0.0:32402` | Port 32402 sits next to Plex's 32400 but clear of the ports Plex uses around it (32400, 32401, 32410–32414, 32600). |
| `--base-url` | `CANOPY_SAR_BASE_URL` | none | The URL clients reach this server at, e.g. `https://sar.example.net`. |
| `--allow-host` | `CANOPY_SAR_ALLOW_HOSTS` | any | Plex hosts this server may read from. Comma-separated; `.example.net` matches subdomains. |
| `--fragment-cache` | `CANOPY_SAR_FRAGMENT_CACHE` | `6` | Rendered fragments kept per title for repeated and overlapping requests. |
| `--idle-secs` | | `900` | How long an unused title, and the token it reads with, is kept. |
| `--threads` | | `4` | Request-accepting threads. |
| `--subtitle-cache-mb` | `CANOPY_SAR_SUBTITLE_CACHE_MB` | `256` | Built subtitle tracks kept in memory. |
| `--subtitle-dir` | `CANOPY_SAR_SUBTITLE_DIR` | system temp dir | Where subtitle tracks from whole-file reads are kept (up to 2 GB, oldest removed first). |

### Pointing Canopy+ at it

*(Planned; not in Canopy+ yet.)*

- **Server owners:** add a line to the description of any Plex collection, then lock the field so a metadata refresh can't overwrite it:
  ```
  _canopy_renderer: https://sar.example.net
  ```
  Canopy+ hides the line from viewers. Everyone on the server finds the renderer automatically, at home or away.
- **Everyone else:** enter its URL in Canopy+'s Settings. Finding it on your home network automatically is planned too.

## How it works

1. Canopy+ asks canopy-sar for a title, passing the Plex file, the audio track, the speaker layout and the viewer's Plex token.
2. canopy-sar reads the file from Plex with range requests. It decodes and renders the object track, then muxes it with the untouched video into a fragmented MP4.
3. The output's byte layout is computed up front from the source's index (Matroska Cues) and the fixed size of PCM. So a seek is just a range request: only the fragments it touches are rendered, starting one second early so the renderer settles.

Only Matroska sources with Cues are supported for now, since seeking relies on them. MP4 and M2TS sources are refused.

### API

- `GET|HEAD /v1/render.mp4?server=…&part=…&audio=N&layout=7.1.4|9.1.6`, with the viewer's token in the `X-Plex-Token` header. `src=<full part URL>` works in place of `server` and `part`. `layout` defaults to 7.1.4. Single byte ranges, `206`, `ETag`. Tracks it can't render get `422`. A token Plex refuses gets `401`; some Plex servers answer a bad token with `503` instead, which canopy-sar passes on as `502`.
- `GET|HEAD /v1/subtitle?server=…&part=…&stream=N&format=sup|srt|ass`: one subtitle track of the file as a sidecar, with the same token header and host rules. PGS comes back as `.sup`, SRT as `.srt`, ASS/SSA as `.ass` (WebVTT as `.vtt`); `format` is optional and must match the track's own. Times are the source's, the same timeline `/v1/render.mp4` plays on. The track is built from range reads of just its blocks, found through the Cues. A file whose subtitle tracks have no Cues (MakeMKV writes none) is read whole once in the background: until that is done the answer is `503` with `Retry-After`. Other codecs (VobSub, for one) get `422`.
- `GET /v1/identity`: version, components, layouts, codecs and base URL.
- `GET /healthz`

Details in [docs/design.md](docs/design.md).

### Output format

A player that wants to play canopy-sar output needs to accept this:

- **Container:** fragmented MP4, with a complete `sidx`.
- **Audio:** `ipcm` sample entry, `pcm_s24le`, 48 kHz, with a `chnl` box naming every channel.
  - **7.1.4:** FL FR FC LFE SL SR BL BR TFL TFR TBL TBR (CoreAudio's L R C LFE Ls Rs Rls Rrs Vhl Vhr Ltr Rtr). AVFoundation reads it as `Atmos_7_1_4`.
  - **9.1.6:** FL FR FC LFE SL SR BL BR WL WR TFL TFR TSL TSR TBL TBR (CoreAudio's L R C LFE Ls Rs Rls Rrs Lw Rw Vhl Vhr Ltm Rtm Ltr Rtr). AVFoundation reads it as `Atmos_9_1_6`.
- **Video:** stream-copied from the source.

Matroska can't carry this: it has no way to name the channels of a PCM track, so a player reads it as an unknown layout.

AVFoundation (AVPlayer, AVURLAsset) can't stream the URL directly: before it reports any tracks it reads every fragment of the file, which here means rendering the whole title, and it gives up after about two minutes. Players that seek through the `sidx`, like AetherEngine and FFmpeg, read only what they play. A downloaded piece of the output opens in AVFoundation fine.

AetherEngine plays this format once a proposed engine change lands. Today it plays any source wider than 8 channels as stereo.

## Accuracy

The renderer is a Rust port of [AetherEngine](https://github.com/superuser404notfound/AetherEngine)'s object-audio renderer, the one Canopy+ uses on Apple TV. It is checked against AetherEngine 7.78.0's own Swift code, compiled unmodified by `tools/aether-reference`, on 18 clips of 60 seconds. 15 of them are the most height-heavy moments in a real library, picked by measuring the height channels' share of the energy. They cover:

- TrueHD with Atmos (10 clips, film and TV)
- DTS:X, standard presentation (5)
- DTS:X, both alternate (IMAX) presentations (3)

| Build | Result |
|---|---|
| macOS (Accelerate) | **Bit-identical** PCM (0 differing of 1.46 billion samples) and identical decisions, 7.1.4 and 9.1.6, all 18 clips, including the PCM inside the served MP4. |
| Portable (Linux, Windows; `--features portable-dsp`) | PCM within 17 LSB of 24-bit (about −114 dBFS), within 4 LSB on 16 of 18 clips. Decisions identical except 2 near-ties in 36 renders. |

After a seek the renderer restarts 1 s early, as AetherEngine does. The audio after a seek is bit-identical to what Aether's own renderer makes when it restarts from the same packet (checked on 7 seeks, TrueHD and DTS:X). It is not always identical to playing from the start:

- **DTS:X:** identical about 0.5 s after the restart, though it can sit up to 16 samples (0.33 ms) off, from Matroska's millisecond timestamps.
- **TrueHD:** sometimes identical about 0.5 s after the restart, often never (identical in 2 of 8 seeks tested). The renderer works in 512-sample steps counted from where it started, and a TrueHD restart lands on a 40-sample access unit. When the steps fall elsewhere than in a play from the start, the output stays slightly different (about −25 to −60 dB below the signal, per channel) for as long as it plays. Aether on Apple TV does the same after its own seeks.

Run `tools/validate.sh` to repeat the check on your own clips (macOS only). Method and numbers: [docs/validation.md](docs/validation.md).

## Building

Needs Rust, nasm, pkg-config, clang and make (on macOS: `brew install nasm pkg-config`).

```sh
scripts/build-ffmpeg.sh   # static FFmpeg n8.1.3 with the DTS:X height patch
cargo build --release
```

## License

LGPL-3.0. The renderer is a port of AetherEngine's (LGPL-3.0). See [NOTICE](NOTICE) for AetherEngine, LibTrueHD (MIT), the `truehd` crate (Apache-2.0) and FFmpeg (LGPL-2.1+).

Dolby, Dolby Atmos and Dolby TrueHD are trademarks of Dolby Laboratories. DTS and DTS:X are trademarks of DTS, Inc. canopy-sar is not affiliated with or endorsed by either.

## Addendum: how exact is "bit-identical"?

**macOS: exact.** Aether's renderer does its heaviest maths (FFTs, matrix products) with Apple's Accelerate library. On macOS canopy-sar calls the same Accelerate functions and reproduces the rest of Aether's arithmetic exactly, down to Swift's π constant, its merged `sin`/`cos` call and Accelerate's memory alignment. Result: 0 differing samples.

**Linux and Windows: close, not exact.** Accelerate is Apple-only, so other platforms use portable Rust equivalents. They agree to within floating-point rounding, not to the last bit. Measured with the portable build on a Mac: PCM at most 17 LSB off, and within 4 LSB on 16 of the 18 clips. Not yet measured on Linux itself.

**How much that is:** 4 LSB of 24-bit audio is about −126 dBFS, below the noise floor of the best DACs (around −120 to −125 dBFS). 17 LSB is about −114 dBFS, close to it. With peaks at 105 dB SPL, −114 dBFS works out to about −9 dB SPL, far below hearing. Neither is audible.

**Decisions:** the renderer also makes discrete choices (band separation, hold, limiter), and a choice going the other way could change the output for a stretch. On macOS every decision matches. In the portable build, 2 of the 36 renders had one flipped decision each, out of about 297,000 logged decisions in all. Both were near-ties (a ratio of 0.8999999 against a bound of 0.9). Neither moved the PCM by more than 2 LSB. `tools/validate.sh` reports every flip.

**About the reference:** it is a release build of AetherEngine 7.78.0 on a Mac. Aether's own output differs between its debug and release builds, and Aether on an Apple TV's chip has not been compared with Aether on a Mac.
