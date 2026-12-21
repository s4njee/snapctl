# Snapctl — screenshot and screen recorder plan

Build a Rust and GPUI desktop app that stays in the tray, takes a screenshot in one action, and records a display, window or region with the audio the user chooses. A recording should be safe to keep as soon as the user presses Stop. Trimming, compression and animated exports can happen later without risking the original.

**First usable build.** On the Linux workstation, open the tray menu, copy a region as PNG, then record a window with a selected microphone through the RX 9070 XT. Pause, resume, stop and play the file with sound. Repeat on the M1 MacBook Pro from its menu bar before calling the app cross-platform.

## Delivery order

Each row has an exit test. Story IDs below are stable so they can become issues. A checked box means the acceptance test has passed on the applicable platform.

| Milestone | Scope | Exit test |
|---|---|---|
| M0 · Prove the pipeline | E01, E02.1 and early E04, E06 and E09 | Build on Linux and arm64 macOS. Capture real frames and produce a playable hardware-encoded clip on each. Log copies, encoder and timing. |
| M1 · Linux daily use | E02–E07 except E04.4, plus E08.1–2 | Pass the first usable workflow on KDE Plasma Wayland, including denied permission, no tray host and a missing microphone. |
| M2 · M1 Mac parity | E09 plus the shared Linux daily-use workflows | Run the same workflows locally on the Mac, including Retina scaling, permission changes and recovery. |
| M3 · Linux and macOS 1.0 | E04.4, E08.3 and E10–E12 | Complete the codec and animation tests, meet the performance gates and install release builds on both machines. |
| M4 · Windows | E13 | Pass the shared capture, audio, export and recovery suite on Windows hardware. |
| Later · Creator features | E14 | Ship independently after measuring the cost of each feature. |

Start the Mac experiments during M0 so Linux-specific assumptions do not become part of the shared engine. Windows can start once the shared interfaces stabilize.

## Evidence from the development machines

| Target | What is known | What still needs proof |
|---|---|---|
| CachyOS, RX 9070 XT | Mesa 26.3.1, FFmpeg n9.1 and VA-API successfully encoded synthetic frames on the discrete GPU. The Radeon 610M is also present. | Cross-GPU transfers, physical microphone behavior, sustained frame rate and power use. |
| M1 MacBook Pro on local Wi-Fi | M1 Max, macOS 26.6.2, Xcode 27.3. The native GPUI smoke test and hardware-encoded window probe passed over SSH. | Verify the system picker, live audio and thermal behavior on battery and mains. |
| Windows | Future target. | Identify a test PC, establish a supported OS floor and benchmark its graphics driver. |

On this Linux host, the 9070 XT currently resolves to `/dev/dri/by-path/pci-0000:03:00.0-render` and the 610M to `pci-0000:17:00.0-render`. Discover these at runtime. Never assume that the first render node is the intended encoder.

**Local smoke tests.** FFmpeg encoded 60 generated 1920×1080 frames at a nominal 60 fps into Matroska for each of H.264 High, HEVC Main, HEVC Main 10, AV1 Main 8-bit and AV1 Main 10-bit. FFprobe read all 60 frames for each variant. A second test converted a two-second H.264 clip into 320×180 GIF and animated AVIF at 10 fps. FFprobe verified the GIF and libavif's `avifdec` verified the AVIF. Both outputs contained 20 frames spanning two seconds. These checks used generated images and CPU uploads. They establish format support only. Live capture, sustained 60 fps and GPU buffer sharing remain open.

### M0 window capture results

**Exit test passed on the two development machines.** The GPUI smoke test opens and reopens the bar and exercises keyboard navigation, mode and audio selection, and cancellation. The [headless replay workflow](.github/workflows/replay.yml) checks timing and truncation. The M0 prototype used a fixed one-minute duration and a fixed central crop for Region. See the M1 results below for Linux session controls and freeform cropping.

