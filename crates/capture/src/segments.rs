//! Independently playable Matroska fragments for interrupted recordings.
use crate::{recording::Container, recovery};
use anyhow::{Context, Result, bail, ensure};
use gst::prelude::*;
use std::{
    fmt, fs,
    path::{Path, PathBuf},
    time::{Duration, Instant},
};

#[derive(Debug)]
pub struct RecordingInterrupted {
    pub offer_compatible: bool,
    pub recovered: Option<PathBuf>,
    pub fragment_count: usize,
    reason: String,
    files: Vec<PathBuf>,
}

impl fmt::Display for RecordingInterrupted {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "Recording interrupted. {}.",
            self.reason.trim_end_matches('.')
        )?;
        if let Some(folder) = &self.recovered {
            write!(
                f,
                " Saved {} playable segment{} in {}.",
                self.fragment_count,
                if self.fragment_count == 1 { "" } else { "s" },
                folder.display()
            )?;
        }
        Ok(())
    }
}

impl std::error::Error for RecordingInterrupted {}

impl RecordingInterrupted {
    pub(crate) fn publish(mut self, output: &Path, staging: tempfile::TempDir) -> Self {
        if self.files.is_empty() {
            return self;
        }
        let parent = staging.path().parent().unwrap_or(Path::new("."));
        let name = output.file_stem().unwrap_or_default().to_string_lossy();
        let result = (|| {
            let folder = tempfile::Builder::new()
                .prefix(&format!("{name}-recovered-"))
                .tempdir_in(parent)?;
            for (index, file) in self.files.iter().enumerate() {
                fs::hard_link(
                    file,
                    folder.path().join(format!("part-{:05}.mkv", index + 1)),
                )?;
            }
            Ok::<_, std::io::Error>(folder.keep())
        })();
        self.recovered = Some(result.unwrap_or_else(|error| {
            eprintln!("Could not publish recovered recording fragments. {error}");
            // The staging directory is private and on the same filesystem.
            // Keep the finalized files even when publication fails.
            staging.keep().join("segments")
        }));
        self
    }
}

pub(crate) struct Segments {
    directory: PathBuf,
    stage: PathBuf,
    audio_tracks: usize,
    closed: Vec<PathBuf>,
}

impl Segments {
    pub(crate) const SINK: &str = "splitmuxsink name=mux async-finalize=true muxer-factory=matroskamux max-size-time=3000000000 send-keyframe-requests=true";

    pub(crate) fn new(stage: &Path, sink: &gst::Element, audio_tracks: usize) -> Result<Self> {
        let directory = stage.with_file_name("segments");
        let path = directory
            .to_str()
            .context("GStreamer needs a UTF-8 destination")?
            .to_owned();
        fs::create_dir(&directory)?;
        recovery::checkpoint(stage, None, audio_tracks)?;
        sink.connect("format-location", false, move |args| {
            let index = args[1].get::<u32>().expect("splitmuxsink fragment index");
            Some(format!("{path}/part-{index:05}.mkv").to_value())
        });
        Ok(Self {
            directory,
            stage: stage.to_owned(),
            audio_tracks,
            closed: Vec::new(),
        })
    }

    pub(crate) fn observe(&mut self, message: &gst::MessageRef) -> Result<()> {
        let gst::MessageView::Element(event) = message.view() else {
            return Ok(());
        };
        let Some(event) = event.structure() else {
            return Ok(());
        };
        if event.name() == "splitmuxsink-fragment-closed"
            && let Ok(location) = event.get::<&str>("location")
            && let path = Path::new(location)
            && path.parent() == Some(&self.directory)
            && path
                .metadata()
                .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
            && !self.closed.iter().any(|closed| closed == path)
        {
            recovery::checkpoint(&self.stage, Some(path), self.audio_tracks)?;
            self.closed.push(path.to_owned());
        }
        Ok(())
    }

    pub(crate) fn interrupted(
        &self,
        reason: String,
        offer_compatible: bool,
    ) -> RecordingInterrupted {
        let mut files = self.closed.clone();
        files.sort_unstable();
        RecordingInterrupted {
            reason,
            offer_compatible,
            recovered: None,
            fragment_count: files.len(),
            files,
        }
    }

    pub(crate) fn finish(mut self, output: &Path, audio_tracks: usize) -> Result<()> {
        self.closed.sort_unstable();
        let container = Container::from_path(output).unwrap_or_default();
        assemble(&self.closed, output, audio_tracks, container).map_err(|error| {
            self.interrupted(
                format!("Could not assemble the recording. {error:#}"),
                false,
            )
            .into()
        })
    }
}

