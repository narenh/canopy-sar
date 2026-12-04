#!/usr/bin/env bash
# Bit-exactness check of canopy-sar's renderer against AetherEngine's own Swift renderer.
#
#   tools/validate.sh <SourcePackages/checkouts dir> <clip.mkv>:<audio stream index>:<truehd|dtsx> ...
#
# For each clip: dump the audio track's packets, render them with the Swift reference
# (tools/aether-reference, built -O like a shipping AetherEngine) and with canopy-sar, in 7.1.4 and
# 9.1.6, then compare the decision logs line by line and the 24-bit PCM byte by byte.
# macOS only. Clips and outputs go to $WORK (default: a temp dir), never the repo.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/.." && pwd)"
CHECKOUTS="$1"; shift
WORK="${WORK:-$(mktemp -d)}"
(cd "$ROOT" && cargo build --release -q)
"$ROOT/tools/aether-reference/build.sh" "$CHECKOUTS" -O >/dev/null
SAR="$ROOT/target/release/canopy-sar"; REF="$ROOT/tools/aether-reference/out/aether-reference"
status=0
for spec in "$@"; do
  IFS=: read -r clip index codec <<<"$spec"
  name="$(basename "$clip" .mkv)"
  "$SAR" dump-packets "$clip" --audio "$index" "$WORK/$name.pkts" 2>/dev/null
  for layout in 7.1.4 9.1.6; do
    ch=$([ "$layout" = 9.1.6 ] && echo 16 || echo 12)
    "$REF" "$WORK/$name.pkts" "$WORK/$name.$layout.swift.pcmrec" "$codec" "$layout" "$WORK/$name.$layout.swift.trace" >/dev/null
    "$SAR" render-pcm "$WORK/$name.pkts" "$WORK/$name.$layout.rust.pcmrec" --codec "$codec" --layout "$layout" --trace "$WORK/$name.$layout.rust.trace" 2>/dev/null
    if cmp -s "$WORK/$name.$layout.swift.trace" "$WORK/$name.$layout.rust.trace"; then
      t="decisions identical ($(wc -l < "$WORK/$name.$layout.rust.trace" | tr -d ' ') lines)"
    else t="DECISIONS DIFFER"; status=1; fi
    r="$("$SAR" compare-pcm "$WORK/$name.$layout.swift.pcmrec" "$WORK/$name.$layout.rust.pcmrec" --channels "$ch")" || status=1
    echo "$name $codec $layout: $t; $r"
  done
done
exit $status
