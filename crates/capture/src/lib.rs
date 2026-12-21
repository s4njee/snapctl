//! M0 synchronous capture adapter. Call on a worker, never on the GPUI event loop.
use anyhow::{Context, Result, ensure};
use std::path::Path;

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub mod diagnostics;
pub mod export;

#[cfg(target_os = "macos")]
pub mod macos;

#[cfg(target_os = "linux")]
pub mod audio;
#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "linux")]
mod privacy;
#[cfg(target_os = "linux")]
pub mod recording;
#[cfg(target_os = "linux")]
pub mod recovery;

#[cfg(target_os = "linux")]
mod region_picker;
#[cfg(target_os = "linux")]
pub use region_picker::RegionPrompt;

#[cfg(target_os = "linux")]
pub use linux::{DesktopCapabilities, PreviousSource};
#[cfg(target_os = "linux")]
pub mod x11;

#[cfg(target_os = "linux")]
mod segments;
#[cfg(target_os = "linux")]
pub use segments::RecordingInterrupted;
#[cfg(target_os = "linux")]
pub mod session_control;
#[cfg(target_os = "linux")]
pub mod storage;

#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct LinuxOptions<'a> {
    pub previous: Option<&'a mut PreviousSource>,
    pub devices: audio::AudioDevices,
    pub control: Option<session_control::SessionControl>,
    pub include_cursor: bool,
    pub region_selector: Option<async_channel::Sender<RegionPrompt>>,
    pub x11_selector: Option<async_channel::Sender<x11::Prompt>>,
    pub recording: recording::Settings,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CaptureOutcome {
    Complete,
    SourceEnded,
    #[cfg(target_os = "linux")]
    SafelyStopped(&'static str),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Source {
    Window,
    Display,
    Region,
    #[cfg(target_os = "macos")]
    Fixture,
    #[cfg(target_os = "linux")]
    XWindow(u32),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Audio {
    Off,
    Microphone,
    System,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    Both,
}

#[derive(Clone, Copy, Debug)]
pub struct Request {
    pub source: Source,
    pub audio: Audio,
    /// None selects a single PNG.
    pub seconds: Option<u32>,
    pub force_copy: bool,
}

impl Request {
    pub fn extension(self) -> &'static str {
        if self.seconds.is_none() {
            "png"
        } else if cfg!(target_os = "macos") {
            "mov"
        } else {
            "mkv"
        }
    }

    pub fn capture(self, output: &Path) -> Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.capture_linux(output, LinuxOptions::default())
                .map(|_| ())
        }
        #[cfg(target_os = "macos")]
        {
            self.capture_macos(output, macos::Options::default())
        }
        #[cfg(not(any(target_os = "linux", target_os = "macos")))]
        anyhow::bail!("Screen capture is not available on this platform")
    }

    #[cfg(target_os = "linux")]
    pub fn capture_linux(self, output: &Path, options: LinuxOptions<'_>) -> Result<CaptureOutcome> {
        if self.seconds.is_none() {
            return self.publish(output, |stage| linux::capture(self, stage, options));
        }
        ensure!(
            self.seconds.is_some_and(|s| (1..=3600).contains(&s)),
            "duration must be 1–3600 seconds"
        );
        ensure!(!output.try_exists()?, "destination already exists");
        let output = std::path::absolute(output)?;
        let container = options.recording.container;
        ensure!(
            recording::Container::from_path(&output) == Some(container),
            "The recording filename must end in .{}",
            container.extension()
        );
        let session = recovery::Session::start(&output, container)?;
        let stage = session.stage(container);
        let captured = linux::capture(self, &stage, options);
        use diagnostics::ResultKind;
        diagnostics::finish(match &captured {
            Ok(CaptureOutcome::Complete) => ResultKind::Complete,
            Ok(CaptureOutcome::SourceEnded) => ResultKind::SourceEnded,
            Ok(CaptureOutcome::SafelyStopped(_)) => ResultKind::Storage,
            Err(error) if error.is::<session_control::CaptureCancelled>() => ResultKind::Cancelled,
            Err(_) => ResultKind::Unavailable,
        });
        match captured {
            Ok(outcome) => {
                if let Err(error) = session.publish(&stage, &output, container, false) {
                    let path = session.segments_path();
                    return Err(error).with_context(|| {
                        format!(
                            "The recording is available in Recover Recordings. {}",
                            path.display()
                        )
                    });
                }
                session.retire();
                Ok(outcome)
            }
            Err(error) if session.has_segments() => {
                match error.downcast::<RecordingInterrupted>() {
                    Ok(mut interrupted) => {
                        interrupted.recovered = Some(session.segments_path());
                        Err(interrupted.into())
                    }
                    Err(error) => {
                        Err(error).context("Completed segments are available in Recover Recordings")
                    }
                }
            }
            Err(error) => {
                session.retire();
                Err(error)
            }
        }
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn publish<T>(self, output: &Path, capture: impl FnOnce(&Path) -> Result<T>) -> Result<T> {
        ensure!(
            self.seconds.is_none_or(|s| (1..=3600).contains(&s)),
            "duration must be 1–3600 seconds"
        );
        ensure!(!output.try_exists()?, "destination already exists");
        let parent = output
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        let mut stage = tempfile::Builder::new();
        stage.prefix(".snapctl-");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            stage.permissions(std::fs::Permissions::from_mode(0o700));
        }
        let dir = stage
            .tempdir_in(parent)
            .context("create capture directory")?;
        let stage = dir.path().join(format!("clip.{}", self.extension()));
        let result = match capture(&stage) {
            Ok(result) => result,
            #[cfg(target_os = "linux")]
            Err(error) if error.is::<RecordingInterrupted>() => {
                let interrupted = error.downcast::<RecordingInterrupted>()?;
                return Err(interrupted.publish(output, dir).into());
            }
            Err(error) => return Err(error),
        };
        ensure!(stage.metadata()?.len() > 0, "empty capture");
        // Publish on the same filesystem, without replacing a file created while recording.
        std::fs::hard_link(&stage, output).context("publish capture")?;
        Ok(result)
    }

    #[cfg(target_os = "macos")]
    pub fn capture_macos(self, output: &Path, options: macos::Options<'_>) -> Result<()> {
        if self.seconds.is_some() {
            diagnostics::begin("ScreenCaptureKit");
        }
        let capture = self.publish(output, |stage| macos::capture(self, stage, options));
        if self.seconds.is_some() {
            use diagnostics::ResultKind;
            diagnostics::finish(match &capture {
                Ok(()) => ResultKind::Complete,
                Err(error) if error.is::<macos::Cancelled>() => ResultKind::Cancelled,
                Err(_) => ResultKind::Unavailable,
            });
        }
        capture
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn does_not_overwrite_an_existing_destination() -> Result<()> {
        let file = tempfile::NamedTempFile::new()?;
        std::fs::write(file.path(), b"keep")?;
        let request = Request {
            source: Source::Display,
            seconds: Some(60),
            audio: Audio::Off,
            force_copy: false,
        };
        assert!(request.capture(file.path()).is_err());
        assert_eq!(std::fs::read(file.path())?, b"keep");
        Ok(())
    }

    #[cfg(target_os = "macos")]
    #[test]
    #[ignore = "requires a logged-in graphical session"]
    fn mac_window_png() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.png");
        Request {
            source: Source::Fixture,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        }
        .capture(&path)?;
        assert!(std::fs::read(path)?.starts_with(b"\x89PNG\r\n\x1a\n"));
        Ok(())
    }
}
