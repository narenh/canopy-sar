// Reference harness: AetherEngine's own renderer (its Swift sources, compiled unmodified apart from
// decision logging, see instrument.py) run over a canopy-sar packet file. Writes the same PCM
// record file `canopy-sar render-pcm` writes, so the two can be compared byte for byte.
//
//   aether-reference <packets.pkts> <out.pcmrec> <truehd|dtsx> <layout> [trace.txt]
//
// `Bridge` below is SpatialAudioBridge's linear-PCM path (feed, renderAndEncode, place,
// encodeSilence, drainSplitter, encodePending, flush) with the encoder pipeline replaced by
// PCMBedPacker.interleave, copied from SpatialAudioBridge.swift / SpatialBedOutput.swift.
import Foundation

let args = CommandLine.arguments
guard args.count >= 5, let layout = SpatialSpeakerLayout(rawValue: args[4]) else {
    FileHandle.standardError.write("usage: aether-reference <pkts> <out.pcmrec> <truehd|dtsx> <layout> [trace]\n".data(using: .utf8)!)
    exit(2)
}
if args.count >= 6 {
    FileManager.default.createFile(atPath: args[5], contents: nil)
    traceHandle = FileHandle(forWritingAtPath: args[5])
}

// Packet file: "CSPK", then per packet i64 pts48 (Int64.min unset), u32 size, bytes.
let raw = try! Data(contentsOf: URL(fileURLWithPath: args[1]))
var packets: [(Int64?, Data)] = []
raw.withUnsafeBytes { (b: UnsafeRawBufferPointer) in
    precondition(b.count >= 4 && b[0] == 0x43 && b[1] == 0x53 && b[2] == 0x50 && b[3] == 0x4B, "not a packet file")
    var i = 4
    while i + 12 <= b.count {
        let pts = b.loadUnaligned(fromByteOffset: i, as: Int64.self)
        let n = Int(b.loadUnaligned(fromByteOffset: i + 8, as: UInt32.self))
        packets.append((pts == Int64.min ? nil : pts, Data(b[(i + 12)..<(i + 12 + n)])))
        i += 12 + n
    }
}

/// `PCMBedPacker.interleave`, verbatim but for the plane type.
func interleave(_ planes: [UnsafeMutablePointer<Float>], from offset: Int, frames: Int) -> Data {
    let channels = planes.count
    var data = Data(count: frames * channels * 3)
    data.withUnsafeMutableBytes { raw in
        let out = raw.bindMemory(to: UInt8.self).baseAddress!
        var i = 0
        for f in 0..<frames {
            for c in 0..<channels {
                let scaled = (planes[c][offset + f] * 8_388_608).rounded()
                let v = Int32(max(-8_388_608, min(8_388_607, scaled)))
                out[i] = UInt8(truncatingIfNeeded: v)
                out[i + 1] = UInt8(truncatingIfNeeded: v >> 8)
                out[i + 2] = UInt8(truncatingIfNeeded: v >> 16)
                i += 3
            }
        }
    }
    return data
}

final class Bridge {
    static let sampleRate = 48_000
    static let encodeChunkFrames = 2048
    static let maxSilenceFillFrames = sampleRate * 5
    let layout: SpatialSpeakerLayout
    let decoder: ObjectAudioDecoding
    var placement: ObjectAudioPlacement?
    var placementGeneration = -1
    var limiter = PeakLimiter(sampleRate: Bridge.sampleRate)
    var output: SpatialBedBuffer
    var pendingFrames = 0
    var splitter: BedRegression?
    var gainSnapshot = ObjectAudioGainSnapshot()
    var heldBack: Int { splitter?.backlog ?? 0 }
    var originFrame: Int64?
    var encoderStartFrame: Int64?
    var encoderFramesIn: Int64 = 0
    var nextExpectedInputOffset: Int64?
    var drainedAtEOF = false
    var decoderSelfResetsSeen = 0
    var reanchorPending = false
    var out: FileHandle
    var frames = 0

