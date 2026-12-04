# canopy-sar for Linux, amd64 and arm64:
#   docker buildx build --platform linux/amd64,linux/arm64 -t canopy-sar .
#   docker run -d --name canopy-sar -p 32402:32402 canopy-sar serve --allow-host <plex host>
# Linux builds use the portable DSP (no Accelerate); see docs/platforms.md for what that means
# for bit-exactness against AetherEngine.

FROM rust:1-bookworm AS build
RUN apt-get update && apt-get install -y --no-install-recommends \
        nasm clang libclang-dev pkg-config git make ca-certificates \
    && rm -rf /var/lib/apt/lists/*
WORKDIR /src
# FFmpeg first: it changes least, so its layer is reused across code changes.
COPY scripts scripts
COPY patches patches
RUN scripts/build-ffmpeg.sh /opt/ffmpeg
ENV FFMPEG_DIR=/opt/ffmpeg
COPY Cargo.toml Cargo.lock build.rs ./
COPY src src
RUN cargo build --release --locked && strip target/release/canopy-sar

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y --no-install-recommends ca-certificates \
    && rm -rf /var/lib/apt/lists/* \
    && useradd --system --uid 10001 --no-create-home canopy
COPY --from=build /src/target/release/canopy-sar /usr/local/bin/canopy-sar
COPY LICENSE COPYING.GPL NOTICE /usr/share/doc/canopy-sar/
USER canopy
ENV RUST_LOG=info,truehd=error
EXPOSE 32402
ENTRYPOINT ["canopy-sar"]
CMD ["serve"]
