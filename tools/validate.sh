#!/usr/bin/env bash
# Bit-exactness check of canopy-sar's renderer against AetherEngine's own Swift renderer.
#
#   tools/validate.sh <SourcePackages/checkouts dir> <clip.mkv>:<audio stream index>:<truehd|dtsx> ...
#
# For each clip: dump the audio track's packets, render them with the Swift reference
# (tools/aether-reference, built -O like a shipping AetherEngine) and with canopy-sar, in 7.1.4 and
# 9.1.6, then compare the decision logs line by line and the 24-bit PCM byte by byte. Then render the
# clip to the served MP4 and compare the PCM track inside it against the Swift reference too.
# macOS only. Clips and outputs go to $WORK (default: a temp dir), never the repo.
# PORTABLE=<canopy-sar binary built with --features portable-dsp> also checks that build: its decision
# logs must match too, and its PCM difference from the reference is reported.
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
    if [ -n "${PORTABLE:-}" ]; then
      # A portable-DSP build (cargo build --release --features portable-dsp): decisions must match;
      # the PCM is reported (max LSB difference, differing samples), not required to be identical.
      "$PORTABLE" render-pcm "$WORK/$name.pkts" "$WORK/$name.$layout.portable.pcmrec" --codec "$codec" --layout "$layout" --trace "$WORK/$name.$layout.portable.trace" 2>/dev/null
      if cmp -s "$WORK/$name.$layout.swift.trace" "$WORK/$name.$layout.portable.trace"; then pt="decisions identical"
      else pt="DECISIONS DIFFER"; status=1; fi
      p="$("$PORTABLE" compare-pcm "$WORK/$name.$layout.swift.pcmrec" "$WORK/$name.$layout.portable.pcmrec" --channels "$ch")" || true
      echo "$name $codec $layout portable: $pt; $p"
    fi
    # The same track through the MP4 the server produces (rendered in one pass).
    order=$([ "$layout" = 9.1.6 ] && echo "" || echo 0,1,2,3,6,7,4,5,8,9,10,11)
    "$SAR" render "$clip" "$WORK/$name.$layout.mp4" --audio "$index" --layout "$layout" 2>/dev/null
    python3 "$ROOT/tools/mp4-pcm.py" "$WORK/$name.$layout.mp4" "$WORK/$name.$layout.mp4.pcmrec" "$ch" $order
    m="$(python3 "$ROOT/tools/compare-span.py" "$WORK/$name.$layout.swift.pcmrec" "$WORK/$name.$layout.mp4.pcmrec" "$ch" | tail -1)" || status=1
    echo "$name $codec $layout MP4: $m"
    rm -f "$WORK/$name.$layout.mp4"
  done
done
exit $status
