import Foundation

/// Decision log, the same lines canopy-sar's `render::trace` writes.
nonisolated(unsafe) var traceHandle: FileHandle?
nonisolated(unsafe) var traceBuffer = Data()
func traceLog(_ line: @autoclosure () -> String) {
    guard traceHandle != nil else { return }
    traceBuffer.append(contentsOf: Array((line() + "\n").utf8))
    if traceBuffer.count > 1 << 20 { traceFlush() }
}
func traceFlush() {
    guard let h = traceHandle, !traceBuffer.isEmpty else { return }
    h.write(traceBuffer)
    traceBuffer.removeAll(keepingCapacity: true)
}
/// The engine's log; the harness drops it.
enum EngineLog { static func emit(_ s: String, category: Any? = nil) {} }
/// What DTSXObjectAudioDecoder reads of ObjectAudioRendering.swift (which needs the APAC types).
enum ObjectAudioRendering { static let sampleRate = 48_000 }
