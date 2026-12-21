use crate::{
    Audio, CaptureOutcome, LinuxOptions, Request, Source,
    audio::{AudioDevices, AudioInventory, TrackLayout, gain_multiplier},
    diagnostics::{self, ResultKind},
    recording::{self, Encoder, EncoderChoice, Resolution, Target},
    region_picker::{self, ApprovedRegion},
    segments::Segments,
    session_control::{CaptureCancelled, Phase, SessionControl},
    x11,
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
        atomic::{AtomicBool, AtomicU64, Ordering},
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

#[derive(Clone, Copy, Default)]
struct PortalModes {
    window: bool,
    display: bool,
    hidden_cursor: bool,
    visible_cursor: bool,
}

impl PortalModes {
    fn supports(self, source: Source, freeform: bool, cursor: bool) -> bool {
        let available = match source {
            Source::Window => self.window,
            Source::Region if freeform => self.window || self.display,
            _ => self.display,
        };
        available
            && if cursor {
                self.visible_cursor
            } else {
                self.hidden_cursor
            }
    }
}

async fn portal_modes() -> Result<PortalModes> {
    future::race(
        async {
            let portal = Screencast::new().await?;
            let sources = portal.available_source_types().await?;
            let mut modes = PortalModes {
                window: sources.contains(SourceType::Window),
                display: sources.contains(SourceType::Monitor),
                hidden_cursor: true,
                visible_cursor: false,
            };
            if portal.version() >= 2 {
                let cursor = portal.available_cursor_modes().await?;
                modes.hidden_cursor =
                    cursor.contains(CursorMode::Hidden) || cursor.contains(CursorMode::Metadata);
                modes.visible_cursor = cursor.contains(CursorMode::Embedded);
            }
            Ok(modes)
        },
        async {
            async_io::Timer::after(Duration::from_secs(2)).await;
            bail!("The desktop did not report its capture modes");
        },
    )
    .await
}

pub struct DesktopCapabilities {
    portal: PortalModes,
    x11: bool,
}

impl DesktopCapabilities {
    pub fn detect() -> Self {
        let portal = future::block_on(portal_modes()).unwrap_or_default();
        let x11 = x11::desktop_session()
            && gst::init().is_ok()
            && gst::ElementFactory::find("ximagesrc").is_some()
            && x11::Desktop::connect().is_ok();
        Self { portal, x11 }
    }

    pub fn source_hint(&self, source: Source, cursor: bool) -> &'static str {
        if self.portal.supports(source, true, cursor) {
            match source {
                Source::Region => "Choose a supported window or display and draw a region.",
                Source::Window => "Choose a window in the desktop picker.",
                _ => "Choose a display in the desktop picker.",
            }
        } else if self.x11 {
            "Choose a source in the Snapctl X11 picker."
        } else if self.portal.supports(source, true, !cursor) {
            "This source requires a different cursor setting."
        } else if self.portal.window || self.portal.display {
            "The desktop picker does not offer this source."
        } else {
            "Screen sharing is unavailable. Start a supported desktop session or check its portal."
        }
    }
}

pub fn capture(request: Request, path: &Path, options: LinuxOptions<'_>) -> Result<CaptureOutcome> {
    gst::init()?;
    let audio = Inputs::resolve(request, options.devices.clone())?;
    let native = matches!(request.source, Source::XWindow(_))
        || (x11::desktop_session()
            && options.x11_selector.is_some()
            && !future::block_on(portal_modes())
                .unwrap_or_default()
                .supports(
                    request.source,
                    options.region_selector.is_some(),
                    options.include_cursor,
                ));
    if request.seconds.is_some() {
        diagnostics::begin(if native {
            "X11"
        } else {
            "Wayland portal and PipeWire"
        });
    }
    if native {
        return x11_capture(request, path, audio, options);
    }
    future::block_on(portal_capture(request, path, audio, options))
}

