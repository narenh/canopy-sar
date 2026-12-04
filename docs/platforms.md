# Building and running on each platform

All builds need the patched static FFmpeg (`scripts/build-ffmpeg.sh`): FFmpeg n8.1.3 plus
FFmpegBuild's `dca-xll-x-heights.patch`. They also need a Rust toolchain (edition 2024) and
libclang for bindgen.

## Linux (Docker, amd64 and arm64)

```
docker buildx build --platform linux/amd64,linux/arm64 -t canopy-sar .
docker run -d --name canopy-sar --restart unless-stopped -p 32402:32402 \
  -e CANOPY_SAR_ALLOW_HOSTS=<plex host> -e CANOPY_SAR_BASE_URL=https://<where clients reach it> \
  canopy-sar
```

The Dockerfile builds FFmpeg and the binary in `rust:1-bookworm`, then copies the binary into
`debian:bookworm-slim`, where it runs as an unprivileged user. Nothing is pushed to a registry.
On Linux the renderer uses the portable Rust DSP: realfft in place of vDSP's DFT, and plain
loops in place of the other vDSP calls. See "Bit-exactness" below.

To build without Docker: install nasm, clang/libclang, pkg-config, git and make, then run
`scripts/build-ffmpeg.sh` and `cargo build --release`.

## macOS (arm64, x86_64)

```
scripts/build-ffmpeg.sh            # → third_party/ffmpeg/darwin-<arch>
cargo build --release
target/release/canopy-sar serve
```

This links Accelerate and calls the same vDSP functions as Aether, so it is the build that is
bit-identical to Aether's Swift renderer. To run it at login, use a launchd agent
(`~/Library/LaunchAgents/…plist` with `ProgramArguments` = the binary plus `serve`, and
`KeepAlive`). `--features portable-dsp` builds the Linux DSP path on macOS for comparison.

## Windows (x86_64) — not built or tested

How it would work:

- Build FFmpeg with MSYS2 (MinGW-w64 toolchain): run `scripts/build-ffmpeg.sh` from the MSYS2
  shell. It produces static `libav*.a`. Alternatively, build MSVC `.lib` files with
  `--toolchain=msvc` from a Developer prompt inside MSYS2.
- Build Rust for the matching target: `x86_64-pc-windows-gnu` with the MinGW libraries, or
  `-msvc` with MSVC-built FFmpeg. Set `FFMPEG_DIR` to the FFmpeg prefix.
- `build.rs` links `m` and `pthread` on non-macOS targets. For MSVC these lines would need to
  change to `bcrypt` (FFmpeg's random seed), and `ws2_32` is not needed because FFmpeg is built
  with `--disable-network`.
- The portable DSP applies, as on Linux. Run it as a service with NSSM or the Task Scheduler.
  Open TCP 32402 in Windows Defender Firewall.

## Bit-exactness by platform

| Build | One-pass output vs Aether's Swift renderer (macOS -O) |
|---|---|
| macOS, Accelerate (default) | bit-identical, every decision identical (validation.md) |
| macOS, `portable-dsp` | 18 test clips: decisions identical except one near-tie band at one hop in 2 of 36 renders; PCM at most 17 LSB off (24-bit, about −114 dBFS), at most 4 LSB outside the two loudest clips (validation.md) |
| Linux / Windows | portable DSP and the platform's libm (sinf/cosf/powf…); expected to match macOS portable within a few LSB but **not measured** |

The vDSP DFT takes a different rounding path when both output planes are 64-byte aligned.
Swift Arrays sit at 32 mod 64, and the Rust port pins the same phase (`Phased` in
`src/render/regression.rs`). Aether's own output therefore depends on heap alignment. In
practice it is stable because of that Swift Array layout.
