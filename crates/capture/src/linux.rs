use crate::{
    Audio, Request, Source,
    audio::{AudioDevices, AudioInventory, gain_multiplier},
    session_control::{CaptureCancelled, Phase, SessionControl},
};
use anyhow::{Context, Result, bail, ensure};
use ashpd::desktop::{
    PersistMode, ResponseError,
    screencast::{Screencast, SelectSourcesOptions, SourceType},
};
use futures_lite::{StreamExt, future};
use gst::prelude::*;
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
    grant: Option<(Source, String)>,
}

impl PreviousSource {
    pub fn forget(&mut self) {
        self.grant = None;
    }
}

pub fn capture(
    request: Request,
    path: &Path,
    previous: Option<&mut PreviousSource>,
    devices: AudioDevices,
    control: Option<SessionControl>,
) -> Result<()> {
    gst::init()?;
    let audio = Inputs::resolve(request, devices)?;
    if let Source::XWindow(id) = request.source {
        ensure!(id != 0, "expected a specific X11 window");
        return run(
            request,
            path,
            &format!(
                "ximagesrc xid={id} show-pointer=false use-damage=false name=source ! video/x-raw,framerate=30/1"
            ),
            &AtomicBool::new(false),
            &audio,
            control.as_ref(),
        );
    }
    future::block_on(portal_capture(request, path, previous, audio, control))
}

async fn portal_capture(
    request: Request,
    path: &Path,
    mut previous: Option<&mut PreviousSource>,
    audio: Inputs,
    control: Option<SessionControl>,
) -> Result<()> {
    let portal = Screencast::new()
        .await
        .context("Open the desktop screen-sharing service")?;
    let kind = if request.source == Source::Window {
        SourceType::Window
    } else {
        SourceType::Monitor
    };
    ensure!(
        portal.available_source_types().await?.contains(kind),
        "This desktop picker does not offer {kind:?} capture"
    );
    let remember = portal.version() >= 4 && previous.is_some();
    // Restore tokens are single-use. Retain a grant only for the source type that created it.
    let mut token = previous
        .as_mut()
        .and_then(|previous| previous.grant.take())
        .filter(|(source, _)| *source == request.source)
        .map(|(_, token)| token);
    loop {
        let session = portal.create_session(Default::default()).await?;
        let mut options = SelectSourcesOptions::default()
            .set_sources(Some(kind.into()))
            .set_multiple(false);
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
                stream.source_type().is_none_or(|selected| selected == kind),
                "The picker returned a different source type"
            );
            let mut closed = session.receive_closed().await?;
            let remote = portal
                .open_pipe_wire_remote(&session, Default::default())
                .await?;
            let revoked = Arc::new(AtomicBool::new(false));
            let worker_revoked = Arc::clone(&revoked);
            let node = stream.pipe_wire_node_id();
            let path = path.to_owned();
            let capture = blocking::unblock(move || {
                // pipewiresrc duplicates the remote fd when it connects.
                let source = format!(
                    "pipewiresrc name=source fd={} path={node} keepalive-time=250",
                    remote.as_raw_fd()
                );
                run(
                    request,
                    &path,
                    &source,
                    &worker_revoked,
                    &audio,
                    control.as_ref(),
                )
            });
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
        if result.is_ok()
            && let Some(previous) = previous
        {
            previous.grant = response
                .restore_token()
                .map(|token| (request.source, token.to_owned()));
        }
        return result;
    }
}

