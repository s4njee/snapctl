use crate::{
    Audio, CaptureOutcome, LinuxOptions, Request, Source,
    audio::{AudioDevices, AudioInventory, gain_multiplier},
    recording::{self, Encoder, Resolution, Target},
    region_picker::{self, ApprovedRegion},
    session_control::{CaptureCancelled, Phase, SessionControl},
};
use anyhow::{Context, Result, bail, ensure};
use ashpd::desktop::{
    PersistMode, ResponseError,
    screencast::{CursorMode, Screencast, SelectSourcesOptions, SourceType},
};
use futures_lite::{StreamExt, future};
use gst::prelude::*;
use snapctl_core::region::FrameSize;
use std::{
    os::fd::AsRawFd,
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

/// An in-memory grant. The portal can invalidate it at any time.
#[derive(Default)]
pub struct PreviousSource {
    grant: Option<(Source, Option<CursorMode>, String)>,
    region: Option<ApprovedRegion>,
}

impl PreviousSource {
    pub fn forget(&mut self) {
        self.grant = None;
    }
}

pub fn capture(request: Request, path: &Path, options: LinuxOptions<'_>) -> Result<CaptureOutcome> {
    gst::init()?;
    let audio = Inputs::resolve(request, options.devices.clone())?;
    if let Source::XWindow(id) = request.source {
        ensure!(id != 0, "expected a specific X11 window");
        let fps = request
            .seconds
            .map_or(30, |_| options.recording.frame_rate.fps());
        let source = format!(
            "ximagesrc xid={id} show-pointer={} use-damage=false name=source ! video/x-raw,framerate={fps}/1",
            options.include_cursor
        );
        let revoked = AtomicBool::new(false);
        let control = options.control.as_ref();
        let recording = request
            .seconds
            .map(|_| {
                if let Some(control) = control {
                    control.set_phase(Phase::CheckingEncoder);
                }
                let size = source_size(&source, &revoked, control)?;
                RecordingPlan::prepare(request, &options.recording, size, None)
            })
            .transpose()?;
        return run(
            request,
            path,
            VideoInput {
                source: &source,
                crop: None,
                recording: recording.as_ref(),
            },
            &revoked,
            &audio,
            control,
        );
    }
    future::block_on(portal_capture(request, path, audio, options))
}

async fn portal_capture(
    request: Request,
    path: &Path,
    audio: Inputs,
    options: LinuxOptions<'_>,
) -> Result<CaptureOutcome> {
    let LinuxOptions {
        mut previous,
        control,
        include_cursor,
        mut region_selector,
        recording,
        ..
    } = options;
    let portal = Screencast::new()
        .await
        .context("Open the desktop screen-sharing service")?;
    let available = portal.available_source_types().await?;
    let sources = available
        & match request.source {
            Source::Window => SourceType::Window.into(),
            Source::Region if region_selector.is_some() => SourceType::Monitor | SourceType::Window,
            _ => SourceType::Monitor.into(),
        };
    ensure!(
        !sources.is_empty(),
        "This desktop picker does not offer the requested capture source"
    );
    let cursor = if portal.version() >= 2 {
        let modes = portal.available_cursor_modes().await?;
        Some(if include_cursor {
            ensure!(
                modes.contains(CursorMode::Embedded),
                "This desktop cannot embed the cursor in a recording"
            );
            CursorMode::Embedded
        } else if modes.contains(CursorMode::Hidden) {
            CursorMode::Hidden
        } else {
            ensure!(
                modes.contains(CursorMode::Metadata),
                "This desktop cannot capture with the cursor hidden"
            );
            // Metadata does not change the shared pixels. The encoder never
            // composites the separate cursor, so it stays out of the file.
            CursorMode::Metadata
        })
    } else {
        ensure!(
            !include_cursor,
            "This desktop picker does not offer cursor selection"
        );
        None
    };
    let remember = portal.version() >= 4 && previous.is_some();
    // Restore tokens are single-use. Retain a grant only for the source type that created it.
    let mut token = previous
        .as_mut()
        .and_then(|previous| previous.grant.take())
        .filter(|(source, saved_cursor, _)| *source == request.source && *saved_cursor == cursor)
        .map(|(_, _, token)| token);
    loop {
        let session = portal.create_session(Default::default()).await?;
        let mut options = SelectSourcesOptions::default()
            .set_sources(Some(sources))
            .set_multiple(false)
            .set_cursor_mode(cursor);
        if portal.version() >= 4 {
            options = options
                .set_persist_mode(if remember {
                    PersistMode::Application
                } else {
                    PersistMode::DoNot
                })
                .set_restore_token(token.as_deref());
        }
        let select = async {
            portal.select_sources(&session, options).await?.response()?;
            portal
                .start(&session, None, Default::default())
                .await?
                .response()
        };
        let selection = if let Some(control) = &control {
            future::race(select, async {
                while !control.stopped() {
                    async_io::Timer::after(Duration::from_millis(50)).await;
                }
                Err(ashpd::Error::Response(ResponseError::Cancelled))
            })
            .await
        } else {
            select.await
        };
        let response = match selection {
            Ok(response) => response,
            Err(ashpd::Error::Response(ResponseError::Cancelled)) => {
                let _ = session.close().await;
                return Err(CaptureCancelled.into());
            }
            Err(_) if token.take().is_some() => {
                let _ = session.close().await;
                continue;
            }
            Err(error) => {
                let _ = session.close().await;
                return Err(error)
                    .context("Screen sharing was unavailable. Open the picker again to retry");
            }
        };
        let result = async {
            let [stream] = response.streams() else {
                bail!("The picker did not return one source")
            };
            ensure!(
                stream
                    .source_type()
                    .is_none_or(|selected| sources.contains(selected)),
                "The picker returned a different source type"
            );
            let mut closed = session.receive_closed().await?;
            let revoked = Arc::new(AtomicBool::new(false));
            let worker_revoked = Arc::clone(&revoked);
            let node = stream.pipe_wire_node_id();
            let source =
                move |fd| format!("pipewiresrc name=source fd={fd} path={node} keepalive-time=250");
            let capture = async {
                let control = control.clone();
                let probe_control = control.clone();
                let probe_revoked = worker_revoked.clone();
                let preview_path = path.with_file_name("region-preview.png");
                let prior_region = previous.as_ref().and_then(|previous| previous.region);
                let probe = if region_selector.is_some() || request.seconds.is_some() {
                    Some(
                        portal
                            .open_pipe_wire_remote(&session, Default::default())
                            .await?,
                    )
                } else {
                    None
                };
                let prompt = region_selector.take();
                let recording = recording.clone();
                let (crop, plan) = blocking::unblock(move || {
                    let mut crop = None;
                    let mut size = None;
                    if let Some(remote) = probe {
                        let input = source(remote.as_raw_fd());
                        if let Some(prompt) = prompt {
                            run(
                                Request {
                                    source: Source::Display,
                                    seconds: None,
                                    audio: Audio::Off,
                                    force_copy: false,
                                },
                                &preview_path,
                                VideoInput {
                                    source: &input,
                                    crop: None,
                                    recording: None,
                                },
                                &probe_revoked,
                                &Inputs::default(),
                                None,
                            )
                            .context("Read the region preview")?;
                            drop(remote);
                            let picked = region_picker::ask(
                                &preview_path,
                                prompt,
                                prior_region,
                                &probe_revoked,
                                probe_control.as_ref(),
                            )?;
                            std::fs::remove_file(preview_path)?;
                            size = Some(picked.frame);
                            crop = Some(picked);
                        } else {
                            if let Some(control) = &probe_control {
                                control.set_phase(Phase::CheckingEncoder);
                            }
                            size = Some(
                                source_size(&input, &probe_revoked, probe_control.as_ref())
                                    .context("Check the selected source dimensions")?,
                            );
                        }
                    }
                    let plan = request
                        .seconds
                        .map(|_| {
                            if let Some(control) = &probe_control {
                                control.set_phase(Phase::CheckingEncoder);
                            }
                            RecordingPlan::prepare(
                                request,
                                &recording,
                                size.context("No source dimensions")?,
                                crop,
                            )
                        })
                        .transpose()?;
                    Ok::<_, anyhow::Error>((crop, plan))
                })
                .await?;
                let remote = portal
                    .open_pipe_wire_remote(&session, Default::default())
                    .await?;
                let path = path.to_owned();
                blocking::unblock(move || {
                    let live_source = source(remote.as_raw_fd());
                    run(
                        request,
                        &path,
                        VideoInput {
                            source: &live_source,
                            crop,
                            recording: plan.as_ref(),
                        },
                        &worker_revoked,
                        &audio,
                        control.as_ref(),
                    )
                    .map(|outcome| (outcome, crop))
                })
                .await
            };
            future::race(capture, async move {
                if closed.next().await.is_some() {
                    revoked.store(true, Ordering::Release);
                }
                future::pending().await
            })
            .await
        }
        .await;
        let _ = session.close().await;
        if let Ok((outcome, crop)) = result
            && let Some(previous) = previous
        {
            if outcome == CaptureOutcome::Complete {
                previous.grant = response
                    .restore_token()
                    .map(|token| (request.source, cursor, token.to_owned()));
            }
            if crop.is_some() {
                previous.region = crop;
            }
        }
        return result.map(|(outcome, _)| outcome);
    }
}

struct RecordingPlan {
    encoder: Encoder,
    source: FrameSize,
    encoded: Target,
    visible: FrameSize,
    resize: bool,
}

impl RecordingPlan {
    fn prepare(
        request: Request,
        settings: &recording::Settings,
        source: FrameSize,
        crop: Option<ApprovedRegion>,
    ) -> Result<Self> {
        let visible = if let Some(crop) = crop {
            FrameSize {
                width: crop.rect.width(),
                height: crop.rect.height(),
            }
        } else if request.source == Source::Region {
            FrameSize {
                width: source.width - 2 * (source.width / 4),
                height: source.height - 2 * (source.height / 4),
            }
        } else {
            source
        };
        let target = settings.target(visible.width, visible.height);
        let (encoder, encoded) = recording::prepare(settings, target, request.force_copy)?;
        Ok(Self {
            encoder,
            source,
            encoded,
            visible,
            resize: settings.resolution != Resolution::Source,
        })
    }
}

fn source_size(
    source: &str,
    revoked: &AtomicBool,
    control: Option<&SessionControl>,
) -> Result<FrameSize> {
    let guard = Pipeline(
        gst::parse::launch(&format!(
            "{source} ! video/x-raw ! fakesink name=sample sync=false"
        ))?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("Invalid source probe"))?,
    );
    let sink = guard
        .0
        .by_name("sample")
        .and_then(|e| e.static_pad("sink"))
        .context("No source probe sink")?;
    let bus = guard.0.bus().context("No source probe bus")?;
    if let Err(error) = guard.0.set_state(gst::State::Playing) {
        while let Some(message) = bus.pop() {
            if let gst::MessageView::Error(error) = message.view() {
                bail!("Could not inspect the source: {}", error.error());
            }
        }
        return Err(error.into());
    }
    let start = Instant::now();
    loop {
        if control.is_some_and(SessionControl::stopped) {
            return Err(CaptureCancelled.into());
        }
        ensure!(
            !revoked.load(Ordering::Acquire),
            "The selected source closed during the encoder check"
        );
        if let Some(caps) = sink.current_caps()
            && let Some(raw) = caps.structure(0)
            && let (Ok(width), Ok(height)) = (raw.get::<i32>("width"), raw.get::<i32>("height"))
            && width > 0
            && height > 0
        {
            return Ok(FrameSize {
                width: width as u32,
                height: height as u32,
            });
        }
        if let Some(message) = bus.timed_pop(gst::ClockTime::from_mseconds(40))
            && let gst::MessageView::Error(error) = message.view()
        {
            bail!("Could not inspect the source: {}", error.error());
        }
        ensure!(
            start.elapsed() < Duration::from_secs(8),
            "Timed out checking the selected source size"
        );
    }
}

