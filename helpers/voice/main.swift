// chat-voice: turns speech into text on this Mac for Chat, with Apple's SpeechAnalyzer.
//
// Usage: chat-voice              listen to the microphone until "stop" (or EOF) on stdin
//        chat-voice --pcm        capture 16 kHz mono f32 PCM + levels as binary frames (for Handy)
//        chat-voice --file PATH  transcribe an audio file instead (for tests)
//        chat-voice --probe      say whether speech input can work here, without the microphone
//
// Prints one JSON object per line on stdout; src/voice.rs parses them.
// Under `--pcm`, writes `[u8 tag][u32 le len][payload]` frames: tag 1 = JSON event, tag 2 = f32 PCM.

import AVFoundation
import Foundation
import Speech

struct Event: Encodable {
    var type: String
    var text: String?
    var value: Double?
    var progress: Double?
    var code: String?
    var message: String?
}

struct ProbeAnswer: Encodable {
    var available: Bool
    var reason: String?
}

let outputLock = NSLock()
nonisolated(unsafe) var binaryFramedMode = false

/// Writes one binary frame `[u8 tag][u32 le len][payload]` to stdout.
func emitFrame(_ tag: UInt8, _ payload: Data) {
    var len = UInt32(payload.count).littleEndian
    var header = Data(capacity: 5)
    header.append(tag)
    withUnsafeBytes(of: &len) { header.append(contentsOf: $0) }
    outputLock.withLock {
        FileHandle.standardOutput.write(header)
        if !payload.isEmpty {
            FileHandle.standardOutput.write(payload)
        }
    }
}

/// Writes one JSON line (or tag-1 binary frame in `--pcm` mode) straight to stdout.
func emit(_ value: some Encodable) {
    var line = try! JSONEncoder().encode(value)
    if binaryFramedMode {
        emitFrame(1, line)
    } else {
        line.append(0x0A)
        outputLock.withLock { FileHandle.standardOutput.write(line) }
    }
}

func fail(_ code: String, _ message: String) -> Never {
    emit(Event(type: "error", code: code, message: message))
    exit(1)
}

func rounded(_ value: Double) -> Double { (value * 100).rounded() / 100 }

protocol Transcript: SpeechModuleResult {
    var text: AttributedString { get }
}
extension SpeechTranscriber.Result: Transcript {}
extension DictationTranscriber.Result: Transcript {}

/// Prints settled text as `final` and the unsettled tail as `volatile`.
func report<Results: AsyncSequence>(_ results: Results) async where Results.Element: Transcript {
    do {
        for try await result in results {
            emit(Event(type: result.isFinal ? "final" : "volatile", text: String(result.text.characters)))
        }
    } catch {
        fail("engine_failed", "Speech recognition stopped: \(error.localizedDescription)")
    }
}

func supportedLocale() async -> Locale? {
    SpeechTranscriber.isAvailable
        ? await SpeechTranscriber.supportedLocale(equivalentTo: .current)
        : await DictationTranscriber.supportedLocale(equivalentTo: .current)
}

/// The best engine for this Mac, and a task that prints its results until it finishes.
func makeTranscriber(_ locale: Locale) -> (any SpeechModule, Task<Void, Never>) {
    if SpeechTranscriber.isAvailable {
        let transcriber = SpeechTranscriber(locale: locale, preset: .progressiveTranscription)
        return (transcriber, Task { await report(transcriber.results) })
    }
    let transcriber = DictationTranscriber(
        locale: locale, contentHints: [], transcriptionOptions: [.punctuation],
        reportingOptions: [.volatileResults], attributeOptions: [])
    return (transcriber, Task { await report(transcriber.results) })
}

/// Installs the on-device model if it is missing, printing `preparing` while it runs.
func installAssets(for module: any SpeechModule) async {
    do {
        guard let request = try await AssetInventory.assetInstallationRequest(supporting: [module]) else { return }
        emit(Event(type: "preparing"))
        let progress = Task {
            while true {
                try await Task.sleep(for: .milliseconds(250))
                emit(Event(type: "preparing", progress: rounded(request.progress.fractionCompleted)))
            }
        }
        defer { progress.cancel() }
        try await request.downloadAndInstall()
    } catch {
        fail("unavailable", "The speech model could not be installed: \(error.localizedDescription)")
    }
}

