# Snapctl

A screenshot and screen recording app for Linux and Apple Silicon, built with Rust and GPUI. Windows is planned. [Milestones and acceptance tests](plan.md)

## Development

Use current stable Rust with the native build tools for your OS. Linux needs a working Wayland or X11 session, Vulkan, pkg-config, a C/C++ toolchain, fontconfig, libxkbcommon and the Wayland and X11 development libraries. Install the [capture dependencies](#hardware-window-probe) before building. On macOS install Xcode and select it with xcode-select.

```sh
cargo run --locked -p snapctl-desktop
```

Choose Screenshot for a lossless PNG or Record for a fixed 60-second H.264 clip. Window and Display use your system picker. Region currently crops the middle half of the chosen display in each dimension. Record offers Off, the default microphone or system playback. Linux audio uses PulseAudio or PipeWire’s PulseAudio service and `pactl` for the playback monitor.

Files go to `./captures/` unless you set `SNAPCTL_OUTPUT`. Tab and Shift-Tab move between visible controls. Enter or Space activates the focused control. With focus on the bar itself, Enter starts the current action. Escape restores the last submitted choices. Once the system picker opens, cancel selection there. This prototype has no early stop or pause control yet.

Hide minimizes the bar. Restore it from the taskbar or Dock. Closing the last window quits the development build. To exercise the window lifecycle in a graphical session, run the following command. It opens a bar, removes it, opens it again, checks that repeated requests leave one window, navigates mode and audio controls with the keyboard, cancels and exits.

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

**Apple Silicon.** Use macOS 15+ with Xcode. Cargo compiles a small Swift helper into the build directory for ScreenCaptureKit and AVFoundation. Keep that directory intact when running the development binary. The interactive path presents the system picker. The fixture captures only the helper's own clock window.

```sh
cargo run --locked -p snapctl-capture --example probe -- window.mov
cargo run --locked -p snapctl-capture --example probe -- test.mov --fixture
cargo run --locked -p snapctl-capture --example probe -- copied.mov --fixture --copy --seconds 4
ffprobe -v error -count_frames -show_entries stream=codec_name,duration,nb_read_frames test.mov
```

The Linux probe prefers the RX 9070 XT among VA H.264 factories. On macOS the writer requires a hardware VideoToolbox encoder. A missing hardware path is an error. The direct path counts explicit application copies only. It cannot measure transfers inside the driver or compositor. The copy test forces a deep copy before encoding. Drops count frames lost within the recorder after the source delivers them. Static desktop content may have very few source frames.