struct VideoInput<'a> {
    source: &'a str,
    crop: Option<ApprovedRegion>,
    recording: Option<&'a RecordingPlan>,
}

#[derive(Default)]
struct Stats {
    input: u64,
    output: u64,
    copies: u64,
    first: Option<gst::ClockTime>,
    last: Option<gst::ClockTime>,
}

struct Pipeline(gst::Pipeline);
impl Drop for Pipeline {
    fn drop(&mut self) {
        let _ = self.0.set_state(gst::State::Null);
    }
}

fn drain_inputs(pipe: &gst::Pipeline) {
    for name in ["video_ingest", "mic_ingest", "playback_ingest"] {
        if let Some(pad) = pipe
            .by_name(name)
            .and_then(|queue| queue.static_pad("sink"))
        {
            pad.send_event(gst::event::Eos::new());
        }
    }
}

#[derive(Default)]
struct Inputs {
    microphone: Option<String>,
    playback: Option<String>,
    gain_db: i32,
    muted: bool,
}

impl Inputs {
    fn resolve(request: Request, devices: AudioDevices) -> Result<Self> {
        if request.seconds.is_none() || request.audio == Audio::Off {
            return Ok(Self::default());
        }
        let audio = AudioInventory::query()?;
        let microphone = matches!(request.audio, Audio::Microphone | Audio::Both)
            .then(|| {
                audio
                    .microphone(devices.microphone.as_deref())
                    .map(str::to_owned)
            })
            .transpose()?;
        let playback = matches!(request.audio, Audio::System | Audio::Both)
            .then(|| {
                audio
                    .monitor(devices.playback.as_deref())
                    .map(str::to_owned)
            })
            .transpose()?;
        Ok(Self {
            microphone,
            playback,
            gain_db: devices.microphone_gain_db,
            muted: devices.microphone_muted,
        })
    }

