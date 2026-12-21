// Native development bridge. Keep ScreenCaptureKit and AVFoundation objects on the Mac.
import AppKit
import AVFoundation
import ScreenCaptureKit
import VideoToolbox
import Metal

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

struct CancelledCapture: Error {}

final class Controls: @unchecked Sendable {
    enum Action { case run, pause, stop }
    private let lock = NSLock()
    private var action: Action = .run
    var current: Action { lock.withLock { action } }

    func listen() {
        DispatchQueue.global().async {
            while let line = readLine() {
                self.lock.withLock {
                    guard self.action != .stop else { return }
                    switch line {
                    case "pause": self.action = .pause
                    case "resume": self.action = .run
                    case "stop": self.action = .stop
                    default: break
                    }
                }
                if self.current == .stop { return }
            }
            self.lock.withLock { self.action = .stop }
        }
    }
}

func report(_ phase: String) {
    print("state=\(phase)")
    fflush(stdout)
}

@available(macOS 15, *)
final class Picker: NSObject, SCContentSharingPickerObserver, @unchecked Sendable {
    private let parent: pid_t
    private var request: CheckedContinuation<SCContentFilter, Error>?

    init(parent: pid_t) { self.parent = parent }

    @MainActor func choose(window: Bool, controls: Controls) async throws -> SCContentFilter {
        let picker = SCContentSharingPicker.shared
        var config = SCContentSharingPickerConfiguration()
        config.allowedPickerModes = window ? .singleWindow : .singleDisplay
        config.allowsChangingSelectedContent = false
        config.excludedBundleIDs = ["io.github.s4njee.snapctl"]
        let windows = CGWindowListCopyWindowInfo([.excludeDesktopElements], kCGNullWindowID)
            as? [[String: Any]] ?? []
        config.excludedWindowIDs = windows.compactMap {
            guard ($0[kCGWindowOwnerPID as String] as? NSNumber)?.int32Value == parent else { return nil }
            return ($0[kCGWindowNumber as String] as? NSNumber)?.intValue
        }
        picker.defaultConfiguration = config
        picker.add(self)
        picker.isActive = true
        let timer = Timer.scheduledTimer(withTimeInterval: 0.1, repeats: true) { _ in
            if controls.current == .stop { self.finish(.failure(CancelledCapture())) }
        }
        defer { timer.invalidate(); picker.remove(self) }
        return try await withCheckedThrowingContinuation { continuation in
            request = continuation
            picker.present(using: window ? .window : .display)
        }
    }

    private func finish(_ result: Result<SCContentFilter, Error>) {
        DispatchQueue.main.async {
            self.request?.resume(with: result)
            self.request = nil
        }
    }

    func contentSharingPicker(_ picker: SCContentSharingPicker, didCancelFor stream: SCStream?) {
        finish(.failure(CancelledCapture()))
    }
    func contentSharingPicker(_ picker: SCContentSharingPicker, didUpdateWith filter: SCContentFilter, for stream: SCStream?) {
        if #available(macOS 15.2, *), filter.style == .window,
           filter.includedWindows.contains(where: {
               $0.owningApplication?.processID == parent
                   || $0.owningApplication?.bundleIdentifier == "io.github.s4njee.snapctl"
           }) {
            finish(.failure(Failure("Choose a window outside Snapctl.")))
        } else {
            finish(.success(filter))
        }
    }
    func contentSharingPickerStartDidFailWithError(_ error: Error) { finish(.failure(error)) }
}

@available(macOS 15, *)
final class Writer: NSObject, SCStreamOutput, SCStreamDelegate, @unchecked Sendable {
    let queue = DispatchQueue(label: "snapctl.media")
    let file: AVAssetWriter
    let encoder: VTCompressionSession
    let copyPool: CVPixelBufferPool?
    let duration: CMTime?
    let interval: CMTime
    let codec: String
    var video: AVAssetWriterInput?
    var sound: [SCStreamOutputType: AVAssetWriterInput] = [:]
    var audioPackets: [SCStreamOutputType: Int] = [:]
    var pausedAt: CMTime?
    var skipped = CMTime.zero
    var rejectBefore = CMTime.invalid
    var sourceEnded = false
    var first: CMTime?
    var last: CMTime?
    var submitted: CMTime?
    var frames = 0, drops = 0, copies = 0, pending = 0
    var failure: Error?