func requireMicrophone() async {
    switch AVCaptureDevice.authorizationStatus(for: .audio) {
    case .authorized: return
    case .notDetermined: if await AVCaptureDevice.requestAccess(for: .audio) { return }
    default: break
    }
    fail("mic_denied", "Microphone access is denied.")
}

/// Takes audio buffers, prints their level and passes them on in the target format.
final class Feeder: @unchecked Sendable {
    let format: AVAudioFormat
    let onConverted: (AVAudioPCMBuffer) -> Void
    private var converter: AVAudioConverter?
    private var levelSum: Float = 0
    private var levelFrames = 0

    init(format: AVAudioFormat, onConverted: @escaping (AVAudioPCMBuffer) -> Void) {
        self.format = format
        self.onConverted = onConverted
    }

    func feed(_ buffer: AVAudioPCMBuffer) {
        reportLevels(buffer)
        guard let converted = convert(buffer) else { fail("engine_failed", "The audio could not be converted.") }
        onConverted(converted)
    }

    /// One level per 50 ms of audio, across buffer edges: peak-channel RMS, with -50 dB as 0 and full scale as 1.
    private func reportLevels(_ buffer: AVAudioPCMBuffer) {
        guard let channels = buffer.floatChannelData else { return }
        let channelCount = max(Int(buffer.format.channelCount), 1)
        let window = max(Int(buffer.format.sampleRate / 20), 1)
        for index in 0..<Int(buffer.frameLength) {
            var peakSq: Float = 0
            for ch in 0..<channelCount {
                let s = channels[ch][index]
                let sq = s * s
                if sq > peakSq { peakSq = sq }
            }
            levelSum += peakSq
            levelFrames += 1
            guard levelFrames >= window else { continue }
            let decibels = 20 * log10(max((levelSum / Float(levelFrames)).squareRoot(), 1e-6))
            emit(Event(type: "level", value: rounded(Double(min(max((decibels + 50) / 50, 0), 1)))))
            levelSum = 0
            levelFrames = 0
        }
    }

    /// Always copies into a new buffer, so the source buffer can be reused by its owner.
    private func convert(_ buffer: AVAudioPCMBuffer) -> AVAudioPCMBuffer? {
        if converter?.inputFormat != buffer.format {
            converter = AVAudioConverter(from: buffer.format, to: format)
        }
        let frames = (Double(buffer.frameLength) * format.sampleRate / buffer.format.sampleRate).rounded(.up)
        guard let converter,
            let output = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: AVAudioFrameCount(frames) + 1)
        else { return nil }
        var given = false
        var error: NSError?
        let status = converter.convert(to: output, error: &error) { _, inputStatus in
            if given {
                inputStatus.pointee = .noDataNow
                return nil
            }
            given = true
            inputStatus.pointee = .haveData
            return buffer
        }
        return status == .error ? nil : output
    }
}

func startMicrophone(_ feeder: Feeder) -> AVAudioEngine {
    let engine = AVAudioEngine()
    let input = engine.inputNode
    let format = input.outputFormat(forBus: 0)
    guard format.sampleRate > 0 else { fail("engine_failed", "No microphone is connected.") }
    // 100 ms is the shortest tap buffer macOS supports; Feeder splits it into 50 ms levels.
    input.installTap(onBus: 0, bufferSize: AVAudioFrameCount(format.sampleRate / 10), format: format) { buffer, _ in
        feeder.feed(buffer)
    }
    engine.prepare()
    do {
        try engine.start()
    } catch {
        fail("engine_failed", "The microphone could not start: \(error.localizedDescription)")
    }
    return engine
}

