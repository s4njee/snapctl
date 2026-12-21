//! Destination presets and runtime capability discovery for offline exports.
pub mod animation;

use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    io::{BufRead, BufReader, Read},
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    sync::atomic::Ordering,
    time::Duration,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize, serde::Serialize)]
pub enum Preset {
    Compatible,
    Hevc,
    Hevc10,
    Vp9Web,
    Av1Web,
    Av1Web10,
    Av1Mp4,
    ProRes,
    Lossless,
}

#[derive(Clone, Copy)]
struct Format {
    label: &'static str,
    details: &'static str,
    extension: &'static str,
    muxer: &'static str,
    video: &'static [&'static str],
    audio: &'static str,
    pixel_format: &'static str,
}

impl Preset {
    pub const ALL: [Self; 9] = [
        Self::Compatible,
        Self::Hevc,
        Self::Hevc10,
        Self::Vp9Web,
        Self::Av1Web,
        Self::Av1Web10,
        Self::Av1Mp4,
        Self::ProRes,
        Self::Lossless,
    ];

    fn format(self) -> Format {
        match self {
            Self::Compatible => Format {
                label: "Compatible MP4",
                details: "H.264 · AAC · MP4",
                extension: "mp4",
                muxer: "mp4",
                video: &["libx264"],
                audio: "aac",
                pixel_format: "yuv420p",
            },
            Self::Hevc => Format {
                label: "Efficient MP4",
                details: "HEVC Main · AAC · MP4",
                extension: "mp4",
                muxer: "mp4",
                video: &["libx265"],
                audio: "aac",
                pixel_format: "yuv420p",
            },
            Self::Hevc10 => Format {
                label: "10-bit HEVC MP4",
                details: "HEVC Main 10 · AAC · MP4",
                extension: "mp4",
                muxer: "mp4",
                video: &["libx265"],
                audio: "aac",
                pixel_format: "yuv420p10le",
            },
            Self::Vp9Web => Format {
                label: "VP9 for the web",
                details: "VP9 · Opus · WebM",
                extension: "webm",
                muxer: "webm",
                video: &["libvpx-vp9"],
                audio: "libopus",
                pixel_format: "yuv420p",
            },
            Self::Av1Web => Format {
                label: "AV1 for the web",
                details: "AV1 Main · Opus · WebM",
                extension: "webm",
                muxer: "webm",
                video: &["libsvtav1", "libaom-av1"],
                audio: "libopus",
                pixel_format: "yuv420p",
            },
            Self::Av1Web10 => Format {
                label: "10-bit AV1 WebM",
                details: "AV1 Main 10-bit · Opus · WebM",
                extension: "webm",
                muxer: "webm",
                video: &["libsvtav1", "libaom-av1"],
                audio: "libopus",
                pixel_format: "yuv420p10le",
            },
            Self::Av1Mp4 => Format {
                label: "Efficient AV1 MP4",
                details: "AV1 Main · AAC · MP4",
                extension: "mp4",
                muxer: "mp4",
                video: &["libsvtav1", "libaom-av1"],
                audio: "aac",
                pixel_format: "yuv420p",
            },
            Self::ProRes => Format {
                label: "Editing master",
                details: "ProRes 422 · PCM · MOV · large file",
                extension: "mov",
                muxer: "mov",
                video: &["prores_ks"],
                audio: "pcm_s24le",
                pixel_format: "yuv422p10le",
            },
            Self::Lossless => Format {
                label: "Lossless archive",
                details: "FFV1 · FLAC · Matroska · large file",
                extension: "mkv",
                muxer: "matroska",
                video: &["ffv1"],
                audio: "flac",
                pixel_format: "bgr0",
            },
        }
    }

    pub fn label(self) -> &'static str {
        self.format().label
    }
    pub fn details(self) -> &'static str {
        self.format().details
    }
    pub fn extension(self) -> &'static str {
        self.format().extension
    }
}

pub struct Capabilities {
    ffmpeg: PathBuf,
    encoders: HashSet<String>,
    muxers: HashSet<String>,
    filters: HashSet<String>,
    pixel_formats: std::collections::HashMap<&'static str, HashSet<String>>,
}