fn x11_capture(
    request: Request,
    path: &Path,
    audio: Inputs,
    mut options: LinuxOptions<'_>,
) -> Result<CaptureOutcome> {
    ensure!(
        gst::ElementFactory::find("ximagesrc").is_some(),
        "Native X11 capture needs the GStreamer ximagesrc plugin"
    );
    let desktop = x11::Desktop::connect()?;
    let control = options.control.as_ref();
    let target = match request.source {
        Source::XWindow(id) => {
            ensure!(id != 0, "Expected a specific X11 window");
            desktop.window(id)?
        }
        source => desktop.choose(
            source,
            options
                .x11_selector
                .take()
                .context("Open the X11 source picker")?,
            control,
        )?,
    };
    let fps = request
        .seconds
        .map_or(30, |_| options.recording.frame_rate.fps());
    let source = target.pipeline(options.include_cursor, fps);
    let revoked = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let (done, watch) = std::sync::mpsc::channel::<()>();
        let monitored = &revoked;
        scope.spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                watch.recv_timeout(Duration::from_millis(150))
            {
                if !desktop.available(&target) {
                    monitored.store(true, Ordering::Release);
                    break;
                }
            }
        });
        let result = (|| {
            let areas = pick_areas(
                request,
                &source,
                path,
                AreaPicker {
                    prompt: options.region_selector.take(),
                    prior: options
                        .previous
                        .as_ref()
                        .and_then(|previous| previous.region),
                    privacy: options.recording.privacy_mask,
                },
                &revoked,
                control,
            )?;
            let crop = areas.crop;
            let recording = request
                .seconds
                .map(|_| {
                    if let Some(control) = control {
                        control.set_phase(Phase::CheckingEncoder);
                    }
                    let size = match crop.or(areas.mask) {
                        Some(area) => area.frame,
                        None => source_size(&source, &revoked, control)?,
                    };
                    RecordingPlan::prepare(
                        request,
                        &options.recording,
                        size,
                        crop,
                        control,
                        &revoked,
                    )
                })
                .transpose()?;
            let outcome = run(
                request,
                path,
                VideoInput {
                    source: &source,
                    crop,
                    mask: areas.mask,
                    recording: recording.as_ref(),
                },
                &revoked,
                &audio,
                control,
            )?;
            if let Some(previous) = options.previous.as_mut()
                && crop.is_some()
            {
                previous.region = crop;
            }
            Ok(outcome)
        })();
        drop(done);
        result
    })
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
            let source = move |fd| {
                format!(
                    "pipewiresrc name=source fd={fd} path={node} keepalive-time=250 max-buffers=16"
                )
            };
            let capture = async {
                let control = control.clone();
                let probe_control = control.clone();
                let probe_revoked = worker_revoked.clone();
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
                let preview = path.to_owned();
                let (areas, plan) = blocking::unblock(move || {
                    let mut areas = Areas::default();
                    let mut size = None;
                    if let Some(remote) = probe {
                        let input = source(remote.as_raw_fd());
                        areas = pick_areas(
                            request,
                            &input,
                            &preview,
                            AreaPicker {
                                prompt,
                                prior: prior_region,
                                privacy: recording.privacy_mask,
                            },
                            &probe_revoked,
                            probe_control.as_ref(),
                        )?;
                        if request.seconds.is_some() {
                            size = Some(match areas.crop.or(areas.mask) {
                                Some(area) => area.frame,
                                None => {
                                    if let Some(control) = &probe_control {
                                        control.set_phase(Phase::CheckingEncoder);
                                    }
                                    source_size(&input, &probe_revoked, probe_control.as_ref())
                                        .context("Check the selected source dimensions")?
                                }
                            });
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
                                areas.crop,
                                probe_control.as_ref(),
                                &probe_revoked,
                            )
                        })
                        .transpose()?;
                    Ok::<_, anyhow::Error>((areas, plan))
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
                            crop: areas.crop,
                            mask: areas.mask,
                            recording: plan.as_ref(),
                        },
                        &worker_revoked,
                        &audio,
                        control.as_ref(),
                    )
                    .map(|outcome| (outcome, areas.crop))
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
        control: Option<&SessionControl>,
        revoked: &AtomicBool,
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
        ensure!(
            settings.container.supports(settings.codec),
            "WebM recording requires AV1"
        );
        let target = settings.target(visible.width, visible.height);
        let mut resize = settings.resolution != Resolution::Source;
        let (encoder, encoded) = match recording::prepare(settings, target, request.force_copy) {
            Ok(plan) => plan,
            Err(hardware_error) => {
                let Some(control) = control.filter(|_| {
                    settings.allow_software_fallback && settings.encoder != EncoderChoice::Software
                }) else {
                    return Err(hardware_error);
                };
                let fallback = settings.software_fallback(visible.width, visible.height);
                let target = fallback.target(visible.width, visible.height);
                let (encoder, encoded) = recording::prepare(&fallback, target, request.force_copy)
                    .with_context(|| {
                        format!("Hardware encoding is unavailable. {hardware_error:#}")
                    })?;
                control.confirm_software(
                    format!(
                        "Higher CPU use · {} · {}×{} · {} fps · {}",
                        fallback.codec.label(),
                        encoded.width,
                        encoded.height,
                        encoded.fps,
                        settings.container.label(),
                    ),
                    revoked,
                )?;
                resize = fallback.resolution != Resolution::Source;
                (encoder, encoded)
            }
        };
        Ok(Self {
            encoder,
            source,
            encoded,
            visible,
            resize,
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

#[derive(Default)]
struct Areas {
    crop: Option<ApprovedRegion>,
    mask: Option<ApprovedRegion>,
}

struct AreaPicker {
    prompt: Option<async_channel::Sender<crate::RegionPrompt>>,
    prior: Option<ApprovedRegion>,
    privacy: bool,
}

fn pick_areas(
    request: Request,
    source: &str,
    path: &Path,
    picker: AreaPicker,
    revoked: &AtomicBool,
    control: Option<&SessionControl>,
) -> Result<Areas> {
    let privacy = request.seconds.is_some() && picker.privacy;
    let Some(prompt) = picker.prompt else {
        ensure!(
            !privacy,
            "Select a privacy mask before starting the recording"
        );
        return Ok(Areas::default());
    };
    // The preview remains private and ephemeral for both sequential choices.
    let preview = path.with_file_name("region-preview.png");
    run(
        Request {
            source: Source::Display,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        },
        &preview,
        VideoInput {
            source,
            crop: None,
            mask: None,
            recording: None,
        },
        revoked,
        &Inputs::default(),
        None,
    )
    .context("Read the selected source preview")?;
    let pick = (|| {
        let crop = (request.source == Source::Region)
            .then(|| {
                region_picker::ask(
                    &preview,
                    prompt.clone(),
                    picker.prior,
                    false,
                    revoked,
                    control,
                )
            })
            .transpose()?;
        let mask = privacy
            .then(|| region_picker::ask(&preview, prompt, None, true, revoked, control))
            .transpose()?;
        Ok(Areas { crop, mask })
    })();
    std::fs::remove_file(&preview)?;
    pick
}

struct VideoInput<'a> {
    source: &'a str,
    crop: Option<ApprovedRegion>,
    mask: Option<ApprovedRegion>,
    recording: Option<&'a RecordingPlan>,
}

#[derive(Default)]
struct Stats {
    input: u64,
    output: u64,
    copies: u64,
    staged: u64,
    first: Option<gst::ClockTime>,
    last: Option<gst::ClockTime>,
}

const MAX_VIDEO_LAG: gst::ClockTime = gst::ClockTime::from_mseconds(300);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Transfer {
    DmaBuf,
    Upload,
    System,
    ExplicitCopy,
}

impl Transfer {
    fn detect(caps: &gst::CapsRef, encoder: &Encoder, force_copy: bool) -> Self {
        if force_copy {
            Self::ExplicitCopy
        } else if encoder.gpu.is_none() {
            Self::System
        } else if caps
            .features(0)
            .is_some_and(|features| features.contains("memory:DMABuf"))
        {
            Self::DmaBuf
        } else {
            Self::Upload
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::DmaBuf => "DMA-BUF to VA-API",
            Self::Upload => "System memory to VA-API upload",
            Self::System => "System memory to software",
            Self::ExplicitCopy => "Forced system memory copy",
        }
    }
}

struct Overload {
    sampled_at: Instant,
    last_drops: u64,
    last_frames: u64,
    consecutive: u8,
    warning: bool,
}

impl Overload {
    fn new(start: Instant) -> Self {
        Self {
            sampled_at: start,
            last_drops: 0,
            last_frames: 0,
            consecutive: 0,
            warning: false,
        }
    }

    fn sample(&mut self, now: Instant, drops: u64, frames: u64, fps: u32) -> Option<bool> {
        let elapsed = now.duration_since(self.sampled_at);
        if elapsed < Duration::from_secs(1) {
            return None;
        }
        let expected = f64::from(fps) * elapsed.as_secs_f64();
        let overloaded = drops.saturating_sub(self.last_drops) as f64 >= expected * 0.1
            || (frames.saturating_sub(self.last_frames) as f64) < expected * 0.75;
        self.sampled_at = now;
        self.last_drops = drops;
        self.last_frames = frames;
        if overloaded == self.warning {
            self.consecutive = 0;
        } else {
            self.consecutive += 1;
            if self.consecutive == 2 {
                self.warning = overloaded;
                self.consecutive = 0;
                return Some(overloaded);
            }
        }
        None
    }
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
    microphone: Option<Microphone>,
    playback: Option<String>,
    tracks: TrackLayout,
    gain_db: i32,
    muted: bool,
}

impl Inputs {
    fn resolve(request: Request, devices: AudioDevices) -> Result<Self> {
        if request.seconds.is_none() || request.audio == Audio::Off {
            return Ok(Self::default());
        }
        let microphone = matches!(request.audio, Audio::Microphone | Audio::Both)
            .then(|| Microphone::new(devices.microphone));
        let playback = matches!(request.audio, Audio::System | Audio::Both)
            .then(|| {
                let audio = AudioInventory::query()?;
                audio
                    .monitor(devices.playback.as_deref())
                    .map(str::to_owned)
            })
            .transpose()?;
        Ok(Self {
            microphone,
            playback,
            tracks: devices.tracks,
            gain_db: devices.microphone_gain_db,
            muted: devices.microphone_muted,
        })
    }

    fn mixes(&self) -> bool {
        self.tracks == TrackLayout::Mix && self.microphone.is_some() && self.playback.is_some()
    }

    fn titles(&self) -> &[&'static str] {
        match (self.microphone.is_some(), self.playback.is_some()) {
            (true, true) if self.mixes() => &["Mix"],
            (true, true) => &["Microphone", "Playback"],
            (true, false) => &["Microphone"],
            (false, true) => &["Playback"],
            (false, false) => &[],
        }
    }

    fn track_count(&self) -> usize {
        self.titles().len()
    }

    fn recording_chain(&self, description: &mut String) {
        const QUEUE: &str =
            "queue max-size-buffers=256 max-size-bytes=4194304 max-size-time=2000000000";
        let encode = |index| {
            format!(
                " identity name=audio_clock_{index} ! opusenc ! taginject name=audio_title_{index} ! {QUEUE} ! mux.audio_{index}"
            )
        };
        let mixing = self.mixes();
        if mixing {
            description
                .push_str(" audiomixer name=audio_mix start-time-selection=first ! audioconvert !");
            description.push_str(&encode(0));
        }
        if let Some(microphone) = &self.microphone {
            description.push_str(&format!(
                " interaudiosrc channel={} buffer-time=100000000 latency-time=40000000 period-time=10000000 ! audio/x-raw,format=S16LE,rate=48000,channels=1,layout=interleaved ! {QUEUE} name=mic_ingest ! audioconvert ! volume name=mic_gain !",
                microphone.channel
            ));
            if mixing {
                description
                    .push_str(" audio/x-raw,format=F32LE,rate=48000,channels=2 ! audio_mix.");
            } else {
                description.push_str(&encode(0));
            }
        }
        if self.playback.is_some() {
            description.push_str(&format!(
                " pulsesrc name=playback ! {QUEUE} name=playback_ingest ! audioconvert ! audioresample ! audio/x-raw,rate=48000,channels=2 ! volume name=playback_gain !"
            ));
            if mixing {
                description.push_str(" audio/x-raw,format=F32LE ! audio_mix.");
            } else {
                description.push_str(&encode(usize::from(self.microphone.is_some())));
            }
        }
    }
}

struct Microphone {
    target: Option<String>,
    channel: String,
}

impl Microphone {
    fn new(target: Option<String>) -> Self {
        static IDS: AtomicU64 = AtomicU64::new(0);
        let channel = format!("snapctl-mic-{}", IDS.fetch_add(1, Ordering::Relaxed));
        Self { target, channel }
    }

    fn start(&self, control: Option<SessionControl>) -> MicrophoneWorker {
        let stop = Arc::new(AtomicBool::new(false));
        let done = stop.clone();
        let mut target = self.target.clone();
        let channel = self.channel.clone();
        let thread = std::thread::spawn(move || {
            let mut active: Option<MicrophoneStream> = None;
            let mut available = true;
            let started = Instant::now();
            let mut next_attempt = Instant::now();
            while !done.load(Ordering::Acquire) {
                if let Some(next) = control.as_ref().and_then(SessionControl::microphone_device)
                    && next != target
                {
                    target = next;
                    active = None;
                    next_attempt = Instant::now();
                }
                if active.as_ref().is_some_and(MicrophoneStream::failed) {
                    active = None;
                    next_attempt = Instant::now();
                }
                if active.is_none() && Instant::now() >= next_attempt {
                    active = AudioInventory::query()
                        .and_then(|inventory| {
                            MicrophoneStream::open(
                                &channel,
                                inventory.microphone(target.as_deref())?,
                            )
                        })
                        .ok();
                    next_attempt = Instant::now() + Duration::from_millis(500);
                }
                let connected = active.as_ref().is_some_and(MicrophoneStream::ready);
                if available != connected
                    && (connected || started.elapsed() >= Duration::from_millis(250))
                {
                    available = connected;
                    if let Some(control) = &control {
                        control.set_microphone_unavailable(!available);
                    }
                    if !available {
                        eprintln!(
                            "Microphone unavailable. Recording silence on the microphone input."
                        );
                    }
                }
                std::thread::sleep(Duration::from_millis(75));
            }
        });
        MicrophoneWorker {
            stop,
            thread: Some(thread),
        }
    }
}

struct MicrophoneWorker {
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Drop for MicrophoneWorker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct MicrophoneStream {
    pipeline: Pipeline,
    route: Arc<std::sync::atomic::AtomicU8>,
    opened: Instant,
}

impl MicrophoneStream {
    fn open(channel: &str, target: &str) -> Result<Self> {
        let pipeline = Pipeline(
            gst::parse::launch(&format!(
                "pulsesrc name=input latency-time=10000 ! audioconvert ! audioresample ! audio/x-raw,format=S16LE,rate=48000,channels=1 ! interaudiosink channel={channel} sync=false async=false"
            ))?.downcast::<gst::Pipeline>().map_err(|_| anyhow::anyhow!("Invalid microphone pipeline"))?,
        );
        let source = pipeline
            .0
            .by_name("input")
            .context("No microphone source")?;
        source.set_property("device", target);
        source.set_property(
            "stream-properties",
            gst::Structure::builder("props")
                .field("node.dont-reconnect", "true")
                .field("node.dont-fallback", "true")
                .field("node.dont-move", "true")
                .field("node.follow-default-target", "false")
                .build(),
        );
        let route = Arc::new(std::sync::atomic::AtomicU8::new(0));
        let target = target.to_owned();
        let verify = move |source: &gst::Element| {
            source
                .property::<Option<String>>("current-device")
                .as_deref()
                == Some(target.as_str())
        };
        let notified = route.clone();
        let verify_change = verify.clone();
        source.connect_notify(Some("current-device"), move |source, _| {
            if notified.load(Ordering::Acquire) == 1 && !verify_change(source) {
                notified.store(2, Ordering::Release);
            }
        });
        let verified = route.clone();
        source
            .static_pad("src")
            .context("No microphone source pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
                let mut state = verified.load(Ordering::Acquire);
                if state == 0
                    && let Some(source) = pad.parent_element()
                {
                    state = if verify(&source) { 1 } else { 2 };
                    verified.store(state, Ordering::Release);
                }
                if state == 1 {
                    gst::PadProbeReturn::Ok
                } else {
                    gst::PadProbeReturn::Drop
                }
            });
        pipeline.0.set_state(gst::State::Playing)?;
        Ok(Self {
            pipeline,
            route,
            opened: Instant::now(),
        })
    }

    fn ready(&self) -> bool {
        self.route.load(Ordering::Acquire) == 1
    }

    fn failed(&self) -> bool {
        self.route.load(Ordering::Acquire) == 2
            || (!self.ready() && self.opened.elapsed() > Duration::from_secs(3))
            || self.pipeline.0.bus().is_some_and(|bus| {
                bus.pop_filtered(&[gst::MessageType::Error, gst::MessageType::Eos])
                    .is_some()
            })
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
    run_configured(req, path, video, revoked, audio, control, |_| Ok(()))
}

fn run_configured(
    req: Request,
    path: &Path,
    video: VideoInput<'_>,
    revoked: &AtomicBool,
    audio: &Inputs,
    control: Option<&SessionControl>,
    configure: impl FnOnce(&gst::Pipeline) -> Result<()>,
) -> Result<CaptureOutcome> {
    let VideoInput {
        source,
        crop,
        mask,
        recording,
    } = video;
    let center_crop = req.source == Source::Region && crop.is_none();
    let mut description = format!(
        "{source} ! queue name=video_ingest max-size-buffers=4 max-size-bytes=0 max-size-time=0 leaky=downstream ! "
    );
    if mask.is_some() {
        description
            .push_str("videoconvert ! video/x-raw,format=BGRA ! identity name=privacy_mask ! ");
    }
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
            "videorate name=cadence skip-to-first=true max-duplication-time=500000000 ! video/x-raw(ANY),framerate={}/1 ! {chain} ! queue max-size-buffers=120 max-size-bytes=16777216 max-size-time=1000000000 ! mux.video {}",
            plan.encoded.fps, Segments::SINK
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
    let element = |name: &str| {
        pipe.by_name(name)
            .with_context(|| format!("pipeline missing {name}"))
    };
    for (index, title) in audio.titles().iter().enumerate() {
        element(&format!("audio_title_{index}"))?
            .set_property("tags", format!(r#"title=(string)"{title}""#));
    }
    let mut segments = if recording.is_some() {
        Some(Segments::new(path, &element("mux")?, audio.track_count())?)
    } else {
        element("file")?.set_property(
            "location",
            path.to_str()
                .context("GStreamer needs a UTF-8 destination")?,
        );
        None
    };
    // Keep headroom when two inputs are mixed at unity gain.
    let headroom = if audio.mixes() { 0.5 } else { 1.0 };
    let mic_gain = if audio.microphone.is_some() {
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
    let privacy_locked = Arc::new(AtomicBool::new(false));
    if let Some(mask) = mask {
        crate::privacy::install(&src, &element("privacy_mask")?, mask, &privacy_locked);
    }
    let timeline = Arc::new(Mutex::new(PauseTimeline::default()));
    let video_timeline = Arc::clone(&timeline);
    let gate = Arc::new(AtomicBool::new(false));
    let video_gate = Arc::clone(&gate);
    let blocked_video = Arc::clone(&privacy_locked);
    src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if video_gate.load(Ordering::Acquire) || blocked_video.load(Ordering::Acquire) {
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
    for index in 0..audio.track_count() {
        let pad = element(&format!("audio_clock_{index}"))?
            .static_pad("src")
            .context("No audio clock output")?;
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
        diagnostics::codec(
            plan.encoder
                .gpu
                .as_ref()
                .map(|adapter| adapter.name.as_str()),
            &plan.encoder.factory_name(),
            plan.encoded.width,
            plan.encoded.height,
            plan.encoded.fps,
        );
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
        let counters = stats.clone();
        let hardware = plan.encoder.gpu.is_some();
        enc.static_pad("sink")
            .context("No encoder input pad")?
            .add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
                if req.force_copy
                    && let Some(buffer) = info.buffer_mut()
                {
                    let Ok(copy) = buffer.copy_deep() else {
                        return gst::PadProbeReturn::Drop;
                    };
                    *buffer = copy;
                    counters.lock().unwrap().copies += 1;
                }
                // VA accepts native surfaces and DMA-BUF imports without a
                // system-memory upload at this boundary.
                if hardware
                    && pad.current_caps().is_some_and(|caps| {
                        caps.features(0).is_some_and(|features| {
                            !features.contains("memory:VAMemory")
                                && !features.contains("memory:DMABuf")
                        })
                    })
                {
                    counters.lock().unwrap().staged += 1;
                }
                gst::PadProbeReturn::Ok
            });
        let output = stats.clone();
        enc.static_pad("src")
            .unwrap()
            .add_probe(gst::PadProbeType::BUFFER, move |_, _| {
                output.lock().unwrap().output += 1;
                gst::PadProbeReturn::Ok
            });
    }
    let mut path_transfer = None;
    let queue_drops = Arc::new(AtomicU64::new(0));
    let late_frames = Arc::new(AtomicU64::new(0));
    let mut converter_sink = None;
    let mut cadence = None;
    if recording.is_some() {
        cadence = Some(element("cadence")?);
        let queue_overruns = queue_drops.clone();
        element("video_ingest")?.connect("overrun", false, move |_| {
            queue_overruns.fetch_add(1, Ordering::Relaxed);
            None
        });
        let converter = element("video_convert")?;
        let sink = converter.static_pad("sink").context("No converter sink")?;
        let late_frames = late_frames.clone();
        let video_timeline = timeline.clone();
        let counters = stats.clone();
        let uploads_in_converter =
            recording.is_some_and(|plan| plan.encoder.gpu.is_some()) && !req.force_copy;
        sink.add_probe(gst::PadProbeType::BUFFER, move |pad, info| {
            let pts = info.buffer().and_then(|buffer| buffer.pts());
            let now = pad
                .parent_element()
                .and_then(|element| element.current_running_time());
            if let (Some(pts), Some(now)) = (pts, now)
                && now.saturating_sub(pts + video_timeline.lock().unwrap().skipped) > MAX_VIDEO_LAG
            {
                late_frames.fetch_add(1, Ordering::Relaxed);
                return gst::PadProbeReturn::Drop;
            }
            if uploads_in_converter
                && pad.current_caps().is_some_and(|caps| {
                    caps.features(0)
                        .is_some_and(|features| features.contains("memory:SystemMemory"))
                })
            {
                counters.lock().unwrap().staged += 1;
            }
            gst::PadProbeReturn::Ok
        });
        converter_sink = Some(sink);
    }
    configure(pipe)?;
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
    let _microphone = audio
        .microphone
        .as_ref()
        .map(|mic| mic.start(control.cloned()));
    let start = Instant::now();
    let mut first_frame = None;
    let mut overload = Overload::new(start);
    let mut stopping = None;
    let mut paused = false;
    let mut mask_paused = false;
    let mut source_ended = false;
    let mut safety_stop = None;
    let mut storage = crate::storage::Watch::new(path)?;
    loop {
        let mut lost = revoked.load(Ordering::Acquire);
        if !mask_paused && privacy_locked.load(Ordering::Acquire) {
            ensure!(
                first_frame.is_some() && control.is_some(),
                "The privacy mask no longer matches the selected source"
            );
            mask_paused = true;
            paused = true;
            gate.store(true, Ordering::Release);
            if let Some(control) = control {
                control.lock_privacy();
            }
        }
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            if let Some(segments) = &mut segments {
                segments.observe(&msg)?;
            }
            match msg.view() {
                gst::MessageView::Eos(_) => {
                    source_ended |= req.seconds.is_some() && stopping.is_none();
                    break;
                }
                gst::MessageView::Error(e) if e.src().is_some_and(|src| src.name() == "source") => {
                    lost = true;
                }
                gst::MessageView::Error(error) => {
                    let name = error.src().map(|src| src.name()).unwrap_or_default();
                    let reason = format!("{name}: {}", error.error());
                    if let Some(segments) = &mut segments {
                        while let Some(message) = bus.pop() {
                            segments.observe(&message)?;
                        }
                        let offer_compatible =
                            matches!(name.as_str(), "encoder" | "video_convert" | "video_parse");
                        if offer_compatible {
                            diagnostics::finish(ResultKind::Encoder);
                        }
                        return Err(segments.interrupted(reason, offer_compatible).into());
                    }
                    bail!("{reason}");
                }
                _ => (),
            }
        }
        if first_frame.is_none() && stats.lock().unwrap().input > 0 {
            first_frame = Some(Instant::now());
            if let Some(control) = control {
                control.set_phase(Phase::Recording);
            }
            if let Some(caps) = src.current_caps() {
                if recording.is_some()
                    && let Some(structure) = caps.structure(0)
                    && let Ok(format) = structure.get::<String>("format")
                {
                    diagnostics::format(&format);
                }
                println!("source_caps={caps}");
            }
        }
        if let (Some(plan), Some(cadence)) = (recording, &cadence)
            && first_frame.is_some()
            && !paused
        {
            if let Some(caps) = converter_sink.as_ref().and_then(gst::Pad::current_caps) {
                let transfer = Transfer::detect(&caps, &plan.encoder, req.force_copy);
                if path_transfer != Some(transfer) {
                    path_transfer = Some(transfer);
                    println!("video_transfer={}", transfer.label());
                    diagnostics::transfer(transfer.label());
                    if let Some(control) = control {
                        control.set_transfer(transfer.label());
                    }
                }
            }
            let drops = queue_drops.load(Ordering::Relaxed) + late_frames.load(Ordering::Relaxed);
            let now = Instant::now();
            if now.duration_since(overload.sampled_at) >= Duration::from_secs(1)
                && let Some(warning) =
                    overload.sample(now, drops, cadence.property::<u64>("out"), plan.encoded.fps)
            {
                if let Some(control) = control {
                    control.set_overloaded(warning);
                }
                println!("sustained_video_overload={warning} dropped={drops}");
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
            if end.elapsed() >= Duration::from_secs(10) {
                let reason = "Timed out finalizing the recording";
                if let Some(segments) = &segments {
                    return Err(segments.interrupted(reason.into(), true).into());
                }
                bail!("{reason}");
            }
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
            let wants_pause = mask_paused || control.wants_pause();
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
                    if let Some(cadence) = &cadence {
                        overload = Overload::new(Instant::now());
                        overload.last_drops = queue_drops.load(Ordering::Relaxed)
                            + late_frames.load(Ordering::Relaxed);
                        overload.last_frames = cadence.property::<u64>("out");
                        control.set_overloaded(false);
                    }
                    control.set_phase(Phase::Recording);
                }
            }
        }
        if first_frame.is_some()
            && let Some(watcher) = &mut storage
            && let Some(reason) = watcher.check()
        {
            safety_stop = Some(reason);
            eprintln!("Stopping the recording safely. {reason}");
            if let Some(control) = control {
                control.set_storage_warning(reason);
            }
        }
        let time_limit = limit
            .zip(first_frame)
            .is_some_and(|(seconds, first)| first.elapsed() >= Duration::from_secs(seconds.into()));
        if control.is_some_and(SessionControl::stopped) || time_limit || safety_stop.is_some() {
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
        let cadence = cadence.context("No video cadence element")?;
        let overruns = queue_drops.load(Ordering::Relaxed);
        let late = late_frames.load(Ordering::Relaxed);
        diagnostics::counts(s.output, overruns + late, s.copies);
        if mask_paused {
            diagnostics::finish(ResultKind::Privacy);
        }
        println!(
            "frames={} drops={} queue_drops={overruns} late_frames={late} rate_drops={} duplicates={} staged_frames={} explicit_copies={} first_pts={:?} last_pts={:?} elapsed_s={:.3}",
            s.output,
            overruns + late,
            cadence.property::<u64>("drop"),
            cadence.property::<u64>("duplicate"),
            s.staged,
            s.copies,
            s.first,
            s.last,
            start.elapsed().as_secs_f64()
        );
    }
    drop(s);
    drop(guard);
    if let Some(segments) = segments {
        if storage.is_some()
            && let Some(directory) = path.parent()
        {
            crate::storage::release(directory);
        }
        segments.finish(path, audio.track_count())?;
    }
    Ok(if let Some(reason) = safety_stop {
        CaptureOutcome::SafelyStopped(reason)
    } else if source_ended {
        CaptureOutcome::SourceEnded
    } else {
        CaptureOutcome::Complete
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sustained_overload_requires_consecutive_samples_and_recovers() {
        let start = Instant::now();
        let mut overload = Overload::new(start);
        let mut sample = |seconds, drops, frames| {
            overload.sample(start + Duration::from_secs(seconds), drops, frames, 60)
        };
        assert_eq!(sample(1, 6, 60), None);
        assert_eq!(sample(2, 6, 120), None);
        assert_eq!(sample(3, 12, 180), None);
        assert_eq!(sample(4, 18, 240), Some(true));
        assert_eq!(sample(5, 18, 300), None);
        assert_eq!(sample(6, 18, 360), Some(false));
        assert_eq!(sample(7, 18, 375), None);
        assert_eq!(sample(8, 18, 391), Some(true));
    }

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
    fn encoder_error_publishes_closed_segments() -> Result<()> {
        use crate::RecordingInterrupted;

        gst::init()?;
        if gst::ElementFactory::find("x264enc").is_none() {
            return Ok(());
        }
        let dir = tempfile::tempdir()?;
        let output = dir.path().join("generated.mkv");
        let request = Request {
            source: Source::Window,
            seconds: Some(10),
            audio: Audio::Off,
            force_copy: false,
        };
        let settings = recording::Settings {
            encoder: EncoderChoice::Software,
            ..Default::default()
        };
        let revoked = AtomicBool::new(false);
        let plan = RecordingPlan::prepare(
            request,
            &settings,
            FrameSize {
                width: 320,
                height: 180,
            },
            None,
            None,
            &revoked,
        )?;
        let result = request.publish(&output, |stage| {
            run_configured(
                request, stage,
                VideoInput {
                    source: "videotestsrc is-live=true name=source ! video/x-raw,width=320,height=180,framerate=30/1",
                    crop: None,
                    mask: None,
                    recording: Some(&plan),
                },
                &revoked, &Inputs::default(), None,
                |pipeline| {
                    let count = AtomicU64::new(0);
                    pipeline.by_name("encoder").context("No test encoder")?
                        .static_pad("src").context("No test encoder output")?
                        .add_probe(gst::PadProbeType::BUFFER, move |pad, _| {
                            if count.fetch_add(1, Ordering::Relaxed) == 135 {
                                let encoder = pad.parent_element().expect("encoder source pad");
                                gst::element_error!(encoder, gst::StreamError::Encode, ("Generated encoder failure"));
                            }
                            gst::PadProbeReturn::Ok
                        });
                    Ok(())
                },
            )
        });
        let failure = result
            .expect_err("the injected encoder error must surface")
            .downcast::<RecordingInterrupted>()?;
        assert!(failure.offer_compatible);
        assert_eq!(failure.fragment_count, 1);
        assert!(!output.exists());
        let recovery = failure
            .recovered
            .context("No published recovery directory")?;
        assert_eq!(std::fs::read_dir(&recovery)?.count(), 1);
        let saved = recovery.join("part-00001.mkv");
        assert!(std::fs::read(&saved)?.starts_with(b"\x1a\x45\xdf\xa3"));
        let pipeline = Pipeline(
            gst::parse::launch("filesrc name=input ! matroskademux ! h264parse ! fakesink")?
                .downcast::<gst::Pipeline>()
                .unwrap(),
        );
        pipeline
            .0
            .by_name("input")
            .unwrap()
            .set_property("location", saved.to_str().unwrap());
        pipeline.0.set_state(gst::State::Playing)?;
        let message = pipeline
            .0
            .bus()
            .unwrap()
            .timed_pop_filtered(
                gst::ClockTime::from_seconds(4),
                &[gst::MessageType::Eos, gst::MessageType::Error],
            )
            .context("Recovered Matroska did not reach end of stream")?;
        assert_eq!(message.type_(), gst::MessageType::Eos);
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
                mask: None,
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
                        mask: None,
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