    init(_ url: URL, _ config: SCStreamConfiguration, copy: Bool, duration: Int?, codec: String) throws {
        file = try AVAssetWriter(outputURL: url, fileType: .mov)
        interval = config.minimumFrameInterval
        self.codec = codec
        self.duration = duration.map { CMTime(value: Int64($0), timescale: 1) }
        let pixelAttributes = [
            kCVPixelBufferPixelFormatTypeKey as String: config.pixelFormat as NSNumber,
            kCVPixelBufferWidthKey as String: config.width as NSNumber,
            kCVPixelBufferHeightKey as String: config.height as NSNumber,
            kCVPixelBufferIOSurfacePropertiesKey as String: [:] as NSDictionary
        ] as CFDictionary
        let specification = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true]
        var session: VTCompressionSession?
        try check(VTCompressionSessionCreate(allocator: nil, width: Int32(config.width), height: Int32(config.height),
            codecType: codec == "hevc" ? kCMVideoCodecType_HEVC : kCMVideoCodecType_H264,
            encoderSpecification: specification as CFDictionary, imageBufferAttributes: pixelAttributes,
            compressedDataAllocator: nil, outputCallback: nil, refcon: nil, compressionSessionOut: &session),
            "Creating the hardware \(codec) encoder")
        guard let session else { throw Failure("The hardware encoder is unavailable") }
        encoder = session
        var pool: CVPixelBufferPool?
        if copy {
            try check(CVPixelBufferPoolCreate(nil, nil, pixelAttributes, &pool), "Creating diagnostic buffer pool")
        }
        copyPool = pool
        super.init()
        try check(VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_RealTime, value: kCFBooleanTrue), "Setting real-time encoding")
        try check(VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_AllowFrameReordering, value: kCFBooleanFalse), "Disabling frame reordering")
        try check(VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_ExpectedFrameRate, value: 30 as NSNumber), "Setting frame rate hint")
        try check(VTSessionSetProperty(encoder, key: kVTCompressionPropertyKey_MaxKeyFrameIntervalDuration, value: 2 as NSNumber), "Setting keyframe interval")
        try check(VTCompressionSessionPrepareToEncodeFrames(encoder), "Preparing the hardware encoder")
        var hardware: CFTypeRef?
        try check(VTSessionCopyProperty(encoder, key: kVTCompressionPropertyKey_UsingHardwareAcceleratedVideoEncoder,
                                       allocator: nil, valueOut: &hardware), "Checking actual hardware use")
        guard hardware as? Bool == true else { throw Failure("VideoToolbox did not select hardware \(codec)") }
        if config.capturesAudio { try addAudio(.audio, named: "System Audio", channels: 2) }
        if config.captureMicrophone { try addAudio(.microphone, named: "Microphone", channels: 1) }
    }

    deinit { VTCompressionSessionInvalidate(encoder) }

    private func addAudio(_ type: SCStreamOutputType, named name: String, channels: Int) throws {
        let track = AVAssetWriterInput(mediaType: .audio, outputSettings: [
            AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 48000,
            AVNumberOfChannelsKey: channels, AVEncoderBitRateKey: channels * 64000
        ])
        let title = AVMutableMetadataItem()
        title.identifier = .commonIdentifierTitle
        title.value = name as NSString
        track.metadata = [title]
        track.expectsMediaDataInRealTime = true
        guard file.canAdd(track) else { throw Failure("Cannot add \(name) track") }
        file.add(track)
        sound[type] = track
    }

    func setPaused(_ paused: Bool) {
        let now = CMClockGetTime(CMClockGetHostTimeClock())
        if paused {
            pausedAt = now
        } else if let pausedAt {
            skipped = skipped + (now - pausedAt)
            self.pausedAt = nil
            rejectBefore = now
        }
    }

    private func shifted(_ sample: CMSampleBuffer, by offset: CMTime) throws -> CMSampleBuffer {
        var timing = try sample.sampleTimingInfos()
        for index in timing.indices {
            timing[index].presentationTimeStamp = timing[index].presentationTimeStamp - offset
            if timing[index].decodeTimeStamp.isValid {
                timing[index].decodeTimeStamp = timing[index].decodeTimeStamp - offset
            }
        }
        return try CMSampleBuffer(copying: sample, withNewTiming: timing)
    }

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        queue.async {
            if (error as NSError).code == SCStreamError.Code.userStopped.rawValue {
                self.sourceEnded = true
            } else {
                self.failure = error
            }
        }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard failure == nil, sample.isValid else { return }
        let original = sample.presentationTimeStamp
        guard pausedAt == nil, original.isNumeric, !rejectBefore.isValid || original >= rejectBefore else { return }
        let pts = original - skipped
        if let submitted, let duration, pts >= submitted + duration { return }

        if type != .screen {
            if let first, pts >= first, let track = sound[type], track.isReadyForMoreMediaData {
                do {
                    let adjusted = skipped == .zero ? sample : try shifted(sample, by: skipped)
                    if track.append(adjusted) { audioPackets[type, default: 0] += 1 }
                    else { failure = file.error ?? Failure("Audio write failed") }
                } catch { failure = error }
            }
            return
        }

        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let status = attachments.first?[.status] as? Int, status == SCFrameStatus.complete.rawValue,
              var pixels = sample.imageBuffer else { return }
        guard pending < 4 else { drops += 1; return }
        do {
            if let copyPool { pixels = try pixelCopy(pixels, using: copyPool); copies += 1 }
            pending += 1
            let status = VTCompressionSessionEncodeFrame(encoder, imageBuffer: pixels,
                presentationTimeStamp: pts, duration: interval, frameProperties: nil, infoFlagsOut: nil) {
                [weak self] status, flags, encoded in
                guard let self else { return }
                self.queue.async {
                    self.pending -= 1
                    if status != noErr { self.failure = Failure("Video encoding failed (\(status))"); return }
                    if flags.contains(.frameDropped) { self.drops += 1; return }
                    if let encoded { self.append(encoded) }
                }
            }
            if status != noErr { pending -= 1 }
            try check(status, "Submitting a video frame")
            if submitted == nil { submitted = pts }
        } catch { failure = error }
    }

    private func append(_ sample: CMSampleBuffer) {
        guard failure == nil else { return }
        if video == nil {
            let input = AVAssetWriterInput(mediaType: .video, outputSettings: nil, sourceFormatHint: sample.formatDescription)
            input.expectsMediaDataInRealTime = true
            guard file.canAdd(input) else { failure = Failure("Cannot mux hardware video"); return }
            file.add(input)
            guard file.startWriting() else { failure = file.error ?? Failure("Cannot write movie"); return }
            file.startSession(atSourceTime: sample.presentationTimeStamp)
            first = sample.presentationTimeStamp
            video = input
        }
        guard let video, video.isReadyForMoreMediaData else { drops += 1; return }
        if video.append(sample) {
            last = sample.presentationTimeStamp
            frames += 1
        } else { failure = file.error ?? Failure("Video write failed") }
    }

    private func pixelCopy(_ source: CVPixelBuffer, using pool: CVPixelBufferPool) throws -> CVPixelBuffer {
        var destination: CVPixelBuffer?
        try check(CVPixelBufferPoolCreatePixelBuffer(nil, pool, &destination), "Allocating a diagnostic frame")
        guard let target = destination, CVPixelBufferGetPlaneCount(source) == 2 else {
            throw Failure("Unexpected NV12 frame")
        }
        try check(CVPixelBufferLockBaseAddress(source, .readOnly), "Locking source pixels")
        defer { CVPixelBufferUnlockBaseAddress(source, .readOnly) }
        try check(CVPixelBufferLockBaseAddress(target, []), "Locking copied pixels")
        defer { CVPixelBufferUnlockBaseAddress(target, []) }
        for plane in 0..<2 {
            guard let src = CVPixelBufferGetBaseAddressOfPlane(source, plane),
                  let dst = CVPixelBufferGetBaseAddressOfPlane(target, plane) else { throw Failure("Missing NV12 plane") }
            let srcStride = CVPixelBufferGetBytesPerRowOfPlane(source, plane)
            let dstStride = CVPixelBufferGetBytesPerRowOfPlane(target, plane)
            let width = CVPixelBufferGetWidthOfPlane(source, plane) * (plane == 0 ? 1 : 2)
            for row in 0..<CVPixelBufferGetHeightOfPlane(source, plane) {
                memcpy(dst + row * dstStride, src + row * srcStride, width)
            }
        }
        CVBufferPropagateAttachments(source, target)
        return target
    }

    func finish(config: SCStreamConfiguration, stoppedAt: CMTime, cancelled: Bool) async throws {
        // The completion callbacks enqueue mux work. Drain them before closing the movie.
        try check(VTCompressionSessionCompleteFrames(encoder, untilPresentationTimeStamp: .invalid), "Draining hardware encoder")
        try queue.sync {
            if let failure { throw failure }
            guard let first, let last, let video, frames > 0 else {
                if cancelled { throw CancelledCapture() }
                throw Failure("No screen frames")
            }
            for (type, track) in sound {
                guard audioPackets[type, default: 0] > 0 else {
                    throw Failure(type == .microphone ? "Microphone produced no samples" : "System audio produced no samples")
                }
                track.markAsFinished()
            }
            let end = duration.map { first + $0 } ?? max(last + interval, (pausedAt ?? stoppedAt) - skipped)
            file.endSession(atSourceTime: end)
            video.markAsFinished()
            let adapter = MTLCreateSystemDefaultDevice()?.name ?? "Apple Silicon"
            print("adapter=\(adapter) encoder=VideoToolbox/\(codec.uppercased()) hardware=true format=NV12 size=\(config.width)x\(config.height) frames=\(frames) drops=\(drops) explicit_copies=\(copies) source_ended=\(sourceEnded ? 1 : 0) system_packets=\(audioPackets[.audio, default: 0]) mic_packets=\(audioPackets[.microphone, default: 0]) first_pts_s=\(first.seconds) last_pts_s=\(last.seconds)")
        }
        await file.finishWriting()
        guard file.status == .completed else { throw file.error ?? Failure("Finalization failed") }
    }
}

