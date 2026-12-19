# Snapctl

A screenshot and screen recording app for Linux and Apple Silicon, built with Rust and GPUI. Windows is planned. [Milestones and acceptance tests](plan.md)

## Development

Use current stable Rust with the native build tools for your OS. Linux needs a working Wayland or X11 session, Vulkan, pkg-config, a C/C++ toolchain, fontconfig, libxkbcommon and the Wayland and X11 development libraries. On macOS install Xcode and select it with xcode-select.

```sh
cargo run --locked -p snapctl-desktop
```

Hide minimizes the bar. Restore it from the taskbar or Dock. Closing the last window quits the development build. To exercise the window lifecycle in a graphical session, run the following command. It opens a bar, removes it, opens it again, checks that repeated requests leave one window and exits.

```sh
cargo run --locked -p snapctl-desktop -- --smoke-test
```

Run `cargo fmt --check`, `cargo clippy --workspace --all-targets --locked -- -D warnings` and `cargo test --workspace --locked` before publishing changes.