impl Capabilities {
    pub fn discover() -> Result<Self> {
        let ffmpeg = executable("ffmpeg");
        let encoders = feature_names(&ffmpeg, "-encoders", |flags| {
            flags.len() == 6 && matches!(flags.as_bytes()[0], b'V' | b'A')
        })?;
        let muxers = feature_names(&ffmpeg, "-muxers", |flags| {
            matches!(flags, "E" | "DE" | ".E")
        })?;
        let filters = feature_names(&ffmpeg, "-filters", |flags| {
            (2..=3).contains(&flags.len())
                && flags
                    .bytes()
                    .all(|flag| matches!(flag, b'T' | b'S' | b'C' | b'.'))
        })?;
        let mut pixel_formats = std::collections::HashMap::new();
        for name in Preset::ALL
            .into_iter()
            .flat_map(|preset| preset.format().video)
        {
            if encoders.contains(*name) && !pixel_formats.contains_key(name) {
                let help = invoke(Command::new(&ffmpeg).args([
                    "-hide_banner",
                    "-h",
                    &format!("encoder={name}"),
                ]))?;
                if let Some(formats) = String::from_utf8_lossy(&help.stdout)
                    .lines()
                    .find_map(|line| line.trim().strip_prefix("Supported pixel formats:"))
                {
                    pixel_formats.insert(
                        *name,
                        formats.split_whitespace().map(str::to_owned).collect(),
                    );
                }
            }
        }
        Ok(Self {
            ffmpeg,
            encoders,
            muxers,
            filters,
            pixel_formats,
        })
    }

    /// The software encoder used by this offline preset, or the reason it is unavailable.
    pub fn encoder(&self, preset: Preset) -> Result<&'static str> {
        let format = preset.format();
        ensure!(
            self.muxers.contains(format.muxer),
            "FFmpeg has no {} muxer",
            format.muxer
        );
        ensure!(
            self.encoders.contains(format.audio),
            "FFmpeg has no {} audio encoder",
            format.audio
        );
        format
            .video
            .iter()
            .copied()
            .find(|name| {
                self.pixel_formats
                    .get(name)
                    .is_some_and(|formats| formats.contains(format.pixel_format))
            })
            .with_context(|| {
                format!(
                    "FFmpeg has no {} encoder for {}",
                    format.video.join(" or "),
                    format.pixel_format
                )
            })
    }
}

fn feature_names(
    ffmpeg: &Path,
    option: &str,
    accepts: impl Fn(&str) -> bool,
) -> Result<HashSet<String>> {
    let output = invoke(Command::new(ffmpeg).args(["-hide_banner", option]))?;
    Ok(String::from_utf8_lossy(&output.stdout)
        .lines()
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let flags = words.next()?;
            accepts(flags).then_some(())?;
            let names = words.next()?;
            (names != "=").then_some(names)
        })
        .flat_map(|names| names.split(',').map(str::to_owned))
        .collect())
}

pub(crate) fn executable(name: &str) -> PathBuf {
    #[cfg(target_os = "macos")]
    for directory in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let candidate = Path::new(directory).join(name);
        if candidate.is_file() {
            return candidate;
        }
    }
    PathBuf::from(name)
}

fn invoke(command: &mut Command) -> Result<Output> {
    let output = command
        .output()
        .with_context(|| format!("Launch {}", command.get_program().to_string_lossy()))?;
    if !output.status.success() {
        let detail = String::from_utf8_lossy(&output.stderr);
        bail!(
            "Media command failed ({}). {}",
            output.status,
            detail.trim()
        );
    }
    Ok(output)
}

#[derive(serde::Deserialize)]
struct ProbeOutput {
    streams: Vec<Stream>,
    format: Option<ProbeContainer>,
}

#[derive(serde::Deserialize)]
struct ProbeContainer {
    duration: Option<String>,
}

#[derive(serde::Deserialize)]
struct Stream {
    codec_type: String,
    codec_name: Option<String>,
    width: Option<u32>,
    height: Option<u32>,
    pix_fmt: Option<String>,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
    disposition: Option<Disposition>,
}