    init(layout: SpatialSpeakerLayout, decoder: ObjectAudioDecoding, out: FileHandle) {
        self.layout = layout; self.decoder = decoder; self.out = out
        output = SpatialBedBuffer(channels: layout.channelCount, capacity: Self.encodeChunkFrames * 4)
    }

    func feed(_ data: Data, pts: Int64?) {
        guard data.count > 0 else { return }
        do {
            try data.withUnsafeBytes { try decoder.push($0) }
        } catch {
            traceLog("bridge push failed")
            noteDecoderSelfReset()
            return
        }
        if originFrame == nil, let pts { originFrame = pts }
        do {
            while let block = try decoder.nextBlock() { try renderAndEncode(block) }
        } catch {
            traceLog("bridge decode failed")
            noteDecoderSelfReset()
        }
    }

    func noteDecoderSelfReset() {
        guard decoder.selfResetCount != decoderSelfResetsSeen else { return }
        decoderSelfResetsSeen = decoder.selfResetCount
        originFrame = nil
        nextExpectedInputOffset = nil
        reanchorPending = encoderStartFrame != nil
    }

    func flush() {
        guard !drainedAtEOF else { return }
        drainedAtEOF = true
        decoder.releaseHeldBlocks()
        do {
            while let block = try decoder.nextBlock() { try renderAndEncode(block) }
        } catch { traceLog("bridge drain of held blocks failed") }
        drainSplitter()
        encodePending()
    }

    func renderAndEncode(_ block: ObjectAudioDecodedBlock) throws {
        guard block.sampleRate == Self.sampleRate else { throw NSError(domain: "rate", code: block.sampleRate) }
        guard block.frameCount > 0 else { return }
        let rebuilt = placement == nil || block.configurationGeneration != placementGeneration
        if rebuilt {
            traceLog("bridge placement \(placement == nil ? "built" : "rebuilt") gen=\(block.configurationGeneration) roles=\(block.roles.count)")
            placement = ObjectAudioPlacement(layout: layout, roles: block.roles)
            placementGeneration = block.configurationGeneration
        }
        if encoderStartFrame == nil {
            encoderStartFrame = (originFrame ?? 0) + block.inputFrameOffset
            traceLog("bridge anchor \(encoderStartFrame!)")
        } else if reanchorPending, let start = encoderStartFrame {
            reanchorPending = false
            let target = (originFrame ?? start + encoderFramesIn + Int64(pendingFrames + heldBack)) + block.inputFrameOffset
            place(at: target)
        } else if let expected = nextExpectedInputOffset, block.inputFrameOffset > expected, let start = encoderStartFrame {
            let end = start + encoderFramesIn + Int64(pendingFrames + heldBack)
            place(at: end + (block.inputFrameOffset - expected))
        }
        nextExpectedInputOffset = block.inputFrameOffset + Int64(block.frameCount)

        output.ensureCapacity(pendingFrames + block.frameCount, keeping: pendingFrames)
        if let bed = block.bed {
            if splitter?.bedRoles != bed.roles || splitter?.folds != bed.folds {
                drainSplitter()
                output.ensureCapacity(pendingFrames + block.frameCount, keeping: pendingFrames)
                traceLog("bridge splitter built bed=\(bed.roles.count) folds=\(bed.folds.count)")
                splitter = BedRegression(layout: layout, bedRoles: bed.roles, folds: bed.folds)
            }
            placement!.apply(block.updates)
            placement!.snapshot(into: &gainSnapshot)
            splitter!.setGains(gainSnapshot)
            pendingFrames += splitter!.process(
                elements: block.planes, bed: bed.planes, frameCount: block.frameCount,
                output: output.planes.map { $0 + pendingFrames })
        } else if let splitter {
            placement!.apply(block.updates)
            pendingFrames += splitter.process(elements: nil, bed: nil, frameCount: block.frameCount,
                                              output: output.planes.map { $0 + pendingFrames })
        } else {
            traceLog("bridge block without bed: silence")
            placement!.apply(block.updates)
            for plane in output.planes { (plane + pendingFrames).update(repeating: 0, count: block.frameCount) }
            pendingFrames += block.frameCount
        }
        if pendingFrames >= Self.encodeChunkFrames { encodePending() }
    }

