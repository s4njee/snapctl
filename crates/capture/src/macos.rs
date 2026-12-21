//! Rust control and publication around the native ScreenCaptureKit bridge.
use crate::{Audio, Request, Source};
use anyhow::{Context, Result, ensure};
use std::{
    io::{BufRead, BufReader, Read, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicU8, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Phase {
    Selecting,
    Recording,
    Paused,
    Finalizing,
}

#[derive(Default)]
struct State {
    phase: AtomicU8,
    action: AtomicU8,
}

#[derive(Clone, Default)]
pub struct Control(Arc<State>);

impl Control {
    pub fn phase(&self) -> Phase {
        match self.0.phase.load(Ordering::Acquire) {
            1 => Phase::Recording,
            2 => Phase::Paused,
            3 => Phase::Finalizing,
            _ => Phase::Selecting,
        }
    }

    pub fn stop(&self) {
        self.0.action.store(2, Ordering::Release);
    }

    pub fn toggle_pause(&self) {
        if matches!(self.phase(), Phase::Recording | Phase::Paused) {
            let _ = self
                .0
                .action
                .try_update(Ordering::AcqRel, Ordering::Acquire, |value| {
                    (value < 2).then_some(1_u8.saturating_sub(value))
                });
        }
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Selection cancelled")
    }
}

impl std::error::Error for Cancelled {}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Codec {
    #[default]
    H264,
    Hevc,
}

impl Codec {
    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264",
            Self::Hevc => "HEVC",
        }
    }

    fn argument(self) -> &'static str {
        match self {
            Self::H264 => "h264",
            Self::Hevc => "hevc",
        }
    }
}

#[derive(Debug, serde::Deserialize)]
pub struct Microphone {
    pub id: String,
    pub name: String,
}

pub fn microphones() -> Result<Vec<Microphone>> {
    let result = Command::new(helper())
        .arg("--microphones")
        .output()
        .context("List macOS audio input devices")?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    serde_json::from_slice(&result.stdout).context("Read macOS audio input devices")
}

#[derive(Default)]
pub struct Options<'a> {
    pub control: Option<&'a Control>,
    pub codec: Codec,
    /// None uses the macOS default input.
    pub microphone: Option<&'a str>,
}

pub fn export_av1(source: &Path, destination: &Path) -> Result<()> {
    let capabilities = crate::export::Capabilities::discover()?;
    crate::export::transcode(
        source,
        destination,
        crate::export::Preset::Av1Web,
        &capabilities,
    )
}

fn helper() -> PathBuf {
    if let Ok(executable) = std::env::current_exe()
        && let Some(directory) = executable.parent()
        && directory.ends_with("Contents/MacOS")
    {
        return directory.join("snapctl-sck");
    }
    PathBuf::from(concat!(env!("OUT_DIR"), "/snapctl-sck"))
}

pub fn request_microphone_access() -> Result<()> {
    let result = Command::new(helper())
        .arg("--microphone-access")
        .output()
        .context("Open the macOS microphone permission request")?;
    ensure!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr).trim()
    );
    Ok(())
}

pub(crate) fn capture(request: Request, path: &Path, options: Options<'_>) -> Result<()> {
    let mut command = Command::new(helper());
    command
        .arg(path)
        .arg(match request.source {
            Source::Fixture => "fixture",
            Source::Window => "window",
            Source::Display => "display",
            Source::Region => "region",
        })
        .arg(request.seconds.unwrap_or_default().to_string())
        .arg(if request.force_copy { "copy" } else { "direct" })
        .arg(match request.audio {
            Audio::Off => "off",
            Audio::Microphone => "mic",
            Audio::System => "system",
            Audio::Both => "both",
        })
        .arg(request.extension())
        .arg(std::process::id().to_string())
        .arg(options.codec.argument())
        .arg(options.microphone.unwrap_or_default());
    let Some(control) = options.control else {
        let result = command.output().context("Launch ScreenCaptureKit bridge")?;
        if result.status.code() == Some(2) {
            return Err(Cancelled.into());
        }
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr).trim()
        );
        let stdout = String::from_utf8_lossy(&result.stdout);
        for line in stdout.lines() {
            capture_diagnostics(line);
        }
        print!("{stdout}");
        return Ok(());
    };
    let mut child = command
        .arg("--interactive")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .context("Launch ScreenCaptureKit bridge")?;
    let mut input = child.stdin.take().context("No capture control pipe")?;
    let output = child.stdout.take().context("No capture status pipe")?;
    let mut error = child.stderr.take().context("No capture error pipe")?;
    std::thread::scope(|scope| {
        let reader = scope.spawn(move || {
            for line in BufReader::new(output)
                .lines()
                .map_while(std::result::Result::ok)
            {
                let phase = match line.as_str() {
                    "state=recording" => Phase::Recording,
                    "state=paused" => Phase::Paused,
                    "state=finalizing" => Phase::Finalizing,
                    _ => {
                        capture_diagnostics(&line);
                        println!("{line}");
                        continue;
                    }
                };
                control.0.phase.store(phase as u8, Ordering::Release);
            }
        });
        let errors = scope.spawn(move || {
            let mut detail = Vec::new();
            error.read_to_end(&mut detail).map(|_| detail)
        });
        let mut action = 0;
        let status = loop {
            match child.try_wait() {
                Ok(Some(status)) => break status,
                Ok(None) => {}
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error).context("Wait for ScreenCaptureKit bridge");
                }
            }
            let next = control.0.action.load(Ordering::Acquire);
            if action != next {
                action = next;
                let _ = input.write_all(match next {
                    1 => b"pause\n",
                    2 => b"stop\n",
                    _ => b"resume\n",
                });
            }
            std::thread::sleep(Duration::from_millis(30));
        };
        drop(input);
        reader.join().ok();
        let detail = errors.join().unwrap_or_else(|_| Ok(Vec::new()))?;
        if status.code() == Some(2) {
            return Err(Cancelled.into());
        }
        ensure!(
            status.success(),
            "{}",
            String::from_utf8_lossy(&detail).trim()
        );
        Ok(())
    })
}

fn capture_diagnostics(line: &str) {
    use crate::diagnostics::{self, ResultKind};
    let Some((adapter, fields)) = line
        .strip_prefix("adapter=")
        .and_then(|line| line.split_once(" encoder="))
    else {
        return;
    };
    let mut parts = fields.split_whitespace();
    let Some(encoder) = parts
        .next()
        .and_then(|name| name.strip_prefix("VideoToolbox/"))
    else {
        return;
    };
    let encoder = match encoder {
        "H264" => "VideoToolbox H.264",
        "HEVC" => "VideoToolbox HEVC",
        _ => return,
    };
    let fields: std::collections::HashMap<_, _> =
        parts.filter_map(|field| field.split_once('=')).collect();
    if let Some((width, height)) = fields.get("size").and_then(|size| size.split_once('x'))
        && let (Ok(width), Ok(height)) = (width.parse(), height.parse())
    {
        diagnostics::codec(Some(adapter), encoder, width, height, 30);
    }
    if fields.get("format") == Some(&"NV12") {
        diagnostics::format("NV12");
    }
    let count = |name| {
        fields
            .get(name)
            .and_then(|number| number.parse::<u64>().ok())
    };
    if let (Some(frames), Some(drops), Some(copies)) =
        (count("frames"), count("drops"), count("explicit_copies"))
    {
        diagnostics::counts(frames, drops, copies);
    }
    if fields.get("source_ended") == Some(&"1") {
        diagnostics::finish(ResultKind::SourceEnded);
    }
}
