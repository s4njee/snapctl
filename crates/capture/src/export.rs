//! Destination presets and runtime capability discovery for offline exports.
use anyhow::{Context, Result, bail, ensure};
use std::{
    collections::HashSet,
    path::{Path, PathBuf},
    process::{Command, Output},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    streams: Vec<VideoFormat>,
}

#[derive(serde::Deserialize)]
struct VideoFormat {
    pix_fmt: String,
    color_space: Option<String>,
    color_transfer: Option<String>,
    color_primaries: Option<String>,
}

fn video_format(source: &Path) -> Result<VideoFormat> {
    let output = invoke(
        Command::new(executable("ffprobe"))
            .args([
                "-v",
                "error",
                "-select_streams",
                "V:0",
                "-show_entries",
                "stream=pix_fmt,color_space,color_transfer,color_primaries",
                "-of",
                "json",
            ])
            .arg(source),
    )?;
    let video: ProbeOutput =
        serde_json::from_slice(&output.stdout).context("Read source video format")?;
    video
        .streams
        .into_iter()
        .next()
        .context("No video stream in the source")
}

pub fn transcode(
    source: &Path,
    destination: &Path,
    preset: Preset,
    capabilities: &Capabilities,
) -> Result<()> {
    ensure!(source.is_file(), "Choose an existing recording");
    ensure!(!destination.try_exists()?, "Destination already exists");
    let format = preset.format();
    let input = video_format(source)?;
    ensure!(
        !matches!(
            input.color_transfer.as_deref(),
            Some("smpte2084" | "arib-std-b67")
        ),
        "HDR export requires a verified tone-mapping path"
    );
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
    let stage = tempfile::Builder::new()
        .prefix(".snapctl-export-")
        .tempdir_in(parent)?;
    let output = stage.path().join("export").with_extension(format.extension);
    let video = capabilities.encoder(preset)?;
    let pixel_format = if preset == Preset::Lossless {
        ensure!(
            capabilities.pixel_formats[video].contains(&input.pix_fmt),
            "FFV1 cannot preserve the source's {} pixel format",
            input.pix_fmt
        );
        &input.pix_fmt
    } else {
        format.pixel_format
    };
    let mut ffmpeg = Command::new(&capabilities.ffmpeg);
    ffmpeg
        .args([
            "-nostdin",
            "-v",
            "error",
            "-xerror",
            "-protocol_whitelist",
            "file,pipe",
            "-i",
        ])
        .arg(source)
        .args([
            "-map",
            "0:V:0",
            "-map",
            "0:a?",
            "-c:v",
            video,
            "-pix_fmt",
            pixel_format,
            "-c:a",
            format.audio,
            "-map_metadata",
            "-1",
            "-map_chapters",
            "-1",
        ]);
    if preset != Preset::Lossless {
        ffmpeg.args(["-vf", "pad=ceil(iw/2)*2:ceil(ih/2)*2"]);
    }
    for (flag, value) in [
        ("-colorspace", input.color_space),
        ("-color_trc", input.color_transfer),
        ("-color_primaries", input.color_primaries),
    ] {
        let value = value
            .as_deref()
            .filter(|value| !matches!(*value, "unknown" | "reserved" | "unspecified"));
        if let Some(value) = value.or((preset != Preset::Lossless).then_some("bt709")) {
            ffmpeg.args([flag, value]);
        }
    }
    let tuning: &[&str] = match video {
        "libx264" => &["-preset", "fast", "-crf", "22"],
        "libx265" => &["-preset", "fast", "-crf", "25", "-tag:v", "hvc1"],
        "libvpx-vp9" => &["-crf", "32", "-b:v", "0", "-row-mt", "1"],
        "libsvtav1" => &["-crf", "32", "-preset", "8"],
        "libaom-av1" => &["-crf", "32", "-b:v", "0", "-cpu-used", "6"],
        "prores_ks" => &["-profile:v", "2"],
        "ffv1" => &["-level", "3"],
        _ => unreachable!("unregistered encoder"),
    };
    ffmpeg.args(tuning);
    if format.audio == "aac" || format.audio == "libopus" {
        ffmpeg.args(["-b:a", "128k"]);
    }
    if format.muxer == "mp4" {
        ffmpeg.args(["-movflags", "+faststart"]);
    }
    invoke(ffmpeg.args(["-f", format.muxer]).arg(&output))?;
    let completed = std::fs::File::open(&output).context("Open completed export")?;
    ensure!(completed.metadata()?.len() > 0, "The export is empty");
    completed.sync_all()?;
    std::fs::hard_link(&output, destination).context("Publish export without replacing a file")
}
