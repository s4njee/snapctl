use anyhow::{Context, Result, bail, ensure};
use snapctl_capture::{Audio, Request, Source};

fn main() -> Result<()> {
    let mut args = std::env::args_os().skip(1);
    let path = args.next().context(
        "usage: probe OUTPUT [--seconds N | --still] [--copy] [--display | --fixture | --xid XID]",
    )?;
    let mut req = Request {
        source: Source::Window,
        seconds: Some(60),
        audio: Audio::Off,
        force_copy: false,
    };
    #[cfg(target_os = "linux")]
    let mut devices = snapctl_capture::audio::AudioDevices::default();
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--copy") => req.force_copy = true,
            Some("--still") => req.seconds = None,
            Some("--display") => req.source = Source::Display,
            Some("--mic") => req.audio = Audio::Microphone,
            Some("--playback") => req.audio = Audio::System,
            #[cfg(target_os = "linux")]
            Some("--both") => req.audio = Audio::Both,
            #[cfg(target_os = "linux")]
            Some("--mic-device") => {
                devices.microphone = Some(
                    args.next()
                        .context("microphone device name")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Microphone names must be UTF-8"))?,
                );
                req.audio = if devices.playback.is_some() {
                    Audio::Both
                } else {
                    Audio::Microphone
                };
            }
            #[cfg(target_os = "linux")]
            Some("--playback-device") => {
                devices.playback = Some(
                    args.next()
                        .context("playback device name")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Playback names must be UTF-8"))?,
                );
                req.audio = if devices.microphone.is_some() {
                    Audio::Both
                } else {
                    Audio::System
                };
            }
            Some("--seconds") => {
                req.seconds = Some(args.next().context("duration")?.to_string_lossy().parse()?)
            }
            #[cfg(target_os = "macos")]
            Some("--fixture") => req.source = Source::Fixture,
            #[cfg(target_os = "linux")]
            Some("--xid") => {
                req.source = Source::XWindow(
                    args.next()
                        .context("window ID")?
                        .to_string_lossy()
                        .parse()?,
                )
            }
            _ => bail!("unknown option {flag:?}"),
        }
    }
    let output = std::path::Path::new(&path);
    ensure!(
        output.extension().is_some_and(|ext| ext == req.extension()),
        "expected .{} output",
        req.extension()
    );
    #[cfg(target_os = "linux")]
    {
        req.capture_linux(output, None, devices, None)
    }
    #[cfg(not(target_os = "linux"))]
    {
        req.capture(output)
    }
}
