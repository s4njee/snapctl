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

@available(macOS 15, *)
final class Picker: NSObject, SCContentSharingPickerObserver {
    private var request: CheckedContinuation<SCContentFilter, Error>?

    @MainActor func choose(window: Bool) async throws -> SCContentFilter {
        let picker = SCContentSharingPicker.shared
        var config = SCContentSharingPickerConfiguration()
        config.allowedPickerModes = window ? .singleWindow : .singleDisplay
        config.allowsChangingSelectedContent = false
        picker.defaultConfiguration = config
        picker.add(self)
        picker.isActive = true
        defer { picker.remove(self) }
        return try await withCheckedThrowingContinuation { continuation in
            request = continuation
            picker.present()
        }
    }

    private func finish(_ result: Result<SCContentFilter, Error>) {
        DispatchQueue.main.async {
            self.request?.resume(with: result)
            self.request = nil
        }
    }

    func contentSharingPicker(_ picker: SCContentSharingPicker, didCancelFor stream: SCStream?) {
        finish(.failure(Failure("Selection cancelled")))
    }
    func contentSharingPicker(_ picker: SCContentSharingPicker, didUpdateWith filter: SCContentFilter, for stream: SCStream?) {
        finish(.success(filter))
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
    let duration: CMTime
    var first: CMTime?
    var last: CMTime?
    var frames = 0, drops = 0, copies = 0, audioPackets = 0
    var failure: Error?

    init(_ url: URL, _ config: SCStreamConfiguration, copy: Bool, duration: Int) throws {
        file = try AVAssetWriter(outputURL: url, fileType: .mov)
        copyPixels = copy
        self.duration = CMTime(value: Int64(duration), timescale: 1)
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

    func stream(_ stream: SCStream, didStopWithError error: Error) {
        queue.async { self.failure = error }
    }

    func stream(_ stream: SCStream, didOutputSampleBuffer sample: CMSampleBuffer, of type: SCStreamOutputType) {
        guard failure == nil, sample.isValid else { return }
        let pts = sample.presentationTimeStamp
        if let first, pts >= first + duration { return }
        if type != .screen {
            if let first, pts >= first, let sound, sound.isReadyForMoreMediaData {
                if sound.append(sample) { audioPackets += 1 }
                else { failure = file.error ?? Failure("Audio write failed") }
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

    func run() async throws {
        defer { ticker?.invalidate(); fixture?.orderOut(nil) }
        let args = CommandLine.arguments
        guard args.count == 7, let seconds = Int(args[3]) else { throw Failure("Invalid capture request") }
        let url = URL(fileURLWithPath: args[1])
        let filter: SCContentFilter
        if args[2] == "fixture" { filter = try await testSource() }
        else { filter = try await Picker().choose(window: args[2] == "window") }
        // A disconnected ReplayKit service can leave a start request pending indefinitely.
        DispatchQueue.global().asyncAfter(deadline: .now() + .seconds(seconds + 20)) {
            fputs("ScreenCaptureKit timed out. Check the logged-in desktop and try again.\n", stderr)
            exit(1)
        }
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
        config.showsCursor = false
        config.pixelFormat = kCVPixelFormatType_32BGRA
        config.minimumFrameInterval = CMTime(value: 1, timescale: 30)
        if args[6] == "png" {
            let image = try await SCScreenshotManager.captureImage(contentFilter: filter, configuration: config)
            let bitmap = NSBitmapImageRep(cgImage: image)
            guard let data = bitmap.representation(using: .png, properties: [:]) else { throw Failure("PNG failed") }
            try data.write(to: url, options: .withoutOverwriting)
            return
        }
        config.capturesAudio = args[5] == "system"
        config.captureMicrophone = args[5] == "mic"
        if config.captureMicrophone {
            guard await AVCaptureDevice.requestAccess(for: .audio) else { throw Failure("Microphone access denied") }
        }
        let writer = try Writer(url, config, copy: args[4] == "copy", duration: seconds)
        let stream = SCStream(filter: filter, configuration: config, delegate: writer)
        try stream.addStreamOutput(writer, type: .screen, sampleHandlerQueue: writer.queue)
        if config.capturesAudio || config.captureMicrophone {
            try stream.addStreamOutput(writer, type: config.capturesAudio ? .audio : .microphone,
                                       sampleHandlerQueue: writer.queue)
        }
        try await stream.startCapture()
        let deadline = ContinuousClock.now + .seconds(seconds)
        while ContinuousClock.now < deadline {
            try await Task.sleep(for: .milliseconds(100))
            if writer.queue.sync(execute: { writer.failure != nil }) { break }
        }
        do { try await stream.stopCapture() }
        catch { throw writer.queue.sync { writer.failure } ?? error }
        try writer.queue.sync {
            if let failure = writer.failure { throw failure }
            guard let first = writer.first, let last = writer.last, writer.frames > 0 else { throw Failure("No screen frames") }
            if writer.sound != nil && writer.audioPackets == 0 { throw Failure("Selected audio source produced no samples") }
            writer.file.endSession(atSourceTime: first + CMTime(value: Int64(seconds), timescale: 1))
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
            catch { fputs("\(error)\n", stderr); exit(1) }
        }
        app.run()
    }
}