fn encoder() -> Result<gst::ElementFactory> {
    gst::ElementFactory::factories_with_type(gst::ElementFactoryType::ENCODER, gst::Rank::NONE)
        .into_iter()
        .filter(|f| {
            f.name().starts_with("va")
                && f.name().ends_with("h264enc")
                && f.plugin_name().as_deref() == Some("va")
        })
        .max_by_key(|f| f.longname().contains("9070 XT"))
        .context("No VA-API H.264 encoder. Check Mesa and the GStreamer va plugin.")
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
        let mic = " pulsesrc name=microphone ! queue ! audioconvert ! audioresample ! audio/x-raw,rate=48000 ! volume name=mic_gain !";
        let playback = " pulsesrc name=playback ! queue ! audioconvert ! audioresample ! audio/x-raw,rate=48000 ! volume name=playback_gain !";
        let encode = " audioconvert ! opusenc ! queue ! mux.";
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

fn run(
    req: Request,
    path: &Path,
    source: &str,
    revoked: &AtomicBool,
    audio: &Inputs,
    control: Option<&SessionControl>,
) -> Result<()> {
    let region = req.source == Source::CenterRegion;
    let mut description = format!(
        "{source} ! queue max-size-buffers=4 max-size-bytes=0 max-size-time=0 leaky=downstream ! "
    );
    if region {
        description.push_str("videocrop name=crop ! ");
    }
    if req.seconds.is_some() {
        let factory = encoder()?;
        let name = factory.name();
        let convert = if req.force_copy {
            "videoconvert ! video/x-raw,format=NV12".to_owned()
        } else {
            format!(
                "{}postproc ! video/x-raw(memory:VAMemory),format=NV12",
                name.trim_end_matches("h264enc")
            )
        };
        description.push_str(&format!("{convert} ! {name} name=encoder bitrate=6000 ! h264parse ! queue ! matroskamux name=mux ! filesink name=file"));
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
    if let Some(device) = &audio.microphone {
        element("microphone")?.set_property("device", device);
        element("mic_gain")?.set_property("volume", headroom * gain_multiplier(audio.gain_db));
        element("mic_gain")?.set_property("mute", audio.muted);
    }
    if let Some(device) = &audio.playback {
        element("playback")?.set_property("device", device);
        element("playback_gain")?.set_property("volume", headroom);
    }
    if region {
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
    src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if let Some(buffer) = info.buffer() {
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
    if req.seconds.is_some() {
        let enc = element("encoder")?;
        let factory = enc.factory().unwrap();
        println!(
            "adapter={} device={} encoder={}",
            factory.longname(),
            enc.property::<String>("device-path"),
            factory.name()
        );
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
    pipe.set_state(gst::State::Playing)?;
    let start = Instant::now();
    let mut first_frame = None;
    let mut stopping = None;
    let mut paused = false;
    loop {
        ensure!(
            !revoked.load(Ordering::Acquire),
            "Screen sharing ended. Choose a source again."
        );
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
                gst::MessageView::Error(e) if e.src().is_some_and(|src| src.name() == "source") => {
                    return Err(e.error()).context(
                        "The selected source ended. Open the picker to choose a source again.",
                    );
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
            println!(
                "source_caps={}",
                src.current_caps().context("missing negotiated format")?
            );
        }
        if let Some(end) = stopping {
            ensure!(
                Instant::now().duration_since(end) < Duration::from_secs(10),
                "finalize timeout"
            );
            continue;
        }
        if let Some(control) = control {
            if control.stopped() && first_frame.is_none() {
                return Err(CaptureCancelled.into());
            }
            if first_frame.is_some() && !control.stopped() && paused != control.wants_pause() {
                paused = control.wants_pause();
                let (state, phase) = if paused {
                    (gst::State::Paused, Phase::Paused)
                } else {
                    (gst::State::Playing, Phase::Recording)
                };
                pipe.set_state(state)?;
                control.set_phase(phase);
            }
        }
        let time_limit = limit
            .zip(first_frame)
            .is_some_and(|(seconds, first)| first.elapsed() >= Duration::from_secs(seconds.into()));
        if control.is_some_and(SessionControl::stopped) || time_limit {
            if let Some(control) = control {
                control.set_phase(Phase::Finalizing);
            }
            if paused {
                pipe.set_state(gst::State::Playing)?;
            }
            ensure!(
                pipe.send_event(gst::event::Eos::new()),
                "could not finalize capture"
            );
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
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn screenshot_crops_the_approved_frame() -> Result<()> {
        gst::init()?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("test.png");
        let request = Request {
            source: Source::CenterRegion,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        };
        run(
            request,
            &path,
            "videotestsrc name=source num-buffers=1 ! video/x-raw,width=320,height=180",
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
    #[ignore = "requires selecting the generated window in a Wayland session"]
    fn stale_portal_token_prompts_for_a_window() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("fresh.png");
        let mut previous = PreviousSource {
            grant: Some((Source::Window, "deadline-expired-probe-token".into())),
        };
        Request {
            source: Source::Window,
            seconds: None,
            audio: Audio::Off,
            force_copy: false,
        }
        .capture_linux(&path, Some(&mut previous), AudioDevices::default(), None)?;
        assert!(std::fs::read(path)?.starts_with(b"\x89PNG\r\n\x1a\n"));
        Ok(())
    }
}
