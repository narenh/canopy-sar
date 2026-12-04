"""Adds decision logging (and nothing else) to copies of AetherEngine's Swift sources.

Every edit inserts a `traceLog(...)` call or the counter it needs; none changes arithmetic or
control flow. Each anchor must match exactly once, so a changed upstream file fails loudly.
Usage: python3 -I instrument.py <dir with the copied .swift files>
"""
import sys, pathlib

def edit(path, pairs):
    p = pathlib.Path(path); s = p.read_text()
    for old, new in pairs:
        n = s.count(old)
        if n != 1: sys.exit(f"{p.name}: anchor found {n} times: {old[:80]!r}")
        s = s.replace(old, new)
    p.write_text(s)

d = pathlib.Path(sys.argv[1])

edit(d / "ObjectMetadataHold.swift", [
    ("        if let generation, generation != block.configurationGeneration {\n",
     "        if let generation, generation != block.configurationGeneration {\n            traceLog(\"hold generation \\(generation) -> \\(block.configurationGeneration)\")\n"),
    ("            held[0].prepend(ObjectAudioMetadataUpdate(frameOffset: 0, states: firstStates))\n            armed = false\n",
     "            held[0].prepend(ObjectAudioMetadataUpdate(frameOffset: 0, states: firstStates))\n            armed = false\n            traceLog(\"hold release metadata held=\\(held.count)\")\n"),
    ("        } else if !hasObjects || heldFrames > Self.maxHeldFrames {\n            armed = false\n",
     "        } else if !hasObjects || heldFrames > Self.maxHeldFrames {\n            armed = false\n            traceLog(\"hold release \\(hasObjects ? \"max\" : \"noobjects\") held=\\(held.count)\")\n"),
    ("        guard !held.isEmpty else { return }\n        armed = false\n",
     "        guard !held.isEmpty else { return }\n        armed = false\n        traceLog(\"hold releaseAll held=\\(held.count)\")\n"),
])

edit(d / "PeakLimiter.swift", [
    ("    private var deepestGain: Float = 1\n",
     "    private var deepestGain: Float = 1\n    private var traceLimiting = false\n    private var traceFrames: UInt64 = 0\n"),
    ("            guard envelope > Self.threshold else { continue }\n",
     "            let traceOn = envelope > Self.threshold\n            if traceOn != traceLimiting { traceLimiting = traceOn; traceLog(\"limiter \\(traceOn ? \"on\" : \"off\") at \\(traceFrames + UInt64(i))\") }\n            guard envelope > Self.threshold else { continue }\n"),
    ("            deepestGain = min(deepestGain, gain)\n        }\n",
     "            deepestGain = min(deepestGain, gain)\n        }\n        traceFrames += UInt64(frameCount)\n"),
])

edit(d / "BedRegression.swift", [
    ("    private var snapshot = ObjectAudioGainSnapshot()\n",
     "    private var snapshot = ObjectAudioGainSnapshot()\n    private var traceHops: UInt64 = 0\n    private var traceDecisions = \"\"\n"),
    ("        synthesize()\n    }\n",
     "        synthesize()\n        traceHops += 1\n    }\n"),
    ("        guard let gains, active.contains(true) else {\n",
     "        guard let gains, active.contains(true) else {\n            traceLog(\"reg hop \\(traceHops) fallback\")\n"),
    ("        let L = cholesky, Z = inverseL, ZH = inverseLH\n",
     "        let L = cholesky, Z = inverseL, ZH = inverseLH\n        traceDecisions = \"\"\n"),
    ("            guard trace > 1e-12 else { continue }\n",
     "            guard trace > 1e-12 else { traceDecisions += \" \\(b):t\"; continue }\n"),
    ("            guard factor(cr, ci, reg: reg, into: L, nb: nb) else { continue }\n",
     "            guard factor(cr, ci, reg: reg, into: L, nb: nb) else { traceDecisions += \" \\(b):f\"; continue }\n"),
    ("            if eo > 1e-15 {\n                let r = eo / trace\n                if r > bounds.upperBound { g = (bounds.upperBound / r).squareRoot() }\n                else if r < bounds.lowerBound { g = (bounds.lowerBound / r).squareRoot() }\n            }\n",
     "            if eo > 1e-15 {\n                let r = eo / trace\n                if r > bounds.upperBound { g = (bounds.upperBound / r).squareRoot(); traceDecisions += \" \\(b):u\" }\n                else if r < bounds.lowerBound { g = (bounds.lowerBound / r).squareRoot(); traceDecisions += \" \\(b):l\" }\n            } else { traceDecisions += \" \\(b):z\" }\n"),
    ("        var one: Float = 1\n",
     "        traceLog(\"reg hop \\(traceHops) active=\\(active.map { $0 ? \"1\" : \"0\" }.joined())\\(traceDecisions)\")\n        var one: Float = 1\n"),
])

edit(d / "TrueHDObjectAudioDecoder.swift", [
    ("            reset()\n            selfResetCount += 1\n            throw failure\n        }\n        guard status == TRUEHD_ATMOS_OK else { throw error(status) }\n    }\n",
     "            reset()\n            selfResetCount += 1\n            traceLog(\"truehd self-reset (push panic)\")\n            throw failure\n        }\n        guard status == TRUEHD_ATMOS_OK else { throw error(status) }\n    }\n"),
    ("            reset()\n            selfResetCount += 1\n            throw failure\n        }\n        guard status == TRUEHD_ATMOS_OK else { throw error(status) }\n\n",
     "            reset()\n            selfResetCount += 1\n            traceLog(\"truehd self-reset (pull panic)\")\n            throw failure\n        }\n        guard status == TRUEHD_ATMOS_OK else { throw error(status) }\n\n"),
])

edit(d / "DTSXObjectAudioDecoder.swift", [
    ("    private func skip(frames: Int) {\n",
     "    private func skip(frames: Int) {\n        traceLog(\"dtsx skip \\(frames) frames at \\(inputFrames)\")\n"),
    ("        if priming > 0 {\n            priming -= 1\n",
     "        if priming > 0 {\n            priming -= 1\n            traceLog(\"dtsx priming frame at \\(offset)\")\n"),
    ("        pending.append(Pending(samples: samples, frameCount: frames, inputFrameOffset: offset,\n",
     "        let traceFold = Self.foldGain(presentation: presentation) ?? Self.standardFoldGain\n        traceLog(\"dtsx frame at \\(offset) n=\\(frames) ch=\\(layout.nb_channels) pres=\\(presentation) fold=\\(String(traceFold.bitPattern, radix: 16)) disc=\\(discontinuity)\")\n        pending.append(Pending(samples: samples, frameCount: frames, inputFrameOffset: offset,\n"),
])
print("instrumented", d)
