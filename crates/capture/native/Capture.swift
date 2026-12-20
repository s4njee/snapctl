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
    private var parent: pid_t = 0
    private var request: CheckedContinuation<SCContentFilter, Error>?

    @MainActor func choose(window: Bool, parent: pid_t, controls: Controls) async throws -> SCContentFilter {
        self.parent = parent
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
final class Writer: NSObject, SCStreamOutput, SCStreamDelegate {
    let queue = DispatchQueue(label: "snapctl.media")
    let file: AVAssetWriter
    let video: AVAssetWriterInput
    let sound: AVAssetWriterInput?
    let adaptor: AVAssetWriterInputPixelBufferAdaptor
    let copyPixels: Bool
    let duration: CMTime?
    var pausedAt: CMTime?
    var skipped = CMTime.zero
    var rejectBefore = CMTime.invalid
    var sourceEnded = false
    var first: CMTime?
    var last: CMTime?
    var frames = 0, drops = 0, copies = 0, audioPackets = 0
    var failure: Error?

    init(_ url: URL, _ config: SCStreamConfiguration, copy: Bool, duration: Int?) throws {
        file = try AVAssetWriter(outputURL: url, fileType: .mov)
        copyPixels = copy
        self.duration = duration.map { CMTime(value: Int64($0), timescale: 1) }
        let spec = [kVTVideoEncoderSpecification_RequireHardwareAcceleratedVideoEncoder as String: true]
        video = AVAssetWriterInput(mediaType: .video, outputSettings: [
            AVVideoCodecKey: AVVideoCodecType.h264,
            AVVideoWidthKey: config.width, AVVideoHeightKey: config.height,
            AVVideoEncoderSpecificationKey: spec
        ])
        video.expectsMediaDataInRealTime = true
        adaptor = AVAssetWriterInputPixelBufferAdaptor(assetWriterInput: video, sourcePixelBufferAttributes: [
            kCVPixelBufferPixelFormatTypeKey as String: config.pixelFormat,
            kCVPixelBufferWidthKey as String: config.width,
            kCVPixelBufferHeightKey as String: config.height
        ])
        file.add(video)
        if config.capturesAudio || config.captureMicrophone {
            let track = AVAssetWriterInput(mediaType: .audio, outputSettings: [
                AVFormatIDKey: kAudioFormatMPEG4AAC, AVSampleRateKey: 48000,
                AVNumberOfChannelsKey: 2, AVEncoderBitRateKey: 128000
            ])
            track.expectsMediaDataInRealTime = true
            file.add(track)
            sound = track
        } else { sound = nil }
        guard file.startWriting() else { throw file.error ?? Failure("Cannot start hardware encoder") }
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
        if let first, let duration, pts >= first + duration { return }
        if type != .screen {
            if let first, pts >= first, let sound, sound.isReadyForMoreMediaData {
                do {
                    let adjusted = skipped == .zero ? sample : try shifted(sample, by: skipped)
                    if sound.append(adjusted) { audioPackets += 1 }
                    else { failure = file.error ?? Failure("Audio write failed") }
                } catch { failure = error }
            }
            return
        }
        guard let attachments = CMSampleBufferGetSampleAttachmentsArray(sample, createIfNecessary: false) as? [[SCStreamFrameInfo: Any]],
              let info = attachments.first,
              let status = info[.status] as? Int,
              status == SCFrameStatus.complete.rawValue,
              var pixels = sample.imageBuffer else { return }
        if first == nil { file.startSession(atSourceTime: pts); first = pts }
        guard video.isReadyForMoreMediaData else { drops += 1; return }
        if copyPixels {
            var destination: CVPixelBuffer?
            guard let pool = adaptor.pixelBufferPool,
                  CVPixelBufferPoolCreatePixelBuffer(nil, pool, &destination) == kCVReturnSuccess,
                  let target = destination else { drops += 1; return }
            guard CVPixelBufferLockBaseAddress(pixels, .readOnly) == kCVReturnSuccess else { drops += 1; return }
            let source = pixels
            defer { CVPixelBufferUnlockBaseAddress(source, .readOnly) }
            guard CVPixelBufferLockBaseAddress(target, []) == kCVReturnSuccess else { drops += 1; return }
            defer { CVPixelBufferUnlockBaseAddress(target, []) }
            let srcStride = CVPixelBufferGetBytesPerRow(source), dstStride = CVPixelBufferGetBytesPerRow(target)
            guard let src = CVPixelBufferGetBaseAddress(source), let dst = CVPixelBufferGetBaseAddress(target),
                  CVPixelBufferGetWidth(source) == CVPixelBufferGetWidth(target),
                  CVPixelBufferGetHeight(source) == CVPixelBufferGetHeight(target) else {
                failure = Failure("Unexpected frame geometry"); return
            }
            for row in 0..<CVPixelBufferGetHeight(source) {
                memcpy(dst + row * dstStride, src + row * srcStride, CVPixelBufferGetWidth(source) * 4)
            }
            copies += 1
            pixels = target
        }
        if adaptor.append(pixels, withPresentationTime: pts) {
            last = pts
            frames += 1
        } else { failure = file.error ?? Failure("Video write failed") }
    }
}

@available(macOS 15, *)
@MainActor final class Capture {
    var fixture: NSWindow?
    var ticker: Timer?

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
            ticker?.invalidate()
            fixture?.orderOut(nil)
            SCContentSharingPicker.shared.isActive = false
        }
        let args = CommandLine.arguments
        if args.count == 2, args[1] == "--microphone-access" {
            try await requireMicrophone()
            return
        }
        guard (8...9).contains(args.count), let seconds = Int(args[3]), let parent = pid_t(args[7])
        else { throw Failure("Invalid capture request") }
        let interactive = args.last == "--interactive"
        let controls = Controls()
        if interactive { controls.listen() }
        let url = URL(fileURLWithPath: args[1])
        let filter: SCContentFilter
        if args[2] == "fixture" { filter = try await testSource() }
        else { filter = try await Picker().choose(window: args[2] == "window", parent: parent, controls: controls) }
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
        config.capturesAudio = args[5] == "system"
        config.captureMicrophone = args[5] == "mic"
        if config.captureMicrophone {
            try await requireMicrophone()
        }
        let writer = try Writer(url, config, copy: args[4] == "copy", duration: interactive ? nil : seconds)
        let stream = SCStream(filter: filter, configuration: config, delegate: writer)
        try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: writer.queue)
        if config.capturesAudio || config.captureMicrophone {
            try stream.addStreamOutput(writer, type: config.capturesAudio ? .audio : .microphone,
                                       sampleHandlerQueue: writer.queue)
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
        report("finalizing")
        if !writer.queue.sync(execute: { writer.sourceEnded }) {
            do { try await stream.stopCapture() }
            catch {
                if (error as NSError).code != SCStreamError.Code.userStopped.rawValue {
                    throw writer.queue.sync { writer.failure } ?? error
                }
            }
        }
        try writer.queue.sync {
            if let failure = writer.failure { throw failure }
            guard let first = writer.first, let last = writer.last, writer.frames > 0 else {
                if controls.current == .stop { throw CancelledCapture() }
                throw Failure("No screen frames")
            }
            if writer.sound != nil && writer.audioPackets == 0 { throw Failure("Selected audio source produced no samples") }
            let end = interactive ? last + config.minimumFrameInterval : first + CMTime(value: Int64(seconds), timescale: 1)
            writer.file.endSession(atSourceTime: end)
            writer.video.markAsFinished()
            writer.sound?.markAsFinished()
            let adapter = MTLCreateSystemDefaultDevice()?.name ?? "Apple Silicon"
            print("adapter=\(adapter) encoder=VideoToolbox/H264 hardware=required format=BGRA size=\(config.width)x\(config.height) frames=\(writer.frames) drops=\(writer.drops) explicit_copies=\(writer.copies) first_pts_s=\(first.seconds) last_pts_s=\(last.seconds)")
        }
        await writer.file.finishWriting()
        guard writer.file.status == .completed else { throw writer.file.error ?? Failure("Finalization failed") }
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
