//! Short silent animation exports.
use super::{Capabilities, Control, Edits, Media, inspect, publish, run};
use anyhow::{Result, ensure};
use std::{path::Path, process::Command};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Dither {
    #[default]
    Sierra,
    Bayer,
    None,
}

impl Dither {
    pub const ALL: [Self; 3] = [Self::Sierra, Self::Bayer, Self::None];

    pub fn label(self) -> &'static str {
        match self {
            Self::Sierra => "Sierra",
            Self::Bayer => "Bayer",
            Self::None => "No dithering",
        }
    }

    fn argument(self) -> &'static str {
        match self {
            Self::Sierra => "sierra2_4a",
            Self::Bayer => "bayer",
            Self::None => "0",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Repeat {
    #[default]
    Forever,
    Once,
    Additional(u16),
}

impl Repeat {
    fn gif(self) -> i32 {
        match self {
            Self::Forever => 0,
            Self::Once => -1,
            Self::Additional(count) => i32::from(count),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Gif {
    pub dither: Dither,
    pub repeat: Repeat,
}

#[derive(Clone, Copy)]
pub struct Size {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub seconds: f64,
}

impl Size {
    pub fn gif_estimate(self) -> u64 {
        (f64::from(self.width) * f64::from(self.height) * f64::from(self.fps) * self.seconds / 4.)
            as u64
    }
}

pub fn size(edits: Edits, media: &Media) -> Result<Size> {
    let seconds = edits.duration(media)?;
    let (source_width, source_height) = edits.crop.map_or((media.width, media.height), |crop| {
        (crop.width, crop.height)
    });
    let width = edits.width.unwrap_or(source_width.min(480));
    let height = (f64::from(width) * f64::from(source_height) / f64::from(source_width))
        .round()
        .max(1.) as u32;
    let fps = edits.fps.unwrap_or(10);
    ensure!(
        width <= 1920 && height <= 1920,
        "Animation dimensions are limited to 1920 pixels"
    );
    ensure!(fps <= 50, "Animation frame rate is limited to 50 fps");
    ensure!(
        seconds * f64::from(fps) <= 3000.,
        "Choose a shorter range or lower frame rate for the animation"
    );
    Ok(Size {
        width,
        height,
        fps,
        seconds,
    })
}

fn command(caps: &Capabilities) -> Command {
    let mut ffmpeg = Command::new(&caps.ffmpeg);
    ffmpeg.args([
        "-nostdin",
        "-v",
        "error",
        "-xerror",
        "-progress",
        "pipe:1",
        "-nostats",
        "-protocol_whitelist",
        "file,pipe",
    ]);
    ffmpeg
}

fn input(ffmpeg: &mut Command, source: &Path, edits: Edits, size: Size) {
    ffmpeg
        .args([
            "-ss",
            &format!("{:.6}", edits.start),
            "-t",
            &format!("{:.6}", size.seconds),
            "-i",
        ])
        .arg(source);
}

fn filters(edits: Edits, size: Size) -> String {
    let mut filters = Vec::new();
    if let Some(crop) = edits.crop {
        filters.push(format!(
            "crop={}:{}:{}:{}:exact=1",
            crop.width, crop.height, crop.x, crop.y
        ));
    }
    filters.push(format!(
        "fps={}:round=near,scale={}:{}:flags=lanczos,setsar=1",
        size.fps, size.width, size.height
    ));
    filters.join(",")
}

pub fn gif_available(caps: &Capabilities) -> Result<()> {
    ensure!(
        caps.muxers.contains("gif")
            && caps.encoders.contains("gif")
            && caps.encoders.contains("png"),
        "FFmpeg needs GIF and PNG encoders and a GIF muxer"
    );
    ensure!(
        caps.filters.contains("palettegen") && caps.filters.contains("paletteuse"),
        "FFmpeg needs the palettegen and paletteuse filters"
    );
    Ok(())
}

pub fn render_gif(
    source: &Path,
    destination: &Path,
    edits: Edits,
    gif: Gif,
    caps: &Capabilities,
    control: &Control,
) -> Result<()> {
    control.check()?;
    gif_available(caps)?;
    ensure!(
        destination
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("gif")),
        "Use the .gif extension for an animated GIF"
    );
    ensure!(!destination.try_exists()?, "Destination already exists");
    let media = inspect(source)?;
    let size = size(edits, &media)?;
    ensure!(
        size.seconds * f64::from(size.fps) >= 1.0,
        "The selected range is shorter than one frame"
    );
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = super::private_stage(Some(parent))?;
    let palette = stage.path().join("palette.png");
    let output = stage.path().join("animation.gif");
    let filters = filters(edits, size);
    let mut generate = command(caps);
    input(&mut generate, source, edits, size);
    generate
        .args([
            "-map",
            "0:V:0",
            "-an",
            "-vf",
            &format!("{filters},palettegen=stats_mode=diff"),
            "-frames:v",
            "1",
            "-c:v",
            "png",
            "-update",
            "1",
        ])
        .arg(&palette);
    run(&mut generate, control, stage.path())?;

    let mut encode = command(caps);
    input(&mut encode, source, edits, size);
    encode.arg("-i").arg(&palette).args([
        "-filter_complex", &format!("[0:V:0]{filters}[frames];[frames][1:v]paletteuse=dither={}:diff_mode=rectangle[gif]", gif.dither.argument()),
        "-map", "[gif]", "-an", "-loop", &gif.repeat.gif().to_string(), "-f", "gif",
    ]).arg(&output);
    run(&mut encode, control, stage.path())?;
    publish(&output, destination, control)
}

#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
pub struct Avif {
    pub quality: u8,
    pub speed: u8,
    pub repeat: Repeat,
}

impl Default for Avif {
    fn default() -> Self {
        Self {
            quality: 75,
            speed: 6,
            repeat: Repeat::Forever,
        }
    }
}

pub fn avif_available(caps: &Capabilities) -> Result<()> {
    avif_encoder(caps).map(|_| ())
}

fn avif_encoder(caps: &Capabilities) -> Result<&'static str> {
    ensure!(caps.muxers.contains("avif"), "FFmpeg needs the AVIF muxer");
    ["libaom-av1", "libsvtav1"]
        .into_iter()
        .find(|name| {
            caps.pixel_formats
                .get(name)
                .is_some_and(|formats| formats.contains("yuv420p"))
        })
        .ok_or_else(|| {
            anyhow::anyhow!("FFmpeg needs a libaom or SVT-AV1 encoder for animated AVIF")
        })
}

pub fn render_avif(
    source: &Path,
    destination: &Path,
    edits: Edits,
    avif: Avif,
    caps: &Capabilities,
    control: &Control,
) -> Result<()> {
    control.check()?;
    let encoder = avif_encoder(caps)?;
    ensure!(
        avif.quality <= 100 && avif.speed <= 8,
        "Use quality 0–100 and speed 0–8"
    );
    ensure!(
        destination
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("avif")),
        "Use the .avif extension for an animated AVIF"
    );
    ensure!(!destination.try_exists()?, "Destination already exists");
    let media = inspect(source)?;
    ensure!(
        !matches!(
            media.video.color_transfer.as_deref(),
            Some("smpte2084" | "arib-std-b67")
        ),
        "HDR export requires a verified tone-mapping path"
    );
    let size = size(edits, &media)?;
    ensure!(
        encoder != "libsvtav1" || (size.width >= 64 && size.height >= 64),
        "This AV1 encoder requires dimensions of at least 64 × 64 pixels"
    );
    ensure!(
        size.seconds * f64::from(size.fps) >= 2.,
        "Select at least two frames for an animated AVIF"
    );
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = super::private_stage(Some(parent))?;
    let output = stage.path().join("animation.avif");
    let mut encode = command(caps);
    let plays = match avif.repeat {
        Repeat::Forever => 0,
        Repeat::Once => 1,
        Repeat::Additional(count) => u32::from(count) + 1,
    };
    let crf = 63 - u32::from(avif.quality) * 63 / 100;
    input(&mut encode, source, edits, size);
    encode.args([
        "-map",
        "0:V:0",
        "-an",
        "-vf",
        &filters(edits, size),
        "-c:v",
        encoder,
        "-pix_fmt",
        "yuv420p",
        "-crf",
        &crf.to_string(),
        "-b:v",
        "0",
        "-loop",
        &plays.to_string(),
    ]);
    if encoder == "libaom-av1" {
        encode.args(["-cpu-used", &avif.speed.to_string(), "-row-mt", "1"]);
    } else {
        encode.args(["-preset", &avif.speed.to_string()]);
    }
    super::tag_sdr(&mut encode, &media.video, true);
    run(
        encode.args(["-f", "avif"]).arg(&output),
        control,
        stage.path(),
    )?;
    publish(&output, destination, control)
}

pub struct Preview {
    pub frames: Vec<Vec<u8>>,
    pub fps: u32,
}

/// Encode a short sample at the requested settings and decode its sequence track.
pub fn preview_avif(
    source: &Path,
    mut edits: Edits,
    avif: Avif,
    caps: &Capabilities,
) -> Result<Preview> {
    let media = inspect(source)?;
    let settings = size(edits, &media)?;
    edits.end = Some(edits.start + settings.seconds.min(8. / f64::from(settings.fps)));
    let stage = super::private_stage(None)?;
    let sample = stage.path().join("preview.avif");
    render_avif(source, &sample, edits, avif, caps, &Control::default())?;
    let probe = super::invoke(
        Command::new(super::executable("ffprobe"))
            .args([
                "-v",
                "error",
                "-select_streams",
                "v",
                "-count_frames",
                "-show_entries",
                "stream=index,nb_read_frames",
                "-of",
                "csv=p=0",
            ])
            .arg(&sample),
    )?;
    let (track, frames) = String::from_utf8_lossy(&probe.stdout)
        .lines()
        .filter_map(|line| {
            let (index, count) = line.split_once(',')?;
            Some((index.parse::<u32>().ok()?, count.parse::<u32>().ok()?))
        })
        .max_by_key(|(_, count)| *count)
        .unwrap_or_default();
    ensure!(
        frames >= 2,
        "The encoded AVIF has no decodable animation track"
    );
    super::invoke(
        Command::new(&caps.ffmpeg)
            .args(["-nostdin", "-v", "error", "-i"])
            .arg(&sample)
            .args([
                "-map",
                &format!("0:{track}"),
                "-frames:v",
                "8",
                "-f",
                "image2",
            ])
            .arg(stage.path().join("frame-%02d.png")),
    )?;
    let frames = (1..=frames.min(8))
        .map(|index| std::fs::read(stage.path().join(format!("frame-{index:02}.png"))))
        .collect::<std::io::Result<Vec<_>>>()?;
    Ok(Preview {
        frames,
        fps: settings.fps,
    })
}
