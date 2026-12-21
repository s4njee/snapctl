# Snapctl

A screenshot and screen recording app for Linux and Apple Silicon, built with Rust and GPUI. Windows is planned. [Milestones and acceptance tests](plan.md)

## Development

Use current stable Rust with the native build tools for your OS. Linux needs a working Wayland or X11 session, Vulkan, pkg-config, a C/C++ toolchain, fontconfig, libxkbcommon and the Wayland and X11 development libraries. Install the [capture dependencies](#hardware-window-probe) before building. On macOS install Xcode and select it with xcode-select.

```sh
cargo run --locked -p snapctl-desktop
```

Choose Screenshot for a still image or Record for a video clip. Use the capture bar, Linux tray or macOS menu bar to pause, resume and stop. On macOS, the menu bar can reopen the capture bar and request microphone access separately from screen sharing. Window and Display use your system picker. An X11 session can use Snapctl’s source picker when its portal lacks the requested mode. The macOS Region mode crops the middle half of the chosen display in each dimension. On Linux, Record offers Off, Mic, System or Both. Open Devices to choose a microphone and playback output independently. Test input measures the selected device, and the Microphone tab also offers gain and mute. For Both, Audio Devices lets you choose one mixed Opus track or separate Microphone and Playback tracks. If the microphone disconnects, its input records silence until it reconnects or you select a new device. The recorder uses PulseAudio or PipeWire’s PulseAudio service and `pactl` to list devices.

On Linux, open Recording settings in Record mode to choose Auto, a named VA-API GPU or Software. Auto tries the Radeon RX 9070 XT first when installed. Choose H.264 High, HEVC Main or Main 10, or AV1 Main in 8- or 10-bit. Choose Source, 1080p, 1440p or 4K at 24, 30 or 60 fps. Fixed sizes preserve the source aspect ratio with black borders. Use a quality level or a target bitrate. The panel estimates disk use per minute and checks the selected settings. Under Source, the panel previews at 1920×1080 and Snapctl verifies the real size after approval. The countdown shows the actual encoder. Compatible selects H.264, Balanced selects HEVC, and Small file selects AV1. Recording offers Matroska for all recording codecs and WebM for AV1. Install FFmpeg for recording verification and recovery. Software modes need the corresponding GStreamer x264, x265, AOM AV1 or SVT-AV1 plugin.

On Linux, enable **Privacy mask** in Recording Settings to cover an area before encoding. Snapctl previews the mask and blocks incoming frames if the source size changes. Software fallback starts off. Set it to Ask first in Recording settings if you want the option to record with a compatible software encoder when the selected hardware path is unavailable. The capture bar shows the higher CPU cost and the revised format before you choose Use Software or Cancel. Snapctl journals completed Matroska segments in a private local state folder. Open Recover Recordings from the Linux tray after an interruption, or use the recovery window that appears on restart. An encoder failure offers a new recording with Compatible settings.

Recording settings shows free space for the destination and the local recovery folder. Snapctl reserves room for finalization and stops safely if space runs low, the destination disappears, or the workstation resumes from sleep. Completed segments stay in local recovery storage if publication fails.

On Linux, Screenshot offers Copy, Save and Both. Copy puts a PNG on the system clipboard. Save defaults to lossless PNG. Click the format button to cycle through PNG, JPEG, WebP and AVIF. JPEG composites transparent pixels onto white. In Options, choose a folder and a filename template based on a Unix timestamp, UTC date and time, or a sequence number. Snapctl remembers those choices for future screenshots, including those started from the tray. If a save fails, use Choose folder in the preview to save the same image elsewhere.

After a screenshot, the preview offers Copy, Save As, Edit and Reveal. Edit opens a temporary working copy in an application you choose. Reveal opens the saved file’s location. Escape closes the preview. Copy-only screenshots leave no permanent Snapctl file or thumbnail. To capture an open menu, set a delay, approve the source and open the menu during the countdown.

On Linux, Region opens a preview after you approve a window or display. Drag to select and drag a corner to resize. Arrow keys nudge the selection by one source pixel. Hold Shift to resize or Alt to step by ten pixels. Zoom ×2 magnifies the selection. Last region recalls the previous rectangle when the approved source has the same pixel dimensions. Enter confirms and Escape cancels.

The default output folder is `./captures/` on Linux and `~/Movies/Snapctl` on macOS. Set `SNAPCTL_OUTPUT` to change that default. Tab and Shift-Tab move between visible controls. Enter or Space activates the focused control. With focus on the bar itself, Enter starts the current action. Escape restores the last submitted choices. Once the system picker opens, cancel selection there. On Linux, use Cursor to include the pointer when the desktop can embed it. If a recorded source closes, Snapctl saves the clip so far. Set a 3-, 5- or 10-second delay, or choose No delay. With No delay, Linux recordings briefly show the encoder before starting. The countdown runs after you approve the source and confirm any crop. Display and region screenshots minimize the bar. For a display recording without a tray host, use Hide or move the bar away from the captured area.

On Linux, the tray starts screenshots and recordings, opens Recent Captures, and offers an opt-in Launch at Login toggle. Normal capture-bar requests open the picker. Tray requests can reuse the last matching source if the portal still permits it. Hide minimizes the bar, which can be restored from the taskbar or Dock. Closing the bar minimizes it when the Linux tray is available. To exercise the window lifecycle in a graphical session, run the following command. It opens a bar, removes it, opens it again, checks that repeated requests leave one window, navigates mode and audio controls with the keyboard, cancels and exits.

Open Recents from the capture bar or the Linux tray. Select a capture to preview, play or open, rename, reveal, export video using a destination preset or images as PNG, or move it to the desktop Trash. Refresh follows moves within known capture folders. Use Locate for a file moved elsewhere. Turn history off to stop adding captures, or clear the history to remove its entries and previews. Snapctl keeps the original capture files.

Choose **Edit** from the Linux screenshot preview or **Edit Screenshot** from the tray or macOS menu. Crop, draw an arrow, highlight, place text or number steps, then copy a PNG or save a separate edited file. Undo removes the last edit. **Redact** covers selected pixels with opaque black. The editor warns when an unredacted original exists, and the copied or saved PNG contains only flattened pixels.

Open Appearance from the Linux tray or capture bar to set the accent and background tint independently. Choose an xxplorer swatch, enter a custom hex color, or use the theme or desktop accent. Choose Blackbird, Light, Dark, High Contrast, or Follow System. Set the interface size to 100%, 125%, or 150% and enable Reduce motion for a steady recording indicator. Snapctl also follows the desktop’s reduced-motion preference. Changes apply to open windows and persist across restarts. Reset appearance restores the default red accent and Blackbird background.

Open **Diagnostics** from the tray or menu bar to preview and copy the last recording’s platform, encoder, frame transport, drop counts, and result. The report excludes capture contents, paths, and raw errors.

Open Keyboard Shortcuts from the Linux tray or Appearance and select Enable shortcuts. The suggested Ctrl+Shift combinations are F8 for screenshots, F9 for start or stop, F10 for pause or resume, and F11 for microphone mute. The panel shows the bindings assigned by the desktop and flags conflicts and unassigned actions. Use Configure shortcuts to rebind them and the capture bar or tray when shortcuts are unavailable. A development build creates a hidden desktop entry on first enable when it needs an application ID for the portal.

```sh
cargo run --locked -p snapctl-desktop -- --smoke-test
```

Run `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` before publishing changes.

## Headless replay

Install FFmpeg and FFprobe (5.1 or newer) on PATH. No GPU, desktop or audio devices are used by this test.

```sh
cargo test --locked -p snapctl-core
cargo run --locked -p snapctl-core --example fixture -- /tmp/snapctl-clock.mkv
```

The example writes a new lossless three-second clip. A clock hand turns once per second and a short click coincides with each flash. The verifier decodes both streams and checks all frames, samples and timestamps. The integration test also truncates a temporary copy and expects verification to fail.

## Hardware window probe

Run in a logged-in graphical session. The probe records one window without audio for 60 seconds by default. Use a new filename each time. Files stay on the host where the command runs.

**Linux.** Install GStreamer development files, base/good/bad plugins (including the `va` plugin), gst-plugin-pipewire, Mesa VA-API, PipeWire and your desktop's ScreenCast portal. Check `gst-inspect-1.0 vah264enc`. The interactive path asks the portal for a single window. The automated XWayland test needs FFplay and xdotool. It checks the window PID before recording.

```sh
cargo run --locked -p snapctl-capture --example probe -- window.mkv
scripts/linux-window-probe.sh test.mkv
scripts/linux-window-probe.sh copied.mkv --copy --seconds 4
```

**Apple Silicon.** Use macOS 15+ with Xcode. Cargo compiles a small Swift helper into the build directory for ScreenCaptureKit and AVFoundation. Keep that directory intact when running the development binary. The interactive path presents the macOS picker for every capture and excludes Snapctl from its window choices. Snapctl minimizes the capture bar while a selection or capture is in progress. Microphone permission can be granted separately in the menu bar, and is requested before starting a recording that uses the microphone. For a local app bundle with a stable identifier, run `scripts/macos-dev-app.sh` and then `open target/debug/Snapctl.app`. The fixture captures the helper's own clock window. It plays a generated tone when testing system audio.

Open **Recording Settings** from the bar or the macOS menu to select a Core Audio microphone and choose hardware H.264 or HEVC. Choose Off, Mic, System or Both on the bar. Both saves microphone and system sound as separate AAC tracks. Use **Export Recording** from the menu bar or Linux tray. The presets show the codec, audio format, and container, and explain missing FFmpeg capabilities. The default is H.264 and AAC in MP4. Other presets include HEVC, VP9, AV1, ProRes, and FFV1. Install FFmpeg and FFprobe for offline export.

The export window can trim in seconds, crop in source pixels, resize to a proportional width, set frame rate and quality, or omit audio. **Copy streams** remuxes matching codecs without re-encoding when there are no cuts or video effects. Use **Queue Export** and open **Export Queue** for progress, cancellation, or retry. Jobs run one at a time and pause during video capture. The queue keeps retry information across restarts. Choose **Animated GIF** for a silent loop. The window previews dimensions, frame rate, play count, approximate size, and dithering. **Animated AVIF** adds quality and speed controls and lets you step through decoded preview frames. Some AVIF viewers only display the first frame.

```sh
cargo run --locked -p snapctl-capture --example probe -- window.mov
scripts/macos-window-probe.sh test.mov
scripts/macos-window-probe.sh copied.mov --copy --seconds 4
```

To test over SSH, use a checkout on the Mac and connect as the user logged into its desktop. From that checkout, start the fixture with the command below. It keeps the Mac awake for the recording, writes to a private local directory, and continues after SSH closes.

```sh
probe_dir=$(mktemp -d "$PWD/captures-m0.XXXXXX")
nohup scripts/macos-window-probe.sh "$probe_dir/test.mov" \
  </dev/null >"$probe_dir/probe.log" 2>&1 &
printf '%s\n' "$probe_dir"
```

On reconnect, read `probe.log` in the printed directory for encoder and decoded-frame diagnostics. The clip stays on the Mac.

The Linux probe prefers the RX 9070 XT. Use `--encoder software` or pass a render device’s `/dev/dri/by-path/*-render` path to choose a named GPU. Choose a profile with `--codec h264`, `hevc`, `hevc10`, `av1` or `av110`. On macOS the writer passes NV12 surfaces to VideoToolbox and checks the active session's hardware property. A missing hardware path is an error. The Mac probe accepts `--codec h264` or `--codec hevc`, `--playback` for the generated tone, and `--copy` to exercise a diagnostic frame copy. The Linux probe reports the negotiated DMA-BUF or system-memory path, staged frames and explicit application copies. It reports queue overflow and late video frames separately from frame-rate conversion. Driver and compositor transfers remain outside these counters. The copy test forces a deep copy before encoding. The capture bar warns if video output stays behind the selected frame rate or video keeps dropping.


## Release builds

Run `scripts/benchmark.py target/dist/recording-baseline.json` from a graphical session to measure the generated-window recording path. Linux runs the hardware and software encoders on the same fixture. macOS runs hardware H.264 and HEVC. Pass `--previous` with a comparable report to display resource deltas. The benchmark independently decodes each clip and records CPU time, peak memory, frame counts, drops, and transfer counts.

Run `scripts/package-linux.sh` on x86_64 Arch Linux or CachyOS to create a package under `target/dist`. The package installs `snapctl-recorder` to avoid the `snapctl` command supplied by snapd. [Snap documentation](https://snapcraft.io/docs/how-to-guides/snap-development/use-snapctl/)

On Apple Silicon, run `scripts/package-macos.sh --local` for a test bundle. The `release` mode uses the Developer ID Application identity named by `SNAPCTL_SIGN_IDENTITY` and the `notarytool` Keychain profile named by `SNAPCTL_NOTARY_PROFILE`. It submits, staples, and verifies the bundle before creating the distribution archive. [Apple notarization documentation](https://developer.apple.com/documentation/security/notarizing-macos-software-before-distribution)

The packages contain the locked Rust dependency inventory, available upstream license texts, and the IBM Plex notices. FFmpeg and FFprobe run as separately installed tools. The inventory records the detected FFmpeg build flags for codec qualification. Redistribution terms vary with the FFmpeg configuration and enabled codecs. The project license and distribution terms still need release review. [FFmpeg licensing information](https://ffmpeg.org/legal.html)

Flatpak qualification requires a separate runtime with export tools available in the sandbox, portal-based capture, and verification of GPU render-device access, audio, and tray integration. [Flatpak sandbox permissions](https://docs.flatpak.org/en/latest/sandbox-permissions.html)