    fn recording_chain(&self, description: &mut String) {
        let mic = " pulsesrc name=microphone ! queue name=mic_ingest ! audioconvert ! audioresample ! audio/x-raw,rate=48000 ! volume name=mic_gain !";
        let playback = " pulsesrc name=playback ! queue name=playback_ingest ! audioconvert ! audioresample ! audio/x-raw,rate=48000 ! volume name=playback_gain !";
        let encode = " audioconvert ! identity name=audio_clock ! opusenc ! queue ! mux.";
        match (&self.microphone, &self.playback) {
            (Some(_), Some(_)) => {
                description.push_str(" audiomixer name=audio_mix start-time-selection=first !");
                description.push_str(encode);
                for input in [mic, playback] {
                    description.push_str(input);
                    description
                        .push_str(" audio/x-raw,format=F32LE,rate=48000,channels=2 ! audio_mix.");
                }
            }
            (Some(_), None) => {
                description.push_str(mic);
                description.push_str(encode);
            }
            (None, Some(_)) => {
                description.push_str(playback);
                description.push_str(encode);
            }
            (None, None) => {}
        }
    }
}

/// Both sources stay connected while paused. Remove the same pipeline
/// running-time interval from video and PCM before either encoder sees it.
#[derive(Default)]
struct PauseTimeline {
    start: Option<gst::ClockTime>,
    resumed_at: Option<gst::ClockTime>,
    skipped: gst::ClockTime,
}