private func check(_ status: OSStatus, _ operation: String) throws {
    guard status == noErr else { throw Failure("\(operation) failed (\(status))") }
}

@available(macOS 15, *)
@MainActor final class Capture {
    var fixture: NSWindow?
    var ticker: Timer?
    var fixtureAudio: AVAudioEngine?

    private func playFixtureTone() throws {
        let engine = AVAudioEngine()
        let player = AVAudioPlayerNode()
        guard let format = AVAudioFormat(standardFormatWithSampleRate: 48000, channels: 1),
              let tone = AVAudioPCMBuffer(pcmFormat: format, frameCapacity: 48000),
              let samples = tone.floatChannelData?[0] else {
            throw Failure("Cannot create fixture tone")
        }
        tone.frameLength = 48000
        for frame in 0..<Int(tone.frameLength) {
            samples[frame] = 0.04 * sinf(2 * .pi * 440 * Float(frame) / 48000)
        }
        engine.attach(player)
        engine.connect(player, to: engine.mainMixerNode, format: format)
        player.scheduleBuffer(tone, at: nil, options: .loops)
        try engine.start()
        player.play()
        fixtureAudio = engine
    }

    private func microphones() -> [AVCaptureDevice] {
        AVCaptureDevice.DiscoverySession(deviceTypes: [.microphone, .external], mediaType: .audio,
                                         position: .unspecified).devices
    }

