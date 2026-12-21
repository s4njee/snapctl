use anyhow::{Context, Result, bail, ensure};
use snapctl_capture::{Audio, Request, Source};

fn main() -> Result<()> {
    #[cfg(target_os = "linux")]
    snapctl_capture::x11::initialize();
    let mut args = std::env::args_os().skip(1).peekable();
    #[cfg(target_os = "macos")]
    if args.peek().is_some_and(|arg| arg == "--microphones") {
        for device in snapctl_capture::macos::microphones()? {
            println!("{}\t{}", device.id, device.name);
        }
        return Ok(());
    }
    #[cfg(target_os = "macos")]
    if args.peek().is_some_and(|arg| arg == "--export-av1") {
        args.next();
        let source = args.next().context("AV1 export source")?;
        let output = args.next().context("AV1 export destination")?;
        ensure!(args.next().is_none(), "Pass one source and one destination");
        return snapctl_capture::macos::export_av1(source.as_ref(), output.as_ref());
    }
    let path = args.next().context(
        "usage: probe OUTPUT [--seconds N | --still] [--copy] [--encoder auto|software|GPU] [--codec h264|hevc|hevc10|av1|av110] [--cursor] [--display | --region X,Y,W,H | --fixture | --xid XID] [--size source|1080p|1440p|4k] [--fps 24|30|60] [--bitrate KBPS | --quality compact|standard|high]",
    )?;
    let mut req = Request {
        source: Source::Window,
        seconds: Some(60),
        audio: Audio::Off,
        force_copy: false,
    };
    #[cfg(target_os = "linux")]
    let mut options = snapctl_capture::LinuxOptions::default();
    #[cfg(target_os = "linux")]
    use snapctl_capture::recording::{
        Codec, EncoderChoice, FrameRate, Quality, RateControl, Resolution,
    };
    #[cfg(target_os = "macos")]
    let mut options = snapctl_capture::macos::Options::default();
    #[cfg(target_os = "macos")]
    let mut microphone = None;
    while let Some(flag) = args.next() {
        match flag.to_str() {
            Some("--copy") => req.force_copy = true,
            #[cfg(target_os = "linux")]
            Some("--encoder") => {
                options.recording.encoder = match args
                    .next()
                    .context("encoder choice")?
                    .to_string_lossy()
                    .as_ref()
                {
                    "auto" => EncoderChoice::Auto,
                    "software" => EncoderChoice::Software,
                    id => EncoderChoice::Gpu(id.to_owned()),
                };
            }
            #[cfg(target_os = "macos")]
            Some("--codec") => {
                options.codec = match args.next().context("codec")?.to_str() {
                    Some("h264") => snapctl_capture::macos::Codec::H264,
                    Some("hevc") => snapctl_capture::macos::Codec::Hevc,
                    _ => bail!(
                        "Choose h264 or hevc for recording. Use --export-av1 for offline AV1."
                    ),
                };
            }
            #[cfg(target_os = "linux")]
            Some("--codec") => {
                options.recording.codec = match args.next().context("codec")?.to_str() {
                    Some("h264") => Codec::H264,
                    Some("hevc") => Codec::Hevc,
                    Some("hevc10") => Codec::Hevc10,
                    Some("av1") => Codec::Av1,
                    Some("av110") => Codec::Av110,
                    _ => bail!("Choose h264, hevc, hevc10, av1 or av110"),
                };
            }
            #[cfg(target_os = "linux")]
            Some("--size") => {
                options.recording.resolution = match args.next().context("resolution")?.to_str() {
                    Some("source") => Resolution::Source,
                    Some("1080p") => Resolution::P1080,
                    Some("1440p") => Resolution::P1440,
                    Some("4k") => Resolution::P4k,
                    _ => bail!("Choose source, 1080p, 1440p or 4k"),
                };
            }
            #[cfg(target_os = "linux")]
            Some("--fps") => {
                options.recording.frame_rate = match args.next().context("frame rate")?.to_str() {
                    Some("24") => FrameRate::F24,
                    Some("30") => FrameRate::F30,
                    Some("60") => FrameRate::F60,
                    _ => bail!("Choose 24, 30 or 60 fps"),
                };
            }
            #[cfg(target_os = "linux")]
            Some("--bitrate") => {
                options.recording.rate_control = RateControl::Bitrate(
                    args.next()
                        .context("target kbps")?
                        .to_string_lossy()
                        .parse()?,
                );
            }
            #[cfg(target_os = "linux")]
            Some("--quality") => {
                options.recording.rate_control =
                    RateControl::Quality(match args.next().context("quality")?.to_str() {
                        Some("compact") => Quality::Compact,
                        Some("standard") => Quality::Standard,
                        Some("high") => Quality::High,
                        _ => bail!("Choose compact, standard or high"),
                    });
            }
            #[cfg(target_os = "linux")]
            Some("--cursor") => options.include_cursor = true,
            #[cfg(target_os = "linux")]
            Some("--region") => {
                use snapctl_core::region::Region;
                let coords = args.next().context("region coordinates")?;
                let values: Vec<u32> = coords
                    .to_string_lossy()
                    .split(',')
                    .map(str::parse)
                    .collect::<Result<_, _>>()?;
                let &[left, top, width, height] = values.as_slice() else {
                    bail!("Pass --region as X,Y,W,H");
                };
                let rect = Region {
                    left,
                    top,
                    right: left.checked_add(width).context("region width overflow")?,
                    bottom: top.checked_add(height).context("region height overflow")?,
                };
                let (sender, receiver) = async_channel::bounded::<snapctl_capture::RegionPrompt>(1);
                std::thread::spawn(move || {
                    if let Ok(prompt) = receiver.recv_blocking() {
                        let _ = prompt.reply.send(rect);
                    }
                });
                options.region_selector = Some(sender);
                req.source = Source::Region;
            }
            Some("--still") => req.seconds = None,
            Some("--display") => req.source = Source::Display,
            Some("--mic") => req.audio = Audio::Microphone,
            Some("--playback") => req.audio = Audio::System,
            #[cfg(target_os = "linux")]
            Some("--separate-audio") => {
                options.devices.tracks = snapctl_capture::audio::TrackLayout::Separate
            }
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Some("--both") => req.audio = Audio::Both,
            #[cfg(target_os = "macos")]
            Some("--mic-device") => {
                microphone = Some(
                    args.next()
                        .context("Microphone device identifier")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Microphone IDs must be UTF-8"))?,
                );
                req.audio = if matches!(req.audio, Audio::System | Audio::Both) {
                    Audio::Both
                } else {
                    Audio::Microphone
                };
            }
            #[cfg(target_os = "linux")]
            Some("--mic-device") => {
                options.devices.microphone = Some(
                    args.next()
                        .context("microphone device name")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Microphone names must be UTF-8"))?,
                );
                req.audio = if options.devices.playback.is_some() {
                    Audio::Both
                } else {
                    Audio::Microphone
                };
            }
            #[cfg(target_os = "linux")]
            Some("--playback-device") => {
                options.devices.playback = Some(
                    args.next()
                        .context("playback device name")?
                        .into_string()
                        .map_err(|_| anyhow::anyhow!("Playback names must be UTF-8"))?,
                );
                req.audio = if options.devices.microphone.is_some() {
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
    #[cfg(target_os = "linux")]
    let extension = if req.seconds.is_some() {
        options.recording.container = snapctl_capture::recording::Container::from_path(output)
            .context("Choose .mkv or .webm output")?;
        options.recording.container.extension()
    } else {
        req.extension()
    };
    #[cfg(not(target_os = "linux"))]
    let extension = req.extension();
    ensure!(
        output.extension().is_some_and(|ext| ext == extension),
        "expected .{extension} output"
    );
    #[cfg(target_os = "linux")]
    {
        match req.capture_linux(output, options)? {
            snapctl_capture::CaptureOutcome::SourceEnded => {
                eprintln!("Source closed. Saved the recording so far.")
            }
            snapctl_capture::CaptureOutcome::SafelyStopped(reason) => {
                eprintln!("{reason} Saved the recording so far.")
            }
            snapctl_capture::CaptureOutcome::Complete => {}
        }
        Ok(())
    }
    #[cfg(target_os = "macos")]
    {
        options.microphone = microphone.as_deref();
        req.capture_macos(output, options)
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    req.capture(output)
}