func feedFile(_ path: String, _ feeder: Feeder) {
    do {
        let file = try AVAudioFile(forReading: URL(fileURLWithPath: path))
        let chunk = AVAudioFrameCount(file.processingFormat.sampleRate / 10)  // 100 ms, like the mic tap
        while file.framePosition < file.length {
            guard let buffer = AVAudioPCMBuffer(pcmFormat: file.processingFormat, frameCapacity: chunk) else { break }
            try file.read(into: buffer)
            feeder.feed(buffer)
        }
    } catch {
        fail("engine_failed", "The audio file could not be read: \(error.localizedDescription)")
    }
}

/// Returns on a `stop` line or when stdin closes (Chat quit or died).
func waitForStop() async {
    do {
        for try await line in FileHandle.standardInput.bytes.lines
        where line.trimmingCharacters(in: .whitespaces) == "stop" {
            return
        }
    } catch {}
}

func transcribe(file: String?) async -> Never {
    guard let locale = await supportedLocale() else {
        fail("locale_unsupported", "Speech recognition doesn't support this Mac's language.")
    }
    if file == nil { await requireMicrophone() }
    let (transcriber, reader) = makeTranscriber(locale)
    await installAssets(for: transcriber)
    guard let format = await SpeechAnalyzer.bestAvailableAudioFormat(compatibleWith: [transcriber]) else {
        fail("unavailable", "Speech recognition has no audio format for this Mac.")
    }
    let (inputs, continuation) = AsyncStream.makeStream(of: AnalyzerInput.self)
    let analyzer = SpeechAnalyzer(modules: [transcriber])
    do {
        try await analyzer.start(inputSequence: inputs)
    } catch {
        fail("engine_failed", "Speech recognition could not start: \(error.localizedDescription)")
    }
    let feeder = Feeder(format: format) { converted in
        continuation.yield(AnalyzerInput(buffer: converted))
    }
    if let file {
        emit(Event(type: "ready"))
        feedFile(file, feeder)
    } else {
        let engine = startMicrophone(feeder)
        emit(Event(type: "ready"))
        await waitForStop()
        engine.stop()
        engine.inputNode.removeTap(onBus: 0)
    }
    continuation.finish()
    do {
        try await analyzer.finalizeAndFinishThroughEndOfInput()
    } catch {
        fail("engine_failed", "Speech recognition could not finish: \(error.localizedDescription)")
    }
    await reader.value
    emit(Event(type: "done"))
    exit(0)
}

/// Capture raw 16 kHz mono Float32 PCM + level events as binary frames for Handy's worker.
func capturePcm() async -> Never {
    binaryFramedMode = true
    await requireMicrophone()
    guard let format = AVAudioFormat(
        commonFormat: .pcmFormatFloat32,
        sampleRate: 16_000,
        channels: 1,
        interleaved: false
    ) else {
        fail("unavailable", "Could not configure 16 kHz mono audio format.")
    }
    let feeder = Feeder(format: format) { converted in
        let count = Int(converted.frameLength)
        guard count > 0, let samples = converted.floatChannelData?[0] else { return }
        let bytes = Data(bytes: samples, count: count * MemoryLayout<Float>.size)
        emitFrame(2, bytes)
    }
    let engine = startMicrophone(feeder)
    emit(Event(type: "ready"))
    await waitForStop()
    engine.stop()
    engine.inputNode.removeTap(onBus: 0)
    emit(Event(type: "done"))
    exit(0)
}

let arguments = Array(CommandLine.arguments.dropFirst())
switch arguments.first {
case "--probe":
    if await supportedLocale() != nil {
        emit(ProbeAnswer(available: true))
    } else {
        emit(ProbeAnswer(available: false, reason: "Speech recognition doesn't support this Mac's language."))
    }
case "--pcm":
    await capturePcm()
case "--file" where arguments.count == 2:
    await transcribe(file: arguments[1])
case nil:
    await transcribe(file: nil)
default:
    FileHandle.standardError.write(Data("usage: chat-voice [--probe | --pcm | --file PATH]\n".utf8))
    exit(2)
}