#[derive(serde::Deserialize)]
struct Disposition {
    attached_pic: u8,
}

pub struct Media {
    pub width: u32,
    pub height: u32,
    pub duration: f64,
    video: Stream,
    audio: Vec<String>,
}

pub fn inspect(source: &Path) -> Result<Media> {
    ensure!(source.is_file(), "Choose an existing recording");
    let output = invoke(Command::new(executable("ffprobe"))
        .args(["-v", "error", "-protocol_whitelist", "file,pipe", "-show_entries",
               "stream=codec_type,codec_name,width,height,pix_fmt,color_space,color_transfer,color_primaries:stream_disposition=attached_pic:format=duration",
               "-of", "json"])
        .arg(source))?;
    let probe: ProbeOutput =
        serde_json::from_slice(&output.stdout).context("Read source video format")?;
    let duration = probe
        .format
        .and_then(|format| format.duration?.parse::<f64>().ok())
        .filter(|duration| duration.is_finite() && *duration > 0.)
        .context("Source has no usable video duration")?;
    let mut video = None;
    let mut audio = Vec::new();
    for stream in probe.streams {
        if stream.codec_type == "video"
            && stream
                .disposition
                .as_ref()
                .is_none_or(|item| item.attached_pic == 0)
        {
            if video.is_none() {
                video = Some(stream);
            }
        } else if stream.codec_type == "audio" {
            audio.push(stream.codec_name.unwrap_or_default());
        }
    }
    let video = video.context("No video stream in the source")?;
    let width = video
        .width
        .filter(|width| *width > 0)
        .context("No source video width")?;
    let height = video
        .height
        .filter(|height| *height > 0)
        .context("No source video height")?;
    Ok(Media {
        width,
        height,
        duration,
        video,
        audio,
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Crop {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum Quality {
    Compact,
    #[default]
    Standard,
    High,
}

impl Quality {
    pub fn label(self) -> &'static str {
        match self {
            Self::Compact => "Compact",
            Self::Standard => "Standard",
            Self::High => "High",
        }
    }

    fn crf(self, base: u8) -> String {
        match self {
            Self::Compact => base + 5,
            Self::Standard => base,
            Self::High => base - 5,
        }
        .to_string()
    }
}

#[derive(Clone, Copy, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct Edits {
    pub start: f64,
    pub end: Option<f64>,
    pub crop: Option<Crop>,
    /// Scales proportionally. The encoder may pad one pixel at the right or bottom.
    pub width: Option<u32>,
    pub fps: Option<u32>,
    pub quality: Quality,
    pub remove_audio: bool,
    pub stream_copy: bool,
}

impl Edits {
    pub fn duration(self, source: &Media) -> Result<f64> {
        let end = self.end.unwrap_or(source.duration);
        ensure!(
            self.start.is_finite()
                && end.is_finite()
                && self.start >= 0.
                && end > self.start
                && end <= source.duration + 0.001,
            "Choose a start and end within the source duration"
        );
        if let Some(crop) = self.crop {
            ensure!(
                crop.width > 0
                    && crop.height > 0
                    && crop
                        .x
                        .checked_add(crop.width)
                        .is_some_and(|edge| edge <= source.width)
                    && crop
                        .y
                        .checked_add(crop.height)
                        .is_some_and(|edge| edge <= source.height),
                "Crop must stay within the source frame"
            );
        }
        ensure!(
            self.width.is_none_or(|width| (2..=8192).contains(&width)),
            "Width must be 2–8192 pixels"
        );
        ensure!(
            self.fps.is_none_or(|fps| (1..=120).contains(&fps)),
            "Frame rate must be 1–120 fps"
        );
        Ok(end - self.start)
    }

    pub fn check_copy(self, media: &Media, preset: Preset) -> Result<()> {
        ensure!(
            self.start == 0.
                && self.end.is_none()
                && self.crop.is_none()
                && self.width.is_none()
                && self.fps.is_none()
                && self.quality == Quality::Standard,
            "Frame-accurate cuts and video edits require re-encoding"
        );
        let video = match preset {
            Preset::Compatible => "h264",
            Preset::Hevc | Preset::Hevc10 => "hevc",
            Preset::Vp9Web => "vp9",
            Preset::Av1Web | Preset::Av1Web10 | Preset::Av1Mp4 => "av1",
            Preset::ProRes => "prores",
            Preset::Lossless => "ffv1",
        };
        let format = preset.format();
        let audio = format.audio.strip_prefix("lib").unwrap_or(format.audio);
        ensure!(
            media.video.codec_name.as_deref() == Some(video)
                && (preset == Preset::Lossless
                    || media.video.pix_fmt.as_deref() == Some(format.pixel_format))
                && (self.remove_audio || media.audio.iter().all(|codec| codec == audio)),
            "The source streams do not match this destination preset"
        );
        Ok(())
    }
}

#[derive(Default)]
pub struct Control {
    state: std::sync::atomic::AtomicU8,
    position_us: std::sync::atomic::AtomicU64,
    paused: std::sync::atomic::AtomicBool,
}

impl Control {
    pub fn cancel(&self) {
        let _ = self
            .state
            .compare_exchange(0, 1, Ordering::AcqRel, Ordering::Acquire);
    }

    pub fn set_paused(&self, paused: bool) {
        self.paused.store(paused, Ordering::Release);
    }

    pub fn position(&self) -> f64 {
        self.position_us.load(Ordering::Acquire) as f64 / 1_000_000.
    }

    fn check(&self) -> Result<()> {
        if self.state.load(Ordering::Acquire) == 1 {
            return Err(Cancelled.into());
        }
        Ok(())
    }

    fn publish(&self) -> Result<()> {
        self.state
            .compare_exchange(0, 2, Ordering::AcqRel, Ordering::Acquire)
            .map(|_| ())
            .map_err(|_| Cancelled.into())
    }
}

#[derive(Debug)]
pub struct Cancelled;

impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Export cancelled")
    }
}

