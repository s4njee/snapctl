use crate::{Audio, Request, Source};
use anyhow::{Context, Result, bail, ensure};
use ashpd::desktop::screencast::{Screencast, SelectSourcesOptions, SourceType};
use gst::prelude::*;
use std::{
    os::fd::AsRawFd,
    path::Path,
    sync::{Arc, Mutex},
    time::{Duration, Instant},
};

pub fn capture(request: Request, path: &Path) -> Result<()> {
    gst::init()?;
    if let Source::XWindow(id) = request.source {
        ensure!(id != 0, "expected a specific X11 window");
        return run(
            request,
            path,
            &format!(
                "ximagesrc xid={id} show-pointer=false use-damage=false name=source ! video/x-raw,framerate=30/1"
            ),
        );
    }
    futures_lite::future::block_on(async {
        let portal = Screencast::new().await?;
        let session = portal.create_session(Default::default()).await?;
        let result = async {
            let kind = if request.source == Source::Window {
                SourceType::Window
            } else {
                SourceType::Monitor
            };
            let options = SelectSourcesOptions::default()
                .set_sources(Some(kind.into()))
                .set_multiple(false);
            portal.select_sources(&session, options).await?.response()?;
            let response = portal
                .start(&session, None, Default::default())
                .await?
                .response()?;
            let stream = response.streams().first().context("No source selected")?;
            let remote = portal
                .open_pipe_wire_remote(&session, Default::default())
                .await?;
            // Keep both the restricted remote and its portal grant alive through EOS.
            let src = format!(
                "pipewiresrc name=source fd={} path={} keepalive-time=250",
                remote.as_raw_fd(),
                stream.pipe_wire_node_id()
            );
            run(request, path, &src)
        }
        .await;
        let _ = session.close().await;
        result
    })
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

fn run(req: Request, path: &Path, source: &str) -> Result<()> {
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
        if req.audio != Audio::Off {
            description.push_str(" pulsesrc name=audio ! queue ! audioconvert ! audioresample ! audio/x-raw,rate=48000 ! opusenc ! queue ! mux.");
        }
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
    if req.seconds.is_some() && req.audio == Audio::System {
        let sink = std::process::Command::new("pactl")
            .arg("get-default-sink")
            .output()?;
        ensure!(sink.status.success(), "No default playback device");
        let sink = std::str::from_utf8(&sink.stdout)?.trim();
        ensure!(!sink.is_empty(), "Missing playback device name");
        element("audio")?.set_property("device", format!("{sink}.monitor"));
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
    let input = stats.clone();
    let src = element("source")?.static_pad("src").unwrap();
    src.add_probe(gst::PadProbeType::BUFFER, move |_, info| {
        if let Some(buffer) = info.buffer() {
            let mut s = input.lock().unwrap();
            if let (Some(seconds), Some(first), Some(pts)) = (req.seconds, s.first, buffer.pts())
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
    pipe.set_state(gst::State::Playing)?;
    let start = Instant::now();
    let mut first_frame = None;
    let mut stopping = None;
    loop {
        if let Some(msg) = bus.timed_pop(gst::ClockTime::from_mseconds(25)) {
            match msg.view() {
                gst::MessageView::Eos(_) => break,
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
        } else if let (Some(seconds), Some(first)) = (req.seconds, first_frame) {
            if first.elapsed() >= Duration::from_secs(seconds.into()) {
                ensure!(
                    pipe.send_event(gst::event::Eos::new()),
                    "could not finalize capture"
                );
                stopping = Some(Instant::now());
            }
        } else {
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
        )?;
        let png = std::fs::read(path)?;
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&png[16..20], &160_u32.to_be_bytes());
        assert_eq!(&png[20..24], &90_u32.to_be_bytes());
        Ok(())
    }
}