    func testSource() async throws -> SCContentFilter {
        let window = NSWindow(contentRect: NSRect(x: 40, y: 80, width: 480, height: 270),
                              styleMask: [.titled], backing: .buffered, defer: false)
        fixture = window
        window.title = "Snapctl test clock"
        let text = NSTextField(labelWithString: "00.00")
        text.frame = NSRect(x: 40, y: 85, width: 400, height: 100)
        text.font = .monospacedDigitSystemFont(ofSize: 72, weight: .medium)
        text.alignment = .center
        window.contentView?.addSubview(text)
        window.orderFrontRegardless()
        let start = CACurrentMediaTime()
        ticker = Timer.scheduledTimer(withTimeInterval: 1/30, repeats: true) { _ in
            text.stringValue = String(format: "%05.2f", CACurrentMediaTime() - start)
        }
        try await Task.sleep(for: .milliseconds(400))
        let content = try await SCShareableContent.currentProcess
        guard let own = content.windows.first(where: { $0.windowID == CGWindowID(window.windowNumber) }) else {
            throw Failure("Test window unavailable in this login session")
        }
        return SCContentFilter(desktopIndependentWindow: own)
    }

    private func requireMicrophone() async throws {
        guard await AVCaptureDevice.requestAccess(for: .audio) else {
            throw Failure("Microphone access denied. Enable Snapctl in System Settings → Privacy & Security → Microphone.")
        }
    }