The [reproducible window probes](README.md#hardware-window-probe) produced the following H.264 files. FFprobe decoded the frame counts below. One sampled frame per second yielded 60 distinct images on each direct run. Both recorders reported zero internal drops. The four-second copy runs exercised a separate buffer per submitted frame.

| Source | Path | Input | Direct result | Forced copy |
|---|---|---|---|---|
| Linux XWayland test window | GStreamer VA-API on RX 9070 XT | BGRx 640×360 | 60.031 s, 1,801 frames | 121 frames, 121 explicit copies |
| M1 Max clock window | ScreenCaptureKit and hardware-required VideoToolbox via AVAssetWriter | BGRA 960×604 | 60.000 s, 1,758 frames | 118 frames, 118 explicit copies |

M0 uses GStreamer for Linux capture and FFmpeg for independent verification and fixtures. The macOS adapter is a Swift helper built by Cargo. The tests cover moving windows at a nominal 30 fps. Sustained 4K60 and driver-internal copy counts remain unverified. See the M1 results below for live portal and audio checks.

The [Mac SSH workflow](README.md#hardware-window-probe) starts a fixture in the logged-in desktop session and keeps the clip on the Mac. With the recorder and its helper denied IP networking and the launch SSH connection closed, the M1 Max produced a 60.000 s hardware H.264 clip with 1,762 decoded frames and zero internal drops. The Mac stayed connected to Wi-Fi during this test.

### M1 validation on Linux

KDE Plasma Wayland approved a generated test window through the ScreenCast portal. The RX 9070 XT encoded 178 frames in 6.003 seconds using VA-API H.264 with DMA-BUF input. The same picker produced a 520×320 PNG. Cancelling produced no file, a stale restore token prompted for a fresh selection, and closing the window released the stream so the picker could be reopened. Window-specific tests used only the generated pattern.

At 125% Plasma scaling, dragging, resizing and nudging a region produced the 203×131 PNG shown in the selector. A test recording of an odd crop decoded to 204×132 with one black row and column of padding and 121 hardware-encoded H.264 frames. Automated tests compared the crop pixel by pixel for landscape and rotated fixtures and exercised a negative logical origin at fractional scale.

A separate Wayland client pasted the 203×131 PNG from a tray-started region screenshot. Copy-only created no output directory. Reusing the last region with Both produced a WebP and a clipboard PNG with identical decoded pixels. After restart, Save used the remembered folder and libavif decoded the 650×400 AVIF. A 101×79 color and alpha fixture round-tripped exactly in PNG and WebP, preserved alpha within two channel levels in AVIF, and verified JPEG's white compositing.

A five-second delayed capture included a generated window menu opened during the countdown. The preview supported Escape dismissal and Copy, Save As, Edit and Reveal. The Save As PNG matched the clipboard image pixel for pixel. Edit opened a temporary copy in Gwenview and Reveal selected the saved PNG in Dolphin. Plasma confirmed the capture bar was minimized during display selection.

The screenshot options remembered the UTC date-and-time filename template and a selected folder. After that folder became unwritable, the preview saved the same 810×490 image to a replacement folder and remembered it. The recovered PNG matched the clipboard pixels exactly. A concurrent save test also verified two captures with the same timestamp received distinct names and preserved an existing file.

The capture bar and Recent Captures repainted while open when the Blue tint was selected. Both rendered the Blackbird app surface as `#07080A`, and the selected Purple accent stayed `#9B59D0`. The capture bar matched the Plasma portal accent, accepted a custom hex value, restored accent and tint after restart, and reset to the original colors. Automated RGB tests checked all eight swatches and eight tint choices against xxplorer.

Keyboard navigation selected Follow System and Light on Plasma. High Contrast displayed its own yellow accent and a cyan focus border. The 150% setting enlarged the capture bar from 560×244 to 840×366 logical pixels, persisted across restart, and returned to its original size when switched to 100%. An isolated AT-SPI session read the capture bar’s control names. A live recording showed separate ready, recording and paused symbols, kept the reduced-motion indicator steady, and finalized as playable H.264. An unavailable named microphone displayed the error symbol and text.

The Wayland cursor toggle was verified against a fixed-color window. A decoded crop around the cursor changed 165 luminance samples when enabled. Closing the source during a recording finalized 52 H.264 frames and 85 Opus packets in a 1.70-second file. Closing a paused source also preserved a playable 1.17-second two-track file. A two-pause regression run ended with audio and video packet timestamps within 10 ms, with largest packet gaps of 38 ms and 50 ms respectively.

Plasma registered the Linux tray through StatusNotifierItem. Tray actions saved two screenshots, reused the first session's grant on the second shot, and produced a 60.000-second hardware H.264 clip with 1,801 decoded frames. The isolated login toggle passed desktop entry validation, and the standalone capture bar remained available without a tray watcher.

Plasma Wayland reported a canceled global shortcut request. A duplicate chord was flagged in the native picker and in Snapctl. Rebinding the screenshot to Ctrl+Shift+F7 updated the panel immediately and survived restart. The new chord captured a 520×320 PNG with the source window focused. The recording, pause, resume, and mute chords produced a 6.37-second hardware H.264 and Opus clip. A generated 440 Hz PipeWire microphone tone was audible before and after about 1.5 seconds of silence during mute. Disabling the shortcuts released the chord and the tray still captured a screenshot. With the session bus unavailable, the capture bar remained usable and the shortcut panel reported the connection failure.

Linux live audio used a temporary PipeWire microphone-class source and a separate playback monitor. FFmpeg decoded the 440 Hz microphone tone and 880 Hz playback tone in separate recordings, with the other tone below 0.01% of the selected tone's amplitude. The input test measured −17.5 dBFS, verified a 6 dB gain change, and confirmed silence when muted. A missing default microphone returned an error without falling back to monitor audio. No physical microphone was available. With Both selected, the five-second Opus track contained both tones. With Off selected, FFprobe reported no audio track. A recording with a three-second countdown and two two-second pauses produced 153 H.264 frames and 251 Opus packets in 5.010 seconds. The largest video packet gap was 132 ms, the largest audio packet gap was 20 ms, and the final audio and video packet timestamps were within 2 ms. In a second recording, Keep Capturing left the session paused, and Stop and Quit saved a playable H.264 and Opus clip before the app exited.

The recording settings panel resolved Auto to the RX 9070 XT and distinguished Software from a named GPU. FFprobe decoded H.264 High, 8- and 10-bit HEVC, and 8- and 10-bit AV1 from the discrete GPU and the software encoders. The Radeon 610M encoded H.264 and HEVC and reported AV1 unavailable before recording. Plasma Wayland produced 61 decoded 10-bit AV1 frames from the generated window at 520×320 with the RX 9070 XT and DMA-BUF input.

On Plasma Wayland, the recording settings produced H.264 at 1920×1080 and 24 fps, HEVC at 2560×1440 and 60 fps, AV1 at 3840×2160 and 60 fps, and software H.264 at the source size and 30 fps. Independent decoding confirmed square pixels. Crop detection found the expected black side borders on the fixed-size clips. The settings panel showed the file-size estimate and reported AV1 unavailable on the Radeon 610M.

The RX 9070 XT drove the physical Plasma session. The Radeon 610M alone rendered an isolated Plasma virtual display. With either GPU driving the source, its matching encoder used DMA-BUF input and reported zero application staging uploads. Cross-GPU recordings negotiated system-memory input and reported one VA-API upload per frame. The forced-copy check also reported one explicit deep copy per frame. A one-core software AV1 load test at 4K60 raised the overload warning and dropped 521 late video frames. The remuxed Opus track contained 490 packets with increasing timestamps and a maximum 30 ms packet gap. FFmpeg decoded both tracks without errors.

The Radeon 610M rejected AV1 before capture and the fallback prompt showed the higher CPU cost and the proposed H.264 format. Cancelling created no clip. Approving preserved the chosen window and saved an 8.33-second software H.264 recording. A generated encoder error published the already closed fragment and left the interrupted fragment private. The recovered fragment reached end of stream through the Matroska demuxer and H.264 parser. A normal nine-second segmented Wayland recording remuxed to one playable H.264 and Opus file with a maximum audio packet gap of 21 ms. Joining removes overlapping Opus preroll so segment transitions keep increasing timestamps.

An 11-second Wayland recording contained a mono 440 Hz microphone track and stereo playback with 880 Hz on the left and 1320 Hz on the right. Disconnecting the pinned microphone produced silence on that track. Reconnecting it restored the tone while both playback channels continued. In a second capture, both audio tracks stayed within 20 ms of the video at the end after two pause and resume cycles.

A generated XWayland window was recorded until the second segment was being written. After killing that writer, restarting the desktop app offered one verified segment. Recover published its 90 frames as a three-second Matroska clip and retired the journal. A normal six-second AV1 recording published as WebM with 181 decoded frames and retired its journal.

A 32 MiB test volume dropped below the safety threshold during capture. Snapctl warned, stopped and published a playable 4.17-second file. Moving the destination directory away during another capture stopped the writer and left two completed fragments in the local recovery journal. A file created at the destination during capture was preserved without replacement. A clock regression test covers detection of resume from sleep.

Recent Captures followed an externally renamed file, showed its preview, exported all 90 frames to a new MP4 and renamed the source through the system dialog. Clearing history left the source and export files intact. With history off, a new Wayland PNG saved successfully and the history stayed empty. The Trash command moved a generated PNG into an isolated desktop Trash with its restoration metadata.

## Product and design

The capture bar has two modes, **Screenshot** and **Record**. Both show Display, Window and Region, a thumbnail of the approved source, a delay control and one primary action. Record adds microphone, system sound and a compact quality selector. Show the active encoder and estimated disk use under Details. Save the last settings independently for each mode.

During recording, collapse to a small timer with a recording symbol, audio level, Mute, Pause and Stop. Closing the bar leaves the session controllable from the tray or a fallback window. After capture, offer Copy, Open, Reveal, Edit and Export where applicable. Keep recent captures and queued jobs in a separate window so taking another screenshot never requires dismissing an editor.

### xxplorer appearance contract

Use the current local `xcalibur` working tree as the visual reference. The live picker and theme code contain changes beyond the static design sheets. Capture the values and tests in Snapctl so builds work without a sibling checkout.

| Reference under `xcalibur/` | What to match |
|---|---|
| `xxplorer/design/blackbird-tokens.css` and `crates/gui/blackbird/src/theme.rs` | Blackbird surfaces, typography, spacing and semantic states |
| `xxplorer/crates/xx-ui/src/settings_pane.rs` → `PRESETS` | Swatch names, order and exact RGB values |
| `xxplorer/crates/xx-core/src/config.rs` and `xxplorer/crates/xx-ui/src/settings.rs` | Accent selection, theme defaults and background tint names |
| `xxplorer/crates/xx-ui/src/theme.rs` → `tokens`, `tinted`, `tint_backgrounds` | Tint math, eligible surfaces, exclusions and contrast tests |

**Default appearance.** Start with Blackbird dark, the xxplorer default red accent and Theme’s own background. Use app `#101214`, panel `#0E1012`, toolbar `#131619`, elevated `#1A1E22`, border `#26292E`, primary text `#E8EAED` and muted text `#9AA0A7`. Use IBM Plex Sans for controls and IBM Plex Mono for the timer. Start from the reference's 4 px spacing increments, 3 px control radius, 6 px panel radius and 36 px toolbar. Keep hit targets usable at larger UI scales.

| Blue | Purple | Pink | Red | Orange | Yellow | Green | Graphite |
|---|---|---|---|---|---|---|---|
| `#3478F6` | `#9B59D0` | `#E0569E` | `#E5484D` | `#F08C2C` | `#E7B416` | `#3FA94F` | `#8E8E93` |

**Accent and background are independent.** Offer Theme, desktop accent where available, the eight presets and custom `#RRGGBB`. Preserve the distinction between a default and a deliberate choice. Blackbird's Theme accent is amber `#F59E0B`. The separate Dark and macOS appearances keep their own blue until overridden. High contrast keeps its own palette.

**Background choices.** Theme’s own, Neutral, Blue 220°, Violet 265°, Green 145°, Teal 180°, Red 0° and Brown 28°. In eligible dark themes, compute grey as the mean of the original RGB channels multiplied by 0.45 for backgrounds and 1.0 for borders. Neutral stops there. For a hue, take its fully saturated RGB at 50% lightness, subtract its channel mean, then multiply by `1.5 × min(0.25 × grey, 2/255)` and add grey. Clamp each normalized channel and preserve alpha. Skip light themes, high contrast and Theme’s own. Never tint captured pixels, thumbnails, text or the accent itself.

## Implementation approach

- **Rust workspace.** Keep GPUI views and the application event loop in the desktop crate. Put session state, geometry, presets and capability negotiation in a headless core. Isolate native platform adapters, media processing and recording storage behind small interfaces. Test with generated frames and clocks. Evaluate xxplorer's pinned `gpui-pre` and `gpui-pre-platform` 0.3.5 pair on all targets before adopting it. Keep the app independent of xxplorer's file-manager patches.
- **One session owner.** Tray, shortcuts and GPUI dispatch the same commands. Move through Idle → Selecting → Countdown → Recording ⇄ Paused → Finalizing → Idle. Screenshots take a short path from selection to save or copy. Cancellation releases grants and buffers. Failed finalization hands the file to recovery. Export jobs have their own queue.
- **Media path.** Native capture → timestamped frame → crop, scale and color conversion → encoder → muxer → recoverable local file. Pass owned surface handles with explicit release and synchronization. Prefer GPU-resident frames when both ends agree on formats and modifiers. Keep a measured, bounded CPU copy path. Throttle preview independently.
- **Audio path.** Timestamp microphone and playback separately against a monotonic session clock, resample to 48 kHz, compensate for clock drift, and mix or retain tracks. Subtract paused intervals from every stream. Never block a capture callback on disk, the UI or an export.
- **Encoding.** Prototype FFmpeg libraries behind a Rust adapter for conversion, encoding, muxing and export. Use native VideoToolbox sessions where needed to verify hardware selection. Keep unsafe calls and buffer ownership local to adapters. Test packaged builds independently of the host's FFmpeg installation.

## Epics and stories

### E01 · Prove the capture path — M0

- [x] **E01.1** As a developer, I can build a minimal GPUI capture bar on Linux and Apple Silicon. A clean checkout builds independently and opens, hides and reopens without creating a second process.
- [x] **E01.2** As a developer, I can run a repeatable 60-second window capture on each machine. Save a playable clip and report negotiated pixel format, frame timestamps, copies, selected adapter, encoder and drops. Exercise the copy fallback explicitly.
- [x] **E01.3** As a tester, I can replay synthetic frames, a moving clock and synchronized audio clicks without desktop permissions. The same fixture tests frame order, pause gaps, drift and truncated output in CI.

### E02 · GPUI controls and appearance — M0–M1

- [x] **E02.1** As a user, I can switch capture mode, source and audio from the compact bar. Keyboard focus follows the visual order, Escape cancels selection and Enter confirms the displayed action.
- [x] **E02.2** As a user, I can change accent and tint separately and see all open windows update immediately. Persist choices across restarts, support reset, and compare each swatch and tint against the reference with automated RGB tests.
- [x] **E02.3** As a low-vision user, I can follow system appearance, choose light, dark or high contrast, enlarge controls and reduce motion. Test keyboard-only operation, accessible names and visible focus. Distinguish idle, recording, paused and error by icon and text even with a red accent.

### E03 · Tray, shortcuts and session control — M1

- [x] **E03.1** As a user, I can start a screenshot or recording directly from the tray, reuse the last valid source, open Recents or quit. Implement Linux StatusNotifierItem and a visible fallback when the desktop has no tray host. Offer opt-in launch at login.
- [x] **E03.2** As a frequent user, I can rebind screenshot, start/stop, pause/resume and mic mute. Detect conflicts and rejected [GlobalShortcuts portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.GlobalShortcuts.html) bindings. Keep controls reachable when global shortcuts are unavailable.
- [x] **E03.3** As a presenter, I can start immediately or after 3, 5 or 10 seconds, pause, resume and stop from any control. Repeated commands never start two writers. Quit during capture offers to finalize or keep recording. Hide controls from output where supported and offer an off-source placement otherwise.

### E04 · Linux capture and selection — M0–M1 and M3

- [x] **E04.1** As a Wayland user, I can authorize a display or window via the [ScreenCast portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.ScreenCast.html) and PipeWire. Use the [Screenshot portal](https://flatpak.github.io/xdg-desktop-portal/docs/doc-org.freedesktop.portal.Screenshot.html) or one approved stream frame for stills. Cancellation, revoked access and stale restore tokens return to a useful picker.
- [x] **E04.2** As a user, I can drag, resize, nudge and reuse a pixel-accurate region inside an approved source. Show dimensions and magnification. Test rotated displays, negative origins, fractional scaling and odd crop sizes. Pad encoder alignment without including an extra strip of desktop.
- [x] **E04.3** As a user, I can include or hide the cursor when supported. Handle embedded and metadata cursors without drawing twice. On source loss, stop and preserve the clip. Never substitute another display silently.
- [ ] **E04.4** As a Linux user, I can see which modes my desktop supports. Extend the Plasma tests to GNOME Wayland and an X11 session in M3. Add a native X11 fallback where portals cannot supply the required source. Explain unavailable modes in place.

The native X11 picker appeared when the ScreenCast portal had no source in a private Xvfb session. The GPUI app selected a generated window by keyboard and saved a 480 × 270 PNG that FFprobe decoded. The capture bar reports when the portal lacks a mode or cursor setting. Native fallback is restricted to X11 sessions and is selected before any portal permission request. The GNOME Wayland check still needs a GNOME session.

### E05 · Screenshots and clipboard — M1

- [x] **E05.1** As a user, I can copy, save or do both in a single capture. Default to lossless PNG, remember the destination and offer JPEG, WebP and AVIF. Validate dimensions, transparency where supported, clipboard paste and color using known fixtures.
- [x] **E05.2** As a user, I can take a delayed shot of an open menu without including the capture bar. Show a dismissible preview with Copy, Save As, Edit and Reveal. A clipboard-only capture leaves no permanent Snapctl history or thumbnail.
- [x] **E05.3** As a user, I can choose a folder and filename template. Two shots in the same second get distinct names. If a destination becomes unwritable, retain the image while I choose another folder.

### E06 · Hardware recording and quality — M1

- [x] **E06.1** As a user, I can choose Auto, a named GPU or Software and see the actual path before recording. On this workstation prefer the 9070 XT. Probe a short encode for each requested codec, profile, bit depth, size and frame rate. Invalidate cached results after driver, device or build changes.
- [x] **E06.2** As a user, I can choose source size, 1080p, 1440p or 4K, 24/30/60 fps, and quality or target bitrate. Offer Compatible, Balanced and Small file presets. Estimate file size and warn about unavailable combinations before starting.
- [x] **E06.3** As a user, I can record while the desktop is busy. Negotiate [PipeWire DMA-BUFs](https://docs.pipewire.org/devel/page_dma_buf.html) and VA-API import, test both GPUs as the display owner, and report any staging copies. Bound queues, drop late video before audio and surface sustained overload.
- [x] **E06.4** As a user, I can decide whether to allow software fallback. Show the revised CPU cost and format before starting. If the encoder fails mid-session, preserve completed segments and offer a new recording with compatible settings.

### E07 · Microphone and system sound — M1

- [x] **E07.1** As a narrator, I can choose Off, Follow default or a named input from a live device list. Display a test meter, gain, mute and clipping warning. Restore a named device by persistent identity and distinguish two identical model names.
- [x] **E07.2** As a user, I can record silence, mic only, system audio only or both. Select the playback source separately, preview levels and exclude app sounds where possible. Start with both sources off and show active audio sources throughout recording.
- [x] **E07.3** As an editor, I can save a mix or separate tracks in supported containers. Verify channel mapping, track labels and sync after repeated pauses. A disconnected pinned mic produces a warning and silence until I reconnect or choose another input.

### E08 · Reliable files and local history — M1 and M3

- [x] **E08.1** As a user, I can recover an interrupted recording. Write short keyframe-aligned Matroska segments and an atomic session manifest in a private directory. On normal stop, remux into the requested compatible container, verify playback and then retire the segments. On restart, verify playable segments and offer Recover or Discard. Kill the writer during a segment and recover through the previous completed segment.
- [x] **E08.2** As a user, I get a free-space estimate and a low-space warning. Reserve room to finalize, stop safely on disk pressure, and retain recoverable data after an unplugged drive, sleep or write error. Publish final files without overwriting existing ones.
- [x] **E08.3** As a user, I can browse, play, rename, reveal, re-export or trash recent captures. Handle externally moved files. Clearing history removes cached previews and entries without deleting originals. Offer a history-off mode.

### E09 · Apple Silicon and menu bar — M0 and M2

- [x] **E09.1** As a developer, I can build and test on the M1 over the local Wi-Fi using an authorized Git or SSH connection. Keep test recordings on the Mac, transfer only fixtures and diagnostic summaries by default, and run interactive tests in the logged-in desktop session. Disconnecting Wi-Fi must not interrupt capture.
- [ ] **E09.2** As a Mac user, I can start from an NSStatusItem, grant screen and microphone access independently, and capture via [ScreenCaptureKit](https://developer.apple.com/documentation/screencapturekit/capturing-screen-content-in-macos). Test a Retina display, an external monitor, Spaces, app exclusion, denied access and relaunch.
- [ ] **E09.3** As a Mac user, I can select a Core Audio input and independently include supported system audio. Feed compatible pixel buffers to VideoToolbox, verify [actual hardware use](https://developer.apple.com/documentation/videotoolbox/kvtcompressionpropertykey_usinghardwareacceleratedvideoencoder) for H.264 and HEVC, and offer offline software AV1 when hardware encoding is unavailable.

On the M1 Max, the AppKit menu action reopened the GPUI bar. The Retina clock fixture produced a 960 × 604 PNG and H.264 clip. Interactive recording removed a 1.5-second pause and finalized a playable clip. Cancelling the native picker left no screenshot. The picker uses both bundle and window exclusions, and Snapctl rejects its own window if the picker returns it. Picker visibility after the exclusion fix, external-display capture, Spaces, and the full permission-denial and relaunch sequence still need interactive confirmation.

On the M1 Max, the ScreenCaptureKit-to-VideoToolbox pipeline reported actual hardware H.264 and HEVC with NV12 input. FFprobe decoded 88–89 frames per 3-second 960 × 604 clip across two runs on the unlocked Mac. The direct runs reported zero dropped frames and zero explicit app copies. A forced-copy HEVC run reported 59 copies for 59 decoded frames. The HEVC system-audio fixture captured a generated 440 Hz tone as stereo AAC and exported as AV1 WebM with Opus. The AV1 export refused to replace an existing destination. The bundled helper removed a 1.5-second pause from both the video and system audio tracks. The settings panel lists Core Audio inputs and persists the chosen device. Live microphone input and simultaneous microphone and system tracks still need a consented capture.

### E10 · Modern codecs and animated exports — M3

- [x] **E10.1** As a user, I can choose a destination preset and see valid codec, container and audio combinations. Label each option Hardware, Software, Export only or Unavailable with a reason. Recheck the [FFmpeg encoder set](https://ffmpeg.org/ffmpeg-codecs.html), native APIs and packaged libraries at each release.
- [x] **E10.2** As a user, I can trim a recording, crop, resize, change frame rate, adjust quality and remove audio. Remux compatible streams without quality loss. Explain when accurate cuts or effects require re-encoding. Show progress, cancel and retry without altering the master.
- [x] **E10.3** As a user sharing a short demonstration, I can export a selected range as an animated GIF. Preview width, fps, loop count, estimated size and dithering. Generate a palette from the trimmed clip and verify timing with a decoder.
- [x] **E10.4** As a user, I can export the same range as an [animated AVIF sequence](https://github.com/AOMediaCodec/libavif/wiki/Sequences) with quality, speed, timing and loop controls. Distinguish still AVIF from animated AVIF in the picker. Preview actual decoded frames and flag viewers that may show only the first frame.
- [x] **E10.5** As a user, I can queue multiple exports while keeping the original. Pause or throttle jobs when recording starts. Cancel removes partial outputs only. A failed export can be retried after restart.

The Linux and Apple Silicon export matrix decoded all nine video presets from the same two-second fixture, each with 20 frames and two audio tracks. The 10-bit HEVC and AV1 outputs decoded as yuv420p10le. FFV1 preserved the fixture’s decoded pixel format. Unsupported muxers, encoders, and pixel formats show a reason in the preset list.

The export edit test trimmed a generated clip to one second, cropped and resized it to 160 × 96, set 5 fps, and removed both audio tracks. Remuxing preserved all five encoded video packets. The cancelled run left the destination unpublished, and the master stayed byte-identical.

Decoder checks for GIF found 20 distinct frames at 320 × 180 over two seconds. The fixture used Bayer dithering and metadata for two repeats after the first play.

Animated AVIF decoded with 20 frames at 320 × 180 and 100 ms per frame. Libavif confirmed the two extra plays. The preview decoded eight frames from an encoded sample using the selected settings.

The export queue persists job recipes and destinations across restart. An interrupted job remains eligible for retry. The process test confirmed progress stopped during capture, resumed, and then cancelled. Queue and destination tests preserve source bytes and existing files.

| Use | Planned formats | Acceptance rule |
|---|---|---|
| Compatible video | MP4 with H.264 + AAC | First default. Verify seeking, duration and playback in native players. |
| Efficient video | HEVC in MP4/MOV with AAC, AV1 in WebM/MKV with Opus or MP4 with AAC | Test 8-bit and supported 10-bit paths independently. Offer live encoding only after a successful probe. |
| Open web video | VP9 or AV1 + Opus in WebM | Provide software export when real-time encoding cannot keep pace. |
| Editing and archives | ProRes + PCM in MOV, FFV1 + FLAC in MKV | Offline presets. Warn about file size. Verify multiple tracks when offered. |
| Screenshots | PNG, JPEG, WebP, AVIF, optional JPEG XL | Verify pixel dimensions, color tags, alpha and lossless round trips where applicable. |
| Short loops | GIF and animated AVIF, optional animated WebP | Explicitly omit audio. Decode the two-second 10 fps fixture into 20 distinct moving frames at 320×180 and check duration and repeat metadata. |

Maintain an extensible format registry. Evaluate emerging codecs such as VVC/H.266 as optional offline exports when a distributable encoder, muxer and independent decoder pass the suite. Track encoding and decoding separately. Treat 10-bit and HDR as separate capabilities. Default to tagged SDR. Test HDR-to-SDR tone mapping independently. Enable HDR export only after verifying source metadata, transfer function, gamut and 10-bit output end to end.

### E11 · Markup and privacy — M3

- [x] **E11.1** As a support engineer, I can crop, draw arrows, add text, highlight, number steps and undo edits before copying or saving a screenshot. Keep the original unchanged unless I explicitly replace it.
- [x] **E11.2** As a user sharing sensitive material, I can apply opaque redactions and export a flattened copy with no underlying pixels, edit layers, embedded original or original thumbnail. Warn when an unredacted master is still present.
- [ ] **E11.3** As a presenter, I can preview fixed privacy masks that apply before recording or replay buffering. Test with a moving secret behind the mask. Pause if a source resize invalidates mask placement. Keep recordings local and omit window titles, paths and captured content from diagnostics by default.

The editor opened a generated screenshot and rendered a crop, arrow, highlight, text label and numbered step to a separate PNG. The tests checked output dimensions and changed pixels while preserving the input image.

The redaction test covered translucent source pixels and overlapping markup. Every redacted output pixel decoded as opaque black, and the exported PNG contained only image data chunks and no embedded original.

Linux recording settings offer an opt-in mask selected on a frame from the approved source. The mask replaces pixels before cropping, scaling or encoding. The GStreamer test sent moving content and then changed frame width. Every delivered frame covered the masked area, and the resized frames were blocked. A separate end-to-end X11 run decoded 22 H.264 frames with opaque black pixels inside the selected mask and image content outside it. macOS recording masks still need implementation.

### E12 · Performance, packaging and release — M3

- [ ] **E12.1** As a developer, I can run the benchmark suite below from a clean build. Save per-platform results and compare them with the previous release. Investigate regressions before advertising a preset.
- [ ] **E12.2** As a user, I can install a Linux package and a signed, notarized arm64 macOS app without a development toolchain. Verify install, upgrade, uninstall, permissions and codec availability on clean machines. Evaluate Flatpak separately for portal and GPU access.
- [x] **E12.3** As a maintainer, I can reproduce the shipped dependency set. Record Rust, GPUI, media build flags and licenses, review [FFmpeg redistribution requirements](https://ffmpeg.org/legal.html) and codec distribution terms, and include notices. Choose an executable name that avoids colliding with [Canonical's snapctl](https://snapcraft.io/docs/how-to-guides/snap-development/use-snapctl/).
- [x] **E12.4** As a user, I can copy a sanitized diagnostics report showing OS, graphics adapter, encoder, negotiated formats, drops and error reasons. Preview the report before sharing. No automatic uploads.

The release benchmark recorded the 1920 × 1080, 60 fps generated window on Linux for five seconds. FFprobe decoded 301 frames with both VA-API H.264 and x264. Both runs reported zero recorder drops, and the hardware run reported 301 staged frames and zero explicit app copies. In the 30-second rerun, the RX 9070 XT decoded all 1,801 frames with zero recorder drops. x264 decoded 1,761 frames and reported 590 recorder drops and 552 duplicated frames. The Mac was locked during this benchmark pass. The full sustained, idle and sync exit tests remain open.

The release inventory records the locked Rust graph, GPUI version, media build flags, and upstream notices. The Arch package installs `snapctl-recorder`. FFmpeg remains a separately installed dependency, and the distribution review still needs a project license decision.

The Arch package and local arm64 macOS app built and passed the window lifecycle smoke tests. The M1 has no Developer ID Application identity, so notarization and clean-machine install, upgrade and permission tests remain open.

The diagnostics preview uses typed recording data and excludes raw errors, paths, window names, and frames. Linux and macOS tests verified that path-like and multiline labels are omitted before the user can copy the report.

### E13 · Windows support — M4

- [ ] **E13.1** As a Windows user, I can capture a window or display through [Windows.Graphics.Capture](https://learn.microsoft.com/en-us/windows/apps/develop/media-authoring-processing/screen-capture), crop a region and operate from the notification area or registered hotkeys. Verify mixed DPI, display changes and source closure.
- [ ] **E13.2** As a user, I can select WASAPI microphone and loopback devices. Evaluate D3D11 surfaces with Media Foundation and available AMF, NVENC or Quick Sync encoders. Run the same selection, fallback, pause and drift tests.
- [ ] **E13.3** As a user, I can install a signed Windows build and use the same presets, themes, recovery workflow and exports. Publish the tested GPU and codec matrix with the release.

### E14 · Additional recorder features — later

- [ ] **E14.1 · Instant replay.** As a user, I can opt into a bounded 15/30/60-second replay buffer, see when it is active and save the last interval with synchronized audio. Stopping clears unsaved buffers.
- [ ] **E14.2 · Webcam.** As a presenter, I can select a camera, preview a movable picture-in-picture overlay and toggle it while recording. Camera denial or disconnect leaves screen recording operational.
- [ ] **E14.3 · Tutorial aids.** As a trainer, I can enable cursor emphasis, click rings and temporary drawing. Offer shortcut hints only where supported, with ordinary typed text excluded.
- [ ] **E14.4 · Timed capture.** As a user, I can stop after a duration or file-size limit and save reusable profiles for tutorials, meetings and bug reports. Show the active limit and warn before stopping.
- [ ] **E14.5 · Audio cleanup.** As a narrator, I can preview noise suppression, a limiter and automatic playback ducking. Bypass effects per source and measure their added latency.

## Proposed release tests

These targets are planning assumptions. Establish baselines in M0, publish measured results per machine and revise any unrealistic target explicitly.

| Test | Method | Initial pass criterion |
|---|---|---|
| Responsiveness | 30 warm activations with permissions granted, excluding time in the OS picker | p95 under 150 ms to show controls and under 500 ms from confirmation to first captured frame, excluding countdown |
| Idle tray | Five minutes with all windows hidden and no replay | Under 1% of one CPU core on average, no active capture streams or periodic preview rendering |
| Sustained recording | 30 minutes of continuous motion, scrolling text and audio, at 1080p60 on both machines and 4K60 on the 9070 XT | Under 0.1% recorder-induced frame loss, no audio gaps, p95 control response under 100 ms. Qualify 4K on the Mac separately. |
| Sync and memory | One-hour run with timed flashes and clicks, ten pauses, a device change and an export queued | Absolute A/V offset at most 50 ms at start and end. Bounded queues, no steady memory growth after warm-up. |
| Recovery | Terminate the writer, simulate full storage and unplug a destination during separate tests | No overwritten files. Recover through the last complete segment with a target of at most five seconds lost on process termination. |
| Fidelity | Compare a text grid, color bars and cursor positions at fractional scale and Retina resolution | Pixel-exact lossless crops in the same color space, legible text, correct range tags, no leaked outside pixels or unrequested controls |

Record CPU load, resident memory, GPU video-engine usage where available, frame latency, encoder queue depth, transfer counts, bitrate and output size alongside every run. Distinguish unchanged source frames from frames the recorder dropped. Compare a hardware run with a software run on the same fixture.

**Definition of done.** Run formatting, Clippy and workspace tests in CI. Exercise real permission prompts, tray behavior and hardware encoding on each target desktop. Decode representative outputs with a second implementation or native player, attach the benchmark summary and document any capability that remains unavailable.
