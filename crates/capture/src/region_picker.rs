use crate::session_control::{CaptureCancelled, SessionControl};
use anyhow::{Context, Result, ensure};
use snapctl_core::region::{FrameSize, Region};
use std::{
    path::Path,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Duration,
};

/// A single frame from the source that was approved in the system picker.
pub struct RegionPrompt {
    pub png: Vec<u8>,
    pub frame: FrameSize,
    pub previous: Option<Region>,
    pub privacy: bool,
    pub reply: mpsc::Sender<Region>,
}

#[derive(Clone, Copy)]
pub(crate) struct ApprovedRegion {
    pub frame: FrameSize,
    pub rect: Region,
}

pub(crate) fn ask(
    preview: &Path,
    prompt: async_channel::Sender<RegionPrompt>,
    previous: Option<ApprovedRegion>,
    privacy: bool,
    stopped: &AtomicBool,
    control: Option<&SessionControl>,
) -> Result<ApprovedRegion> {
    let png = std::fs::read(preview).context("Read region preview")?;
    let frame = read_size(&png)?;
    let previous = previous
        .filter(|saved| saved.frame == frame && saved.rect.fits(frame))
        .map(|saved| saved.rect);
    let (reply, response) = mpsc::channel();
    prompt
        .send_blocking(RegionPrompt {
            png,
            frame,
            previous,
            privacy,
            reply,
        })
        .map_err(|_| CaptureCancelled)?;
    let rect = loop {
        if control.is_some_and(SessionControl::stopped) {
            return Err(CaptureCancelled.into());
        }
        ensure!(
            !stopped.load(Ordering::Acquire),
            "The selected source closed while choosing a region"
        );
        match response.recv_timeout(Duration::from_millis(50)) {
            Ok(rect) => break rect,
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(CaptureCancelled.into()),
        }
    };
    ensure!(
        rect.fits(frame),
        "The region is outside the approved source"
    );
    Ok(ApprovedRegion { frame, rect })
}

pub(crate) fn read_size(png: &[u8]) -> Result<FrameSize> {
    ensure!(
        png.len() >= 24 && png.starts_with(b"\x89PNG\r\n\x1a\n") && &png[12..16] == b"IHDR",
        "The region preview is not a PNG"
    );
    let width = u32::from_be_bytes(png[16..20].try_into()?);
    let height = u32::from_be_bytes(png[20..24].try_into()?);
    ensure!(width > 0 && height > 0, "The region preview is empty");
    Ok(FrameSize { width, height })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;

    #[test]
    fn offers_last_region_only_at_its_original_frame_size() -> Result<()> {
        let frame = FrameSize {
            width: 650,
            height: 400,
        };
        let rect = Region::between((135, 95), (338, 226));
        let mut file = tempfile::NamedTempFile::new()?;
        file.write_all(b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR")?;
        file.write_all(&frame.width.to_be_bytes())?;
        file.write_all(&frame.height.to_be_bytes())?;
        for (previous_size, expected) in [
            (frame, Some(rect)),
            (
                FrameSize {
                    width: 660,
                    ..frame
                },
                None,
            ),
        ] {
            let (send, receive) = async_channel::bounded::<RegionPrompt>(1);
            let approved = std::thread::scope(|scope| {
                scope.spawn(move || {
                    let prompt = receive.recv_blocking().unwrap();
                    assert_eq!(prompt.previous, expected);
                    prompt.reply.send(rect).unwrap();
                });
                ask(
                    file.path(),
                    send,
                    Some(ApprovedRegion {
                        frame: previous_size,
                        rect,
                    }),
                    false,
                    &AtomicBool::new(false),
                    None,
                )
            })?;
            assert_eq!(approved.rect, rect);
        }
        Ok(())
    }
}