pub(crate) fn assemble(
    files: &[PathBuf],
    output: &Path,
    audio_tracks: usize,
    container: Container,
) -> Result<()> {
    match (files, container) {
        ([], _) => bail!("The recorder did not finalize a segment"),
        ([only], Container::Matroska) => {
            return fs::hard_link(only, output).context("Stage the recording");
        }
        _ => {}
    }
    let muxer = match container {
        Container::Matroska => "matroskamux",
        Container::Webm => "webmmux",
    };
    let tracks = (0..audio_tracks)
        .map(|index| {
            format!(
                " fragments.audio_{index} ! queue name=joined_audio_{index} ! mux.audio_{index}"
            )
        })
        .collect::<String>();
    let pipeline = gst::parse::launch(&format!(
            "splitmuxsrc name=fragments fragments.video_0 ! queue ! {muxer} name=mux ! filesink name=file{tracks}"
        ))?.downcast::<gst::Pipeline>().map_err(|_| anyhow::anyhow!("Invalid segment pipeline"))?;
    let result = (|| {
        let source = pipeline.by_name("fragments").context("No segment source")?;
        if source.find_property("num-open-fragments").is_some() {
            source.set_property("num-open-fragments", 4_u32);
        }
        let files = files
            .iter()
            .map(|file| {
                file.to_str()
                    .context("GStreamer needs UTF-8 fragment paths")
            })
            .collect::<Result<Vec<_>>>()?;
        let files = gst::glib::StrV::from(files);
        source.connect("format-location", false, move |_| Some(files.to_value()));
        pipeline
            .by_name("file")
            .context("No output file")?
            .set_property(
                "location",
                output
                    .to_str()
                    .context("GStreamer needs a UTF-8 output path")?,
            );
        for index in 0..audio_tracks {
            let pad = pipeline
                .by_name(&format!("joined_audio_{index}"))
                .and_then(|queue| queue.static_pad("sink"))
                .context("No joined Opus input")?;
            let clock = std::sync::Mutex::new(AudioJoin::default());
            pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                if let Some(buffer) = info.buffer_mut()
                    && let Some(pts) = buffer.pts()
                {
                    let duration = buffer
                        .duration()
                        .unwrap_or(gst::ClockTime::from_mseconds(20));
                    let adjusted = clock.lock().unwrap().append(pts, duration);
                    let Some(adjusted) = adjusted else {
                        return gst::PadProbeReturn::Drop;
                    };
                    if adjusted != pts {
                        let buffer = buffer.make_mut();
                        buffer.set_pts(adjusted);
                        if buffer.dts().is_some() {
                            buffer.set_dts(adjusted);
                        }
                    }
                }
                gst::PadProbeReturn::Ok
            });
        }
        let bus = pipeline.bus().context("No fragment message bus")?;
        pipeline.set_state(gst::State::Playing)?;
        let mut size = 0;
        let mut progress = Instant::now();
        loop {
            if let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(250)) {
                match message.view() {
                    gst::MessageView::Eos(_) => return Ok(()),
                    gst::MessageView::Error(error) => bail!("{}", error.error()),
                    _ => {}
                }
            }
            let written = output.metadata().map_or(0, |m| m.len());
            if written > size {
                size = written;
                progress = Instant::now();
            }
            ensure!(
                progress.elapsed() < Duration::from_secs(15),
                "No progress joining the recording fragments"
            );
        }
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result
}

#[derive(Default)]
struct AudioJoin {
    end: Option<gst::ClockTime>,
}

impl AudioJoin {
    fn append(&mut self, pts: gst::ClockTime, duration: gst::ClockTime) -> Option<gst::ClockTime> {
        // Each fragment can contain overlapping Opus preroll for independent
        // playback. Drop repeated packets when joining, and snap sub-packet
        // overlaps caused by rounded fragment offsets to the previous end.
        if self
            .end
            .is_some_and(|end| pts < end && end - pts >= duration / 2)
        {
            return None;
        }
        let pts = self.end.map_or(pts, |end| end.max(pts));
        self.end = Some(pts + duration);
        Some(pts)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn joined_audio_discards_repeated_preroll_and_keeps_next_packet() {
        let ms = gst::ClockTime::from_mseconds;
        let mut join = AudioJoin::default();
        for pts in (3911..=4031).step_by(20) {
            assert_eq!(join.append(ms(pts), ms(20)), Some(ms(pts)));
        }
        for repeated in [3967, 3987, 4007, 4027] {
            assert_eq!(join.append(ms(repeated), ms(20)), None);
        }
        assert_eq!(join.append(ms(4047), ms(20)), Some(ms(4051)));
        assert_eq!(join.append(ms(4067), ms(20)), Some(ms(4071)));
        assert_eq!(join.append(ms(4111), ms(20)), Some(ms(4111)));
    }
}