impl PauseTimeline {
    fn resume(&mut self, time: gst::ClockTime) {
        if let Some(start) = self.start.take() {
            self.skipped += time.saturating_sub(start);
            self.resumed_at = Some(time);
        }
    }

    fn retain(&self, buffer: &mut gst::Buffer) -> bool {
        if self.start.is_some()
            || self
                .resumed_at
                .zip(buffer.pts())
                .is_some_and(|(resume, pts)| pts < resume)
        {
            return false;
        }
        if self.skipped != gst::ClockTime::ZERO {
            let sample = buffer.make_mut();
            sample.set_pts(sample.pts().map(|time| time.saturating_sub(self.skipped)));
            sample.set_dts(sample.dts().map(|time| time.saturating_sub(self.skipped)));
        }
        true
    }
}

fn run(
    req: Request,
    path: &Path,
    video: VideoInput<'_>,
    revoked: &AtomicBool,
    audio: &Inputs,
    control: Option<&SessionControl>,
) -> Result<CaptureOutcome> {
    let VideoInput {
        source,
        crop,
        recording,
    } = video;
    let center_crop = req.source == Source::Region && crop.is_none();
    let mut description = format!(
        "{source} ! queue name=video_ingest max-size-buffers=4 max-size-bytes=0 max-size-time=0 leaky=downstream ! "
    );
    if let Some(crop) = crop {
        let frame = crop.frame;
        let rect = crop.rect;
        // A resize could move private pixels into the selection. Restrict
        // negotiation to the exact geometry used to pick the crop.
        description.push_str(&format!(
            "video/x-raw,width={},height={} ! videoconvert ! video/x-raw,format=BGRA,pixel-aspect-ratio=1/1 ! videocrop left={} top={} right={} bottom={} ! ",
            frame.width, frame.height, rect.left, rect.top, frame.width - rect.right, frame.height - rect.bottom
        ));
    } else {
        if let Some(plan) = recording {
            description.push_str(&format!(
                "video/x-raw(ANY),width={},height={},pixel-aspect-ratio=1/1 ! ",
                plan.source.width, plan.source.height
            ));
        }
        if center_crop {
            description.push_str("videoconvert ! video/x-raw,format=BGRA ! videocrop name=crop ! ");
        }
    }
    if let Some(plan) = recording {
        if !plan.resize
            && (plan.encoded.width != plan.visible.width
                || plan.encoded.height != plan.visible.height)
        {
            let right = plan.encoded.width - plan.visible.width;
            let bottom = plan.encoded.height - plan.visible.height;
            description.push_str(&format!(
                "videoconvert ! video/x-raw,format=BGRA ! videobox right=-{right} bottom=-{bottom} fill=black ! "
            ));
        }
        let chain = plan
            .encoder
            .chain(plan.encoded, req.force_copy, plan.resize);
        description.push_str(&format!(
            "videorate skip-to-first=true ! video/x-raw(ANY),framerate={}/1 ! {chain} ! queue ! matroskamux name=mux ! filesink name=file",
            plan.encoded.fps
        ));
        audio.recording_chain(&mut description);
    } else {
        description.push_str("videoconvert ! pngenc snapshot=true ! filesink name=file");
    }
    let guard = Pipeline(
        gst::parse::launch(&description)?
            .downcast::<gst::Pipeline>()
            .map_err(|_| anyhow::anyhow!("invalid pipeline"))?,
    );
    let pipe = &guard.0;
    let element = |name| {
        pipe.by_name(name)
            .with_context(|| format!("pipeline missing {name}"))
    };
    element("file")?.set_property(
        "location",
        path.to_str()
            .context("GStreamer needs a UTF-8 destination")?,
    );
    // Keep headroom when two inputs are mixed at unity gain.
    let headroom = if audio.microphone.is_some() && audio.playback.is_some() {
        0.5
    } else {
        1.0
    };
    let mic_gain = if let Some(device) = &audio.microphone {
        element("microphone")?.set_property("device", device);
        let gain = element("mic_gain")?;
        gain.set_property("volume", headroom * gain_multiplier(audio.gain_db));
        Some(gain)
    } else {
        None
    };
    if let Some(device) = &audio.playback {
        element("playback")?.set_property("device", device);
        element("playback_gain")?.set_property("volume", headroom);
    }
    if center_crop {
        let crop = element("crop")?;
        crop.static_pad("sink").unwrap().add_probe(
            gst::PadProbeType::EVENT_DOWNSTREAM,
            move |pad, info| {
                if let Some(gst::EventView::Caps(event)) = info.event().map(|e| e.view())
                    && let Some(shape) = event.caps().structure(0)
                    && let (Ok(w), Ok(h)) = (shape.get::<i32>("width"), shape.get::<i32>("height"))
                {
                    let (x, y) = (w / 4, h / 4);
                    pad.parent_element().unwrap().set_properties(&[
                        ("left", &x),
                        ("right", &x),
                        ("top", &y),
                        ("bottom", &y),
                    ]);
                }
                gst::PadProbeReturn::Ok
            },
        );
    }
    let stats = Arc::new(Mutex::new(Stats::default()));
    let limit = if control.is_some() { None } else { req.seconds };
    let input = stats.clone();
    let src = element("source")?.static_pad("src").unwrap();
    let timeline = Arc::new(Mutex::new(PauseTimeline::default()));
    let video_timeline = Arc::clone(&timeline);
    let gate = Arc::new(AtomicBool::new(false));
    let video_gate = Arc::clone(&gate);
    src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if video_gate.load(Ordering::Acquire) {
            return gst::PadProbeReturn::Drop;
        }
        if let Some(buffer) = info.buffer_mut() {
            if !video_timeline.lock().unwrap().retain(buffer) {
                return gst::PadProbeReturn::Drop;
            }
            let mut s = input.lock().unwrap();
            if let (Some(seconds), Some(first), Some(pts)) = (limit, s.first, buffer.pts())
                && pts >= first + gst::ClockTime::from_seconds(seconds.into())
            {
                return gst::PadProbeReturn::Drop;
            }
            s.input += 1;
            s.first = s.first.or(buffer.pts());
            s.last = buffer.pts();
        }
        gst::PadProbeReturn::Ok
    });
    if let Some(pad) = pipe
        .by_name("audio_clock")
        .and_then(|element| element.static_pad("src"))
    {
        let audio_timeline = Arc::clone(&timeline);
        let audio_gate = Arc::clone(&gate);
        pad.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
            if audio_gate.load(Ordering::Acquire) {
                return gst::PadProbeReturn::Drop;
            }
            if let Some(buffer) = info.buffer_mut()
                && !audio_timeline.lock().unwrap().retain(buffer)
            {
                return gst::PadProbeReturn::Drop;
            }
            gst::PadProbeReturn::Ok
        });
    }
    if let Some(plan) = recording {
        let enc = element("encoder")?;
        println!(
            "recording_path={} encoder={} target={}x{}@{}",
            plan.encoder.name(),
            plan.encoder.factory_name(),
            plan.encoded.width,
            plan.encoded.height,
            plan.encoded.fps,
        );
        if let Some(control) = control {
            control.set_recording_path(format!(
                "{} · {} · {}×{} · {} fps",
                plan.encoder.name(),
                plan.encoder.codec().label(),
                plan.encoded.width,
                plan.encoded.height,
                plan.encoded.fps
            ));
        }
        if req.force_copy {
            let counters = stats.clone();
            enc.static_pad("sink")
                .unwrap()
                .add_probe(gst::PadProbeType::BUFFER, move |_, info| {
                    if let Some(buffer) = info.buffer_mut() {
                        let Ok(copy) = buffer.copy_deep() else {
                            return gst::PadProbeReturn::Drop;
                        };
                        *buffer = copy;
                        counters.lock().unwrap().copies += 1;
                    }
                    gst::PadProbeReturn::Ok
                });
        }
        let output = stats.clone();
        enc.static_pad("src")
            .unwrap()
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                output.lock().unwrap().output += 1;
                gst::PadProbeReturn::Ok
            });
    }
    let bus = pipe.bus().unwrap();
    if let Some(control) = control {
        control.countdown()?;
    }
    let mut mic_muted = control
        .and_then(SessionControl::microphone_muted)
        .unwrap_or(audio.muted);
    if let Some(gain) = &mic_gain {
        gain.set_property("mute", mic_muted);
    }
    pipe.set_state(gst::State::Playing)?;
    let start = Instant::now();
    let mut first_frame = None;
    let mut stopping = None;
    let mut paused = false;
    let mut source_ended = false;
    loop {
        let mut lost = revoked.load(Ordering::Acquire);
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    source_ended |= req.seconds.is_some() && stopping.is_none();
                    break;
                }
                gst::MessageView::Error(e) if e.src().is_some_and(|src| src.name() == "source") => {
                    lost = true;
                }
                gst::MessageView::Error(e) => bail!(
                    "{}: {}",
                    e.src().map(|s| s.name().to_string()).unwrap_or_default(),
                    e.error()
                ),
                _ => (),
            }
        }
        if first_frame.is_none() && stats.lock().unwrap().input > 0 {
            first_frame = Some(Instant::now());
            if let Some(control) = control {
                control.set_phase(Phase::Recording);
            }
            if let Some(caps) = src.current_caps() {
                println!("source_caps={caps}");
            }
        }
        if lost && !source_ended {
            ensure!(
                req.seconds.is_some() && first_frame.is_some(),
                "The selected source ended. Open the picker to choose a source again."
            );
            source_ended = true;
            if let Some(control) = control {
                control.set_phase(Phase::Finalizing);
            }
            gate.store(true, Ordering::Release);
            // The source may have stopped its streaming thread without an
            // EOS. Drain the queues downstream of every live input directly.
            drain_inputs(pipe);
            stopping.get_or_insert_with(Instant::now);
        }
        if let Some(end) = stopping {
            ensure!(
                Instant::now().duration_since(end) < Duration::from_secs(10),
                "finalize timeout"
            );
            continue;
        }
        if let Some(control) = control {
            if let Some(gain) = &mic_gain
                && let Some(muted) = control.microphone_muted()
                && muted != mic_muted
            {
                gain.set_property("mute", muted);
                mic_muted = muted;
            }
            if control.stopped() && first_frame.is_none() {
                return Err(CaptureCancelled.into());
            }
            let wants_pause = control.wants_pause();
            if first_frame.is_some()
                && !control.stopped()
                && paused != wants_pause
                && let Some(time) = pipe.current_running_time()
            {
                paused = wants_pause;
                let mut timeline = timeline.lock().unwrap();
                if paused {
                    timeline.start = Some(time);
                    control.set_phase(Phase::Paused);
                } else {
                    timeline.resume(time);
                    control.set_phase(Phase::Recording);
                }
            }
        }
        let time_limit = limit
            .zip(first_frame)
            .is_some_and(|(seconds, first)| first.elapsed() >= Duration::from_secs(seconds.into()));
        if control.is_some_and(SessionControl::stopped) || time_limit {
            if let Some(control) = control {
                control.set_phase(Phase::Finalizing);
            }
            gate.store(true, Ordering::Release);
            drain_inputs(pipe);
            stopping = Some(Instant::now());
        } else if first_frame.is_none() {
            ensure!(
                start.elapsed() < Duration::from_secs(15),
                "no capture from selected source"
            );
        }
    }
    let s = stats.lock().unwrap();
    ensure!(s.input > 0, "source closed without a frame");
    if req.seconds.is_some() {
        ensure!(s.output > 0, "encoder produced no output");
        println!(
            "frames={} drops={} explicit_copies={} first_pts={:?} last_pts={:?} elapsed_s={:.3}",
            s.output,
            s.input.saturating_sub(s.output),
            s.copies,
            s.first,
            s.last,
            start.elapsed().as_secs_f64()
        );
    }
    Ok(if source_ended {
        CaptureOutcome::SourceEnded
    } else {
        CaptureOutcome::Complete
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn both_streams_skip_the_same_pause_intervals() -> Result<()> {
        gst::init()?;
        let ms = gst::ClockTime::from_mseconds;
        let mut clock = PauseTimeline::default();
        let mut audio = gst::Buffer::new();
        let mut video = gst::Buffer::new();
        clock.start = Some(ms(1000));
        audio.make_mut().set_pts(ms(1010));
        assert!(!clock.retain(&mut audio));
        clock.resume(ms(3000));
        video.make_mut().set_pts(ms(2999));
        assert!(!clock.retain(&mut video));
        video.make_mut().set_pts(ms(3020));
        audio.make_mut().set_pts(ms(3010));
        assert!(clock.retain(&mut video));
        assert!(clock.retain(&mut audio));
        assert_eq!(video.pts(), Some(ms(1020)));
        assert_eq!(audio.pts(), Some(ms(1010)));
        clock.start = Some(ms(4000));
        clock.resume(ms(4500));
        video.make_mut().set_pts(ms(4520));
        assert!(clock.retain(&mut video));
        assert_eq!(video.pts(), Some(ms(2020)));
        Ok(())
    }

    #[test]
    fn screenshot_crops_the_approved_frame() -> Result<()> {
        gst::init()?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.png");
        let request = Request {
            source: Source::Region,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        };
        run(
            request,
            &path,
            VideoInput {
                source: "videotestsrc name=source num-buffers=1 ! video/x-raw,width=320,height=180",
                crop: None,
                recording: None,
            },
            &AtomicBool::new(false),
            &Inputs::default(),
            None,
        )?;
        let png = std::fs::read(path)?;
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &160_u32.to_be_bytes());
        assert_eq!(&png[20..24], &90_u32.to_be_bytes());
        Ok(())
    }

    #[test]
    fn odd_region_png_contains_exactly_the_selected_pixels() -> Result<()> {
        use snapctl_core::region::{FrameSize, Region};
        use std::{fs::File, io::BufReader};

        fn decode(path: &Path) -> Result<(png::OutputInfo, Vec<u8>)> {
            let mut decoder = png::Decoder::new(BufReader::new(File::open(path)?)).read_info()?;
            let mut bytes = vec![0; decoder.output_buffer_size().context("image too large")?];
            let info = decoder.next_frame(&mut bytes)?;
            Ok((info, bytes))
        }

        gst::init()?;
        let dir = tempfile::tempdir()?;
        let full = dir.path().join("full.png");
        let cropped = dir.path().join("crop.png");
        let source = "videotestsrc name=source num-buffers=1 pattern=smpte ! video/x-raw,format=BGRA,width=320,height=180";
        let request = Request {
            source: Source::Display,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        };
        let rect = Region {
            left: 19,
            top: 7,
            right: 120,
            bottom: 86,
        };
        for (frame, input) in [
            (
                FrameSize {
                    width: 320,
                    height: 180,
                },
                source.to_owned(),
            ),
            (
                FrameSize {
                    width: 180,
                    height: 320,
                },
                format!("{source} ! videoflip video-direction=90r"),
            ),
        ] {
            for (path, crop) in [
                (&full, None),
                (&cropped, Some(ApprovedRegion { frame, rect })),
            ] {
                run(
                    request,
                    path,
                    VideoInput {
                        source: &input,
                        crop,
                        recording: None,
                    },
                    &AtomicBool::new(false),
                    &Inputs::default(),
                    None,
                )?;
            }
            let (full_info, full) = decode(&full)?;
            let (crop_info, pixels) = decode(&cropped)?;
            assert_eq!((crop_info.width, crop_info.height), (101, 79));
            assert_eq!(crop_info.color_type, full_info.color_type);
            let left = rect.left as usize * full_info.color_type.samples();
            for (i, row) in pixels[..crop_info.buffer_size()]
                .chunks_exact(crop_info.line_size)
                .enumerate()
            {
                let start = (rect.top as usize + i) * full_info.line_size + left;
                assert_eq!(row, &full[start..start + crop_info.line_size]);
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires selecting the generated window in a Wayland session"]
    fn stale_portal_token_prompts_for_a_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fresh.png");
        let mut previous = PreviousSource {
            grant: Some((
                Source::Window,
                Some(CursorMode::Hidden),
                "deadline-expired-probe-token".into(),
            )),
            region: None,
        };
        Request {
            source: Source::Window,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        }
        .capture_linux(
            &path,
            LinuxOptions {
                previous: Some(&mut previous),
                ..Default::default()
            },
        )?;
        assert!(std::fs::read(path)?.starts_with(b"\x89PNG\r\n\x1a\n"));
        Ok(())
    }
}