impl std::error::Error for Cancelled {}

fn run(command: &mut Command, control: &Control, directory: &Path) -> Result<()> {
    control.check()?;
    while control.paused.load(Ordering::Acquire) {
        std::thread::sleep(Duration::from_millis(40));
        control.check()?;
    }
    let log = directory.join("ffmpeg.log");
    let mut child = command
        .stdout(Stdio::piped())
        .stderr(std::fs::File::create(&log)?)
        .spawn()
        .with_context(|| format!("Launch {}", command.get_program().to_string_lossy()))?;
    let output = child.stdout.take().context("No FFmpeg progress pipe")?;
    let status = std::thread::scope(|scope| -> Result<_> {
        scope.spawn(|| {
            for line in BufReader::new(output)
                .lines()
                .map_while(std::io::Result::ok)
            {
                if let Some(value) = line.strip_prefix("out_time_us=")
                    && let Ok(position) = value.parse::<u64>()
                {
                    control.position_us.fetch_max(position, Ordering::AcqRel);
                }
            }
        });
        #[cfg(unix)]
        let mut paused = false;
        loop {
            let status = (|| {
                control.check()?;
                let status = child.try_wait()?;
                #[cfg(unix)]
                if status.is_none() {
                    let pause = control.paused.load(Ordering::Acquire);
                    if pause != paused {
                        let signal = if pause { libc::SIGSTOP } else { libc::SIGCONT };
                        // The child is owned by this worker and has not been reaped.
                        let sent = unsafe { libc::kill(child.id() as libc::pid_t, signal) };
                        if sent == 0 {
                            paused = pause;
                        }
                    }
                }
                Ok::<_, anyhow::Error>(status)
            })();
            match status {
                Ok(Some(status)) => return Ok(status),
                Ok(None) => std::thread::sleep(Duration::from_millis(40)),
                Err(error) => {
                    let _ = child.kill();
                    let _ = child.wait();
                    return Err(error);
                }
            }
        }
    })?;
    if !status.success() {
        let mut detail = Vec::new();
        std::fs::File::open(log)?
            .take(8192)
            .read_to_end(&mut detail)?;
        bail!("Export failed. {}", String::from_utf8_lossy(&detail).trim());
    }
    Ok(())
}

