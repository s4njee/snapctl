//! A four-second source with a one-second pause. Each output second starts with a flash and click.
use crate::Timeline;
use anyhow::{Context, Result, ensure};
use std::{
    f64::consts::TAU,
    fs::File,
    io::{BufWriter, Write},
    path::Path,
    process::Command,
    time::Duration,
};

const FPS: usize = 25;
const RATE: usize = 48_000;
const WIDTH: usize = 160;
const HEIGHT: usize = 96;
const FRAMES: usize = 3 * FPS;

fn picture(frame: usize) -> Vec<u8> {
    let mut pixels = vec![if frame.is_multiple_of(FPS) { 180 } else { 24 }; WIDTH * HEIGHT];
    let angle = frame as f64 * TAU / FPS as f64;
    for r in 0..39 {
        let x = 80 + (angle.sin() * r as f64).round() as i32;
        let y = 48 - (angle.cos() * r as f64).round() as i32;
        let i = y as usize * WIDTH + x as usize;
        pixels[i..i + 2].fill(255);
    }
    // A moving playhead makes repeated revolutions distinguishable.
    let x = frame * WIDTH / FRAMES;
    pixels[90 * WIDTH + x..90 * WIDTH + x + 2].fill(255);
    pixels
}

fn audio(frame: usize) -> Vec<u8> {
    (0..RATE / FPS)
        .flat_map(|i| {
            let sample = if frame.is_multiple_of(FPS) && i < 240 {
                if (i / 24) % 2 == 0 { 12000_i16 } else { -12000 }
            } else {
                0
            };
            sample.to_le_bytes()
        })
        .collect()
}

pub fn generate(path: &Path) -> Result<()> {
    let dir = tempfile::tempdir()?;
    let video_path = dir.path().join("video.gray");
    let audio_path = dir.path().join("audio.s16");
    let mut video = BufWriter::new(File::create(&video_path)?);
    let mut sound = BufWriter::new(File::create(&audio_path)?);
    let mut timeline = Timeline::default();
    for tick in 0..4 * FPS {
        let time = Duration::from_millis((tick * 1000 / FPS) as u64);
        if tick == FPS {
            timeline.pause(time);
        }
        if tick == 2 * FPS {
            timeline.resume(time);
        }
        if let Some(pts) = timeline.timestamp(time) {
            let frame = (pts.as_millis() as usize * FPS) / 1000;
            video.write_all(&picture(frame))?;
            sound.write_all(&audio(frame))?;
        }
    }
    video.flush()?;
    sound.flush()?;
    let status = Command::new("ffmpeg")
        .args([
            "-v",
            "error",
            "-nostdin",
            "-n",
            "-f",
            "rawvideo",
            "-pixel_format",
            "gray",
            "-video_size",
            "160x96",
            "-framerate",
            "25",
            "-i",
        ])
        .arg(video_path)
        .args(["-f", "s16le", "-ar", "48000", "-ac", "1", "-i"])
        .arg(audio_path)
        .args(["-c:v", "ffv1", "-c:a", "pcm_s16le", "-f", "matroska"])
        .arg(path)
        .status()
        .context("run ffmpeg")?;
    ensure!(status.success(), "fixture encoding failed");
    Ok(())
}

fn decode(path: &Path, args: &[&str]) -> Result<Vec<u8>> {
    let result = Command::new("ffmpeg")
        .args(["-v", "error", "-nostdin", "-xerror", "-i"])
        .arg(path)
        .args(args)
        .arg("pipe:1")
        .output()?;
    ensure!(
        result.status.success(),
        "fixture decode failed: {}",
        String::from_utf8_lossy(&result.stderr)
    );
    Ok(result.stdout)
}

/// Check media contents as well as timestamps. Some demuxers report clean EOF for truncated MKV.
pub fn verify(path: &Path) -> Result<()> {
    let video = decode(
        path,
        &[
            "-map",
            "0:v:0",
            "-fps_mode",
            "passthrough",
            "-f",
            "rawvideo",
            "-pix_fmt",
            "gray",
        ],
    )?;
    let audio_bytes = decode(path, &["-map", "0:a:0", "-f", "s16le"])?;
    ensure!(video.len() == FRAMES * WIDTH * HEIGHT, "wrong frame count");
    ensure!(
        audio_bytes.len() == FRAMES * RATE / FPS * 2,
        "wrong audio length"
    );
    for frame in 0..FRAMES {
        let v = frame * WIDTH * HEIGHT;
        let a = frame * RATE / FPS * 2;
        ensure!(
            video[v..v + WIDTH * HEIGHT] == picture(frame),
            "frame order or content at {frame}"
        );
        ensure!(
            audio_bytes[a..a + RATE / FPS * 2] == audio(frame),
            "click drift at {frame}"
        );
    }
    for (stream, rate) in [("v:0", FPS), ("a:0", RATE)] {
        let probe = Command::new("ffprobe")
            .args([
                "-v",
                "error",
                "-select_streams",
                stream,
                "-show_entries",
                "frame=pts_time,nb_samples",
                "-of",
                "csv=p=0",
            ])
            .arg(path)
            .output()?;
        ensure!(probe.status.success(), "probe failed");
        let mut units = 0;
        for line in std::str::from_utf8(&probe.stdout)?.lines() {
            let mut fields = line.split(',');
            let pts: f64 = fields.next().context("missing timestamp")?.parse()?;
            ensure!(
                (pts - units as f64 / rate as f64).abs() <= 0.001,
                "{stream} gap at {pts}"
            );
            units += fields.next().unwrap_or("1").parse::<usize>()?;
        }
        ensure!(units == 3 * rate, "incomplete {stream} stream");
    }
    Ok(())
}
