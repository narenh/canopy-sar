#!/usr/bin/env bash
# Builds the FFmpeg canopy-sar links against: FFmpeg n8.1.3 (the release FFmpegBuild 3.19.x
# ships) with FFmpegBuild's dca-xll-x-heights patch (#798), static, only the components used.
#
#   scripts/build-ffmpeg.sh [prefix]     default prefix: third_party/ffmpeg/<os>-<arch>
#
# The result is what build.rs finds through FFMPEG_DIR (or the default prefix).
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
VERSION="n8.1.3"
COMMIT="1041abdc962f4cc4f394aa8de9dc5236c0c3b9e7"
OS="$(uname -s | tr '[:upper:]' '[:lower:]')"; ARCH="$(uname -m)"
PREFIX="${1:-$ROOT/third_party/ffmpeg/$OS-$ARCH}"
SRC="${FFMPEG_SRC:-$ROOT/third_party/ffmpeg-src}"
JOBS="$( (command -v nproc >/dev/null && nproc) || sysctl -n hw.ncpu)"

if [ ! -d "$SRC/.git" ]; then
  git clone --depth 1 --branch "$VERSION" https://git.ffmpeg.org/ffmpeg.git "$SRC" \
    || git clone --depth 1 --branch "$VERSION" https://github.com/FFmpeg/FFmpeg.git "$SRC"
fi
HEAD="$(git -C "$SRC" rev-parse HEAD)"
[ "$HEAD" = "$COMMIT" ] || { echo "FFmpeg checkout is $HEAD, expected $COMMIT ($VERSION)"; exit 1; }
git -C "$SRC" checkout -q -- . && git -C "$SRC" clean -qfdx
git -C "$SRC" apply "$ROOT/patches/dca-xll-x-heights.patch"

cd "$SRC"
./configure --prefix="$PREFIX" \
  --enable-static --disable-shared --enable-pic \
  --disable-autodetect --disable-doc --disable-debug --disable-network \
  --disable-programs --enable-ffprobe \
  --disable-avdevice --disable-avfilter --disable-swscale --disable-swresample \
  --disable-everything \
  --enable-protocol=file \
  --enable-demuxer=matroska --enable-demuxer=mov --enable-demuxer=mpegts \
  --enable-demuxer=dts --enable-demuxer=truehd \
  --enable-muxer=mp4 --enable-muxer=mov \
  --enable-decoder=dca --enable-decoder=truehd --enable-decoder=mlp \
  --enable-decoder=pcm_s24le \
  --enable-parser=dca --enable-parser=mlp --enable-parser=h264 --enable-parser=hevc \
  --enable-parser=av1 --enable-parser=vc1 --enable-parser=mpegvideo \
  --enable-bsf=extract_extradata \
  ${FFMPEG_EXTRA_CONFIGURE:-}
make -j"$JOBS"
make install
echo "FFmpeg $VERSION + x_heights installed in $PREFIX"
