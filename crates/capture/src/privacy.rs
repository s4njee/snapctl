use crate::region_picker::ApprovedRegion;
use gst::prelude::*;
use gst_video::prelude::*;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

pub(crate) fn install(
    source: &gst::Pad,
    mask: &gst::Element,
    area: ApprovedRegion,
    locked: &Arc<AtomicBool>,
) {
    let geometry = Arc::clone(locked);
    source.add_probe(gst::PadProbeType::EVENT_DOWNSTREAM, move |_, probe| {
        if let Some(gst::EventView::Caps(event)) = probe.event().map(|event| event.view()) {
            let compatible = event.caps().structure(0).is_some_and(|structure| {
                structure.get::<i32>("width").ok() == i32::try_from(area.frame.width).ok()
                    && structure.get::<i32>("height").ok() == i32::try_from(area.frame.height).ok()
            });
            if !compatible {
                geometry.store(true, Ordering::Release);
            }
            if geometry.load(Ordering::Acquire) {
                return gst::PadProbeReturn::Drop;
            }
        }
        gst::PadProbeReturn::Ok
    });
    let locked = Arc::clone(locked);
    mask.static_pad("src")
        .expect("privacy identity source pad")
        .add_probe(gst::PadProbeType::BUFFER, move |pad, probe| {
            if locked.load(Ordering::Acquire) {
                return gst::PadProbeReturn::Drop;
            }
            if let Some(buffer) = probe.buffer_mut()
                && let Some(caps) = pad.current_caps()
                && opaque(buffer.make_mut(), &caps, area)
            {
                gst::PadProbeReturn::Ok
            } else {
                locked.store(true, Ordering::Release);
                gst::PadProbeReturn::Drop
            }
        });
}

fn opaque(buffer: &mut gst::BufferRef, caps: &gst::CapsRef, area: ApprovedRegion) -> bool {
    let Ok(info) = gst_video::VideoInfo::from_caps(caps) else {
        return false;
    };
    if info.format() != gst_video::VideoFormat::Bgra
        || info.width() != area.frame.width
        || info.height() != area.frame.height
        || !area.rect.fits(area.frame)
    {
        return false;
    }
    let Ok(mut frame) = gst_video::VideoFrameRef::from_buffer_ref_writable(buffer, &info) else {
        return false;
    };
    let Ok(stride) = usize::try_from(frame.plane_stride()[0]) else {
        return false;
    };
    let Ok(pixels) = frame.plane_data_mut(0) else {
        return false;
    };
    let left = area.rect.left as usize * 4;
    let right = area.rect.right as usize * 4;
    if stride < right || (area.rect.bottom as usize - 1) * stride + right > pixels.len() {
        return false;
    }
    for row in area.rect.top as usize..area.rect.bottom as usize {
        for pixel in pixels[row * stride + left..row * stride + right]
            .as_chunks_mut::<4>()
            .0
        {
            *pixel = [0, 0, 0, 255];
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    use anyhow::{Context, Result};
    use snapctl_core::region::{FrameSize, Region};
    use std::sync::atomic::AtomicUsize;

    #[test]
    fn moving_pixels_are_masked_and_an_unexpected_resize_closes_the_gate() -> Result<()> {
        gst::init()?;
        let pipe = gst::parse::launch(
            "concat name=join ! identity name=source ! videoconvert ! video/x-raw,format=BGRA !
             identity name=mask ! fakesink name=sink sync=false
             videotestsrc num-buffers=12 pattern=snow ! video/x-raw,width=128,height=72 ! join.
             videotestsrc num-buffers=12 pattern=snow ! video/x-raw,width=160,height=72 ! join.",
        )?
        .downcast::<gst::Pipeline>()
        .ok()
        .context("Test pipeline")?;
        let locked = Arc::new(AtomicBool::new(false));
        let area = ApprovedRegion {
            frame: FrameSize {
                width: 128,
                height: 72,
            },
            rect: Region::between((29, 12), (72, 50)),
        };
        let source = pipe.by_name("source").unwrap().static_pad("src").unwrap();
        install(&source, &pipe.by_name("mask").unwrap(), area, &locked);
        let delivered = Arc::new(AtomicUsize::new(0));
        let unmasked = Arc::new(AtomicBool::new(false));
        let captured = Arc::clone(&delivered);
        let leak = Arc::clone(&unmasked);
        pipe.by_name("sink")
            .unwrap()
            .static_pad("sink")
            .unwrap()
            .add_probe(gst::PadProbeType::BUFFER, move |_, buffer| {
                let map = buffer.buffer().unwrap().map_readable().unwrap();
                let hidden = (12..50).all(|row| {
                    map.as_slice()[(row * 128 + 29) * 4..(row * 128 + 72) * 4]
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .all(|pixel| *pixel == [0, 0, 0, 255])
                });
                if map.size() != 128 * 72 * 4 || !hidden {
                    leak.store(true, Ordering::Release);
                }
                captured.fetch_add(1, Ordering::Release);
                gst::PadProbeReturn::Ok
            });
        pipe.set_state(gst::State::Playing)?;
        let bus = pipe.bus().unwrap();
        let message = bus.timed_pop_filtered(
            gst::ClockTime::from_seconds(8),
            &[gst::MessageType::Eos, gst::MessageType::Error],
        );
        pipe.set_state(gst::State::Null)?;
        assert!(message.is_some(), "Synthetic source did not complete");
        assert!(locked.load(Ordering::Acquire));
        assert!(!unmasked.load(Ordering::Acquire));
        assert_eq!(delivered.load(Ordering::Acquire), 12);
        Ok(())
    }
}