    func run() async throws {
        defer {
            fixtureAudio?.stop()
            ticker?.invalidate()
            fixture?.orderOut(nil)
            SCContentSharingPicker.shared.isActive = false
        }
        let args = CommandLine.arguments
        if args.count == 2, args[1] == "--microphone-access" {
            try await requireMicrophone()
            return
        }
        if args.count == 2, args[1] == "--microphones" {
            let devices = microphones().map { ["id": $0.uniqueID, "name": $0.localizedName] }
            FileHandle.standardOutput.write(try JSONSerialization.data(withJSONObject: devices))
            return
        }
        guard (10...11).contains(args.count), let seconds = Int(args[3]), let parent = pid_t(args[7])
        else { throw Failure("Invalid capture request") }
        let interactive = args.last == "--interactive"
        let codec = args[8]
        guard codec == "h264" || codec == "hevc" else { throw Failure("Choose H.264 or HEVC") }
        let controls = Controls()
        if interactive { controls.listen() }
        let url = URL(fileURLWithPath: args[1])
        let filter: SCContentFilter
        if args[2] == "fixture" { filter = try await testSource() }
        else { filter = try await Picker(parent: parent).choose(window: args[2] == "window", controls: controls) }
        guard controls.current != .stop else { throw CancelledCapture() }
        // Bind the watchdog to stream startup. Interactive recordings have no duration limit.
        let startup = DispatchWorkItem {
            fputs("ScreenCaptureKit timed out. Check the logged-in desktop and try again.\n", stderr)
            exit(1)
        }
        defer { startup.cancel() }
        let config = SCStreamConfiguration()
        let scale = CGFloat(filter.pointPixelScale)
        var rect = filter.contentRect
        if args[2] == "region" {
            rect.origin = .zero
            rect = rect.insetBy(dx: rect.width/4, dy: rect.height/4)
            config.sourceRect = rect
        }
        config.width = Int(rect.width * scale) & ~1
        config.height = Int(rect.height * scale) & ~1
        guard config.width >= 2, config.height >= 2 else { throw Failure("Invalid source dimensions") }
        config.showsCursor = false
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.minimumFrameInterval = CMTime(value: 1, timescale: 30)
        if args[6] == "png" {
            DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(20), execute: startup)
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
            let bitmap = NSBitmapImageRep(cgImage: image)
            guard let data = bitmap.representation(using: .png, properties: [:]) else { throw Failure("PNG failed") }
            try data.write(to: url, options: .withoutOverwriting)
            return
        }
        config.pixelFormat = kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange
        config.capturesAudio = args[5] == "system" || args[5] == "both"
        config.captureMicrophone = args[5] == "mic" || args[5] == "both"
        config.excludesCurrentProcessAudio = args[2] != "fixture"
        config.sampleRate = 48000
        config.channelCount = 2
        if args[2] == "fixture" && config.capturesAudio { try playFixtureTone() }
        if config.captureMicrophone {
            try await requireMicrophone()
            if !args[9].isEmpty {
                guard microphones().contains(where: { $0.uniqueID == args[9] }) else {
                    throw Failure("The selected microphone is disconnected. Choose an available input.")
                }
                config.microphoneCaptureDeviceID = args[9]
            }
        }
        let writer = try Writer(url, config, copy: args[4] == "copy", duration: interactive ? nil : seconds,
                                codec: codec)
        let stream = SCStream(filter: filter, configuration: config, delegate: writer)
        try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: writer.queue)
        if config.capturesAudio {
            try stream.addStreamOutput(writer, type: .audio, sampleHandlerQueue: writer.queue)
        }
        if config.captureMicrophone {
            try stream.addStreamOutput(writer, type: .microphone, sampleHandlerQueue: writer.queue)
        }
        guard controls.current != .stop else { throw CancelledCapture() }
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(20), execute: startup)
        try await stream.startCapture()
        startup.cancel()
        report("recording")
        let deadline = ContinuousClock.now + .seconds(seconds)
        var paused = false
        while interactive || ContinuousClock.now < deadline {
            let action = controls.current
            if action == .stop || writer.queue.sync(execute: { writer.failure != nil || writer.sourceEnded }) { break }
            if (action == .pause) != paused {
                paused.toggle()
                writer.queue.sync { writer.setPaused(paused) }
                report(paused ? "paused" : "recording")
            }
            try await Task.sleep(for: .milliseconds(50))
        }
        let stoppedAt = CMClockGetTime(CMClockGetHostTimeClock())
        report("finalizing")
        if !writer.queue.sync(execute: { writer.sourceEnded }) {
            do { try await stream.stopCapture() }
            catch {
                if (error as NSError).code != SCStreamError.Code.userStopped.rawValue {
                    throw writer.queue.sync { writer.failure } ?? error
                }
            }
        }
        try await writer.finish(config: config, stoppedAt: stoppedAt, cancelled: controls.current == .stop)
    }
}

@main struct Bridge {
    @MainActor static func main() {
        guard #available(macOS 15, *) else { fputs("Requires macOS 15 or newer\n", stderr); exit(1) }
        let app = NSApplication.shared
        app.setActivationPolicy(.accessory)
        Task { @MainActor in
            do { try await Capture().run(); exit(0) }
            catch is CancelledCapture { exit(2) }
            catch { fputs("\(error)\n", stderr); exit(1) }
        }
        app.run()
    }
}