pub fn transcode(
    source: &Path,
    destination: &Path,
    preset: Preset,
    capabilities: &Capabilities,
) -> Result<()> {
    render(
        source,
        destination,
        preset,
        Edits::default(),
        capabilities,
        &Control::default(),
    )
}

pub fn render(
    source: &Path,
    destination: &Path,
    preset: Preset,
    edits: Edits,
    capabilities: &Capabilities,
    control: &Control,
) -> Result<()> {
    control.check()?;
    ensure!(!destination.try_exists()?, "Destination already exists");
    let format = preset.format();
    let input = inspect(source)?;
    let duration = edits.duration(&input)?;
    ensure!(
        destination
            .extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case(format.extension)),
        "Use the .{} extension for this preset",
        format.extension
    );
    let parent = destination
        .parent()
        .filter(|path| !path.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let stage = private_stage(Some(parent))?;
    let output = stage.path().join("export").with_extension(format.extension);
    let mut ffmpeg = Command::new(&capabilities.ffmpeg);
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
    if edits.start > 0. {
        ffmpeg.args(["-ss", &format!("{:.6}", edits.start)]);
    }
    ffmpeg.arg("-i").arg(source).args([
        "-map",
        "0:V:0",
        "-map_metadata",
        "-1",
        "-map_chapters",
        "-1",
    ]);
    if !edits.remove_audio {
        ffmpeg.args(["-map", "0:a?"]);
    }
    if edits.end.is_some() {
        ffmpeg.args(["-t", &format!("{duration:.6}")]);
    }
    if edits.stream_copy {
        edits.check_copy(&input, preset)?;
        ensure!(
            capabilities.muxers.contains(format.muxer),
            "FFmpeg has no {} muxer",
            format.muxer
        );
        ffmpeg.args(["-c", "copy"]);
        if matches!(preset, Preset::Hevc | Preset::Hevc10) {
            ffmpeg.args(["-tag:v", "hvc1"]);
        }
    } else {
        encoding(&mut ffmpeg, preset, edits, &input.video, capabilities)?;
    }
    if format.muxer == "mp4" {
        ffmpeg.args(["-movflags", "+faststart"]);
    }
    run(
        ffmpeg.args(["-f", format.muxer]).arg(&output),
        control,
        stage.path(),
    )?;
    publish(&output, destination, control)
}

fn publish(output: &Path, destination: &Path, control: &Control) -> Result<()> {
    let completed = std::fs::File::open(output).context("Open completed export")?;
    ensure!(completed.metadata()?.len() > 0, "The export is empty");
    completed.sync_all()?;
    control.publish()?;
    std::fs::hard_link(output, destination).context("Publish export without replacing a file")
}

