#!/usr/bin/env bash
# Builds tools/aether-reference against an AetherEngine checkout and its resolved packages
# (LibTrueHD's TrueHD.xcframework, FFmpegBuild's xcframeworks: the binaries AetherEngine ships).
#
#   tools/aether-reference/build.sh <SourcePackages/checkouts dir> [optimisation, default -O]
#
# macOS only. Output: tools/aether-reference/out/aether-reference
set -euo pipefail
HERE="$(cd "$(dirname "$0")" && pwd)"
CHECKOUTS="$(cd "$1" && pwd)"
OPT="${2:--O}"
AE="$CHECKOUTS/AetherEngine/Sources/AetherEngine"
SP="$AE/Audio/Spatial"
OUT="$HERE/out"; SRC="$OUT/src"
if [ -z "${KEEP_SRC:-}" ]; then
rm -rf "$OUT"; mkdir -p "$SRC"
for f in SpatialSpeakerLayout AllocentricPanner ObjectAudioPlacement ObjectMetadataHold PeakLimiter \
         BedRegression ObjectAudioDecoding TrueHDObjectAudioDecoder DTSXObjectAudioDecoder; do
  cp "$SP/$f.swift" "$SRC/"
done
cp "$AE/Decoder/ParserInit.swift" "$AE/FFmpegErrorConstants.swift" "$SRC/"
chmod u+w "$SRC"/*.swift
# SpatialBedBuffer from SpatialBedOutput.swift (the rest of that file needs CoreMedia/APAC types).
python3 -I - "$SP/SpatialBedOutput.swift" "$SRC/SpatialBedBuffer.swift" <<'PY'
import sys
s = open(sys.argv[1]).read()
start = s.index("/// Planar float planes, one per bed channel")
end = s.index("/// One packet of the delivered bed")
open(sys.argv[2], "w").write("import Foundation\n\n" + s[start:end])
PY
[ "${INSTRUMENT:-1}" = 0 ] || python3 -I "$HERE/instrument.py" "$SRC"
cp "$HERE/main.swift" "$HERE/Trace.swift" "$SRC/"
fi
THD="$CHECKOUTS/LibTrueHD/TrueHD.xcframework/macos-arm64_x86_64"
FFB="$CHECKOUTS/FFmpegBuild/Sources"
FW=(); for x in "$FFB"/*.xcframework; do FW+=(-F "$x/macos-arm64_x86_64"); done
swiftc $OPT -swift-version 5 -D TrueHDObjectAudio -D DTSXObjectAudio -module-name AetherReference \
  -I "$THD/Headers" -L "$THD" -ltruehd_atmos \
  "${FW[@]}" -framework AetherLibavcodec -framework AetherLibavutil \
  $(for x in "$FFB"/*.xcframework; do echo -Xlinker -rpath -Xlinker "$x/macos-arm64_x86_64"; done) \
  -framework Accelerate -framework AudioToolbox \
  "$SRC"/*.swift -o "$OUT/aether-reference"
echo "built $OUT/aether-reference"