    func place(at target: Int64) {
        guard let start = encoderStartFrame else { return }
        let end = start + encoderFramesIn + Int64(pendingFrames + heldBack)
        let gap = target - end
        if gap == 0 { return }
        if gap > 0, gap <= Int64(Self.maxSilenceFillFrames) {
            traceLog("bridge silence fill \(gap)")
            encodeSilence(frames: Int(gap))
            return
        }
        drainSplitter()
        encodePending()
        limiter.reset()
        traceLog("bridge re-anchor \(target) (gap \(gap))")
        encoderStartFrame = target
        encoderFramesIn = 0
    }

    func encodeSilence(frames: Int) {
        var remaining = frames
        while remaining > 0 {
            let n = min(remaining, max(Self.encodeChunkFrames - pendingFrames, 0))
            if n == 0 { encodePending(); continue }
            output.ensureCapacity(pendingFrames + n, keeping: pendingFrames)
            if let splitter {
                pendingFrames += splitter.process(elements: nil, bed: nil, frameCount: n, output: output.planes.map { $0 + pendingFrames })
                remaining -= n
                if pendingFrames >= Self.encodeChunkFrames { encodePending() }
                continue
            }
            for plane in output.planes { (plane + pendingFrames).update(repeating: 0, count: n) }
            pendingFrames += n
            remaining -= n
            if pendingFrames >= Self.encodeChunkFrames { encodePending() }
        }
    }

    func drainSplitter() {
        guard let splitter, splitter.backlog > 0 else { return }
        output.ensureCapacity(pendingFrames + splitter.backlog, keeping: pendingFrames)
        pendingFrames += splitter.drain(output: output.planes.map { $0 + pendingFrames })
    }

    func encodePending() {
        guard pendingFrames > 0 else { return }
        let n = pendingFrames
        pendingFrames = 0
        guard let start = encoderStartFrame else { return }
        limiter.process(output.planes, frameCount: n)
        var position = start + encoderFramesIn
        var count = UInt32(n)
        var record = Data(bytes: &position, count: 8)
        record.append(Data(bytes: &count, count: 4))
        record.append(interleave(output.planes, from: 0, frames: n))
        out.write(record)
        encoderFramesIn += Int64(n)
        frames += n
    }
}

let decoder: ObjectAudioDecoding
var renderLayout = layout
switch args[3] {
case "truehd":
    decoder = try! TrueHDObjectAudioDecoder()
case "dtsx":
    let dtsx = try! DTSXObjectAudioDecoder()
    var verdict: DTSXObjectAudioDecoder.Verdict?
    var held = 0
    for (i, p) in packets.enumerated() {
        held += p.1.count
        if i >= 512 || held > 24 << 20 { break }
        verdict = p.1.withUnsafeBytes { dtsx.verdict(feeding: $0) }
        if let verdict {
            switch verdict {
            case .renders(let s): traceLog("dtsx verdict Renders(\"\(s)\")")
            case .refused(let s): traceLog("dtsx verdict Refused(\"\(s)\")")
            }
            break
        }
    }
    guard case .renders = verdict else { print("DTS:X refused: \(String(describing: verdict))"); exit(1) }
    dtsx.reset()
    decoder = dtsx
    renderLayout = layout.dtsxBed
default:
    print("codec: truehd or dtsx"); exit(2)
}

FileManager.default.createFile(atPath: args[2], contents: nil)
let bridge = Bridge(layout: renderLayout, decoder: decoder, out: FileHandle(forWritingAtPath: args[2])!)
let started = Date()
for (pts, data) in packets { bridge.feed(data, pts: pts) }
bridge.flush()
traceFlush()
let secs = Double(bridge.frames) / 48_000
print("\(bridge.frames) frames (\(String(format: "%.1f", secs)) s) in \(String(format: "%.2f", Date().timeIntervalSince(started))) s")