fn encoding(
    ffmpeg: &mut Command,
    preset: Preset,
    edits: Edits,
    input: &Stream,
    caps: &Capabilities,
) -> Result<()> {
    ensure!(
        !matches!(
            input.color_transfer.as_deref(),
            Some("smpte2084" | "arib-std-b67")
        ),
        "HDR export requires a verified tone-mapping path"
    );
    let format = preset.format();
    let video = caps.encoder(preset)?;
    let pixel_format = if preset == Preset::Lossless {
        let source_format = input
            .pix_fmt
            .as_deref()
            .context("Unknown source pixel format")?;
        ensure!(
            caps.pixel_formats[video].contains(source_format),
            "FFV1 cannot preserve the source's {source_format} pixel format"
        );
        source_format
    } else {
        format.pixel_format
    };
    ffmpeg.args(["-c:v", video, "-pix_fmt", pixel_format]);
    let mut filters = Vec::new();
    if let Some(crop) = edits.crop {
        filters.push(format!(
            "crop={}:{}:{}:{}:exact=1",
            crop.width, crop.height, crop.x, crop.y
        ));
    }
    if let Some(width) = edits.width {
        filters.push(format!("scale={width}:-1:flags=lanczos"));
    }
    if let Some(fps) = edits.fps {
        filters.push(format!("fps={fps}"));
    }
    if preset != Preset::Lossless {
        filters.push("pad=ceil(iw/2)*2:ceil(ih/2)*2".into());
    }
    if !filters.is_empty() {
        ffmpeg.args(["-vf", &filters.join(",")]);
    }
    tag_sdr(ffmpeg, input, preset != Preset::Lossless);
    let quality = edits.quality;
    let crf = quality.crf(match video {
        "libx264" => 22,
        "libx265" => 25,
        _ => 32,
    });
    let tuning: &[&str] = match video {
        "libx264" => &["-preset", "fast", "-crf", &crf],
        "libx265" => &["-preset", "fast", "-crf", &crf, "-tag:v", "hvc1"],
        "libvpx-vp9" => &["-crf", &crf, "-b:v", "0", "-row-mt", "1"],
        "libsvtav1" => &["-crf", &crf, "-preset", "8"],
        "libaom-av1" => &["-crf", &crf, "-b:v", "0", "-cpu-used", "6"],
        "prores_ks" => &[
            "-profile:v",
            match quality {
                Quality::Compact => "1",
                Quality::Standard => "2",
                Quality::High => "3",
            },
        ],
        "ffv1" => &["-level", "3"],
        _ => unreachable!("unregistered encoder"),
    };
    ffmpeg.args(tuning);
    if !edits.remove_audio {
        ffmpeg.args(["-c:a", format.audio]);
        if matches!(format.audio, "aac" | "libopus") {
            ffmpeg.args(["-b:a", "128k"]);
        }
    }
    Ok(())
}

fn tag_sdr(ffmpeg: &mut Command, input: &Stream, default_tags: bool) {
    for (flag, value) in [
        ("-colorspace", &input.color_space),
        ("-color_trc", &input.color_transfer),
        ("-color_primaries", &input.color_primaries),
    ] {
        let value = value
            .as_deref()
            .filter(|value| !matches!(*value, "unknown" | "reserved" | "unspecified"));
        if let Some(value) = value.or(default_tags.then_some("bt709")) {
            ffmpeg.args([flag, value]);
        }
    }
}

fn private_stage(parent: Option<&Path>) -> Result<tempfile::TempDir> {
    let mut builder = tempfile::Builder::new();
    builder.prefix(".snapctl-export-");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        builder.permissions(std::fs::Permissions::from_mode(0o700));
    }
    Ok(match parent {
        Some(parent) => builder.tempdir_in(parent)?,
        None => builder.tempdir()?,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "requires FFmpeg"]
    fn a_running_export_pauses_resumes_and_cancels() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let control = Control::default();
        let mut command = Command::new(executable("ffmpeg"));
        command.args([
            "-nostdin",
            "-v",
            "error",
            "-progress",
            "pipe:1",
            "-f",
            "lavfi",
            "-re",
            "-i",
            "testsrc2=size=320x180:rate=10",
            "-t",
            "30",
            "-f",
            "null",
            "-",
        ]);
        std::thread::scope(|scope| {
            let process = scope.spawn(|| run(&mut command, &control, directory.path()));
            let start = std::time::Instant::now();
            while control.position() == 0. && start.elapsed() < Duration::from_secs(6) {
                std::thread::sleep(Duration::from_millis(25));
            }
            #[cfg(unix)]
            {
                control.set_paused(true);
                std::thread::sleep(Duration::from_millis(150));
                let stopped_at = control.position();
                std::thread::sleep(Duration::from_millis(700));
                assert_eq!(
                    control.position(),
                    stopped_at,
                    "FFmpeg advanced while paused"
                );
                control.set_paused(false);
                let start = std::time::Instant::now();
                while control.position() <= stopped_at && start.elapsed() < Duration::from_secs(6) {
                    std::thread::sleep(Duration::from_millis(25));
                }
                assert!(control.position() > stopped_at, "FFmpeg did not resume");
            }
            control.cancel();
            assert!(process.join().unwrap().unwrap_err().is::<Cancelled>());
            assert!(
                control.position() > 0.,
                "No progress from the running process"
            );
        });
        Ok(())
    }
}
