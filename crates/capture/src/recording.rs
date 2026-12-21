//! Linux recording settings and short, process-local encoder capability probes.
use anyhow::{Context, Result, bail, ensure};
use gst::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::{Duration, Instant},
};

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum EncoderChoice {
    #[default]
    Auto,
    Gpu(String),
    Software,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Codec {
    #[default]
    H264,
    Hevc,
    Hevc10,
    Av1,
    Av110,
}

impl Codec {
    pub const ALL: [Self; 5] = [Self::H264, Self::Hevc, Self::Hevc10, Self::Av1, Self::Av110];

    pub fn label(self) -> &'static str {
        match self {
            Self::H264 => "H.264 High · 8-bit",
            Self::Hevc => "HEVC Main · 8-bit",
            Self::Hevc10 => "HEVC Main 10 · 10-bit",
            Self::Av1 => "AV1 Main · 8-bit",
            Self::Av110 => "AV1 Main · 10-bit",
        }
    }

    fn elements(self) -> (&'static str, &'static str, &'static str, &'static str) {
        match self {
            Self::H264 => ("h264enc", "x264enc", "h264", "high"),
            Self::Hevc => ("h265enc", "x265enc", "h265", "main"),
            Self::Hevc10 => ("h265enc", "x265enc", "h265", "main-10"),
            Self::Av1 => ("av1enc", "av1enc", "av1", "main"),
            Self::Av110 => ("av1enc", "svtav1enc", "av1", "main"),
        }
    }

    fn ten_bit(self) -> bool {
        matches!(self, Self::Hevc10 | Self::Av110)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Resolution {
    #[default]
    Source,
    P1080,
    P1440,
    P4k,
}

impl Resolution {
    pub const ALL: [(Self, &'static str); 4] = [
        (Self::Source, "Source"),
        (Self::P1080, "1080p"),
        (Self::P1440, "1440p"),
        (Self::P4k, "4K"),
    ];

    fn dimensions(self) -> Option<(u32, u32)> {
        match self {
            Self::Source => None,
            Self::P1080 => Some((1920, 1080)),
            Self::P1440 => Some((2560, 1440)),
            Self::P4k => Some((3840, 2160)),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum FrameRate {
    F24,
    #[default]
    F30,
    F60,
}

impl FrameRate {
    pub const ALL: [Self; 3] = [Self::F24, Self::F30, Self::F60];

    pub fn fps(self) -> u32 {
        match self {
            Self::F24 => 24,
            Self::F30 => 30,
            Self::F60 => 60,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Quality {
    Compact,
    Standard,
    High,
}

impl Quality {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Compact, "Compact"),
        (Self::Standard, "Standard"),
        (Self::High, "High"),
    ];
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RateControl {
    Quality(Quality),
    Bitrate(u32),
}

impl Default for RateControl {
    fn default() -> Self {
        Self::Bitrate(6000)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Preset {
    Compatible,
    Balanced,
    SmallFile,
}

impl Preset {
    pub const ALL: [(Self, &'static str); 3] = [
        (Self::Compatible, "Compatible"),
        (Self::Balanced, "Balanced"),
        (Self::SmallFile, "Small file"),
    ];

    pub fn apply(self, settings: &mut Settings) {
        (
            settings.codec,
            settings.resolution,
            settings.frame_rate,
            settings.rate_control,
        ) = match self {
            Self::Compatible => (
                Codec::H264,
                Resolution::P1080,
                FrameRate::F30,
                RateControl::Bitrate(6000),
            ),
            Self::Balanced => (
                Codec::Hevc,
                Resolution::P1440,
                FrameRate::F60,
                RateControl::Quality(Quality::Standard),
            ),
            Self::SmallFile => (
                Codec::Av1,
                Resolution::P1080,
                FrameRate::F30,
                RateControl::Quality(Quality::Compact),
            ),
        };
    }

    pub fn matches(self, settings: &Settings) -> bool {
        let mut preset = settings.clone();
        self.apply(&mut preset);
        preset == *settings
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Container {
    #[default]
    Matroska,
    Webm,
}

impl Container {
    pub const ALL: [(Self, &'static str); 2] = [(Self::Matroska, "Matroska"), (Self::Webm, "WebM")];

    pub fn extension(self) -> &'static str {
        match self {
            Self::Matroska => "mkv",
            Self::Webm => "webm",
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        match path.extension()?.to_str()? {
            "mkv" => Some(Self::Matroska),
            "webm" => Some(Self::Webm),
            _ => None,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Matroska => "Matroska",
            Self::Webm => "WebM",
        }
    }

    pub fn supports(self, codec: Codec) -> bool {
        self == Self::Matroska || matches!(codec, Codec::Av1 | Codec::Av110)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub encoder: EncoderChoice,
    pub codec: Codec,
    pub container: Container,
    pub resolution: Resolution,
    pub frame_rate: FrameRate,
    pub rate_control: RateControl,
    pub allow_software_fallback: bool,
    pub privacy_mask: bool,
}

impl Settings {
    pub fn target(&self, source_width: u32, source_height: u32) -> Target {
        let (width, height) = self
            .resolution
            .dimensions()
            .unwrap_or((source_width, source_height));
        Target {
            width,
            height,
            fps: self.frame_rate.fps(),
            rate_control: self.rate_control,
        }
    }

    pub fn preview(&self) -> Target {
        self.target(1920, 1080)
    }

    pub(crate) fn software_fallback(&self, width: u32, height: u32) -> Self {
        let mut compatible = self.clone();
        Preset::Compatible.apply(&mut compatible);
        if self.resolution == Resolution::Source && width <= 1920 && height <= 1080 {
            compatible.resolution = Resolution::Source;
        }
        if self.frame_rate == FrameRate::F24 {
            compatible.frame_rate = FrameRate::F24;
        }
        compatible.container = self.container;
        if self.container == Container::Webm {
            compatible.codec = Codec::Av1;
        }
        compatible.encoder = EncoderChoice::Software;
        compatible
    }

    pub fn estimated_mb_per_minute(&self) -> f64 {
        let target = self.preview();
        let kbps = match target.rate_control {
            RateControl::Bitrate(kbps) => f64::from(kbps),
            RateControl::Quality(quality) => {
                // An indicative 1080p30 reference for mixed desktop motion.
                // Constant-quality output depends on the content and encoder.
                let base = match quality {
                    Quality::Compact => 3000.,
                    Quality::Standard => 6000.,
                    Quality::High => 10000.,
                };
                let codec_scale = match self.codec {
                    Codec::H264 => 1.,
                    Codec::Hevc | Codec::Hevc10 => 0.75,
                    Codec::Av1 | Codec::Av110 => 0.65,
                };
                base * codec_scale
                    * f64::from(target.width)
                    * f64::from(target.height)
                    * f64::from(target.fps)
                    / (1920. * 1080. * 30.)
            }
        };
        kbps * 60. / 8000.
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub rate_control: RateControl,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Gpu {
    /// PCI render symlink when available. Render node names can change on reboot.
    pub id: String,
    pub name: String,
    pub node: String,
}

#[derive(Clone)]
pub struct Encoder {
    pub(crate) factory: gst::ElementFactory,
    pub gpu: Option<Gpu>,
    codec: Codec,
}

impl Encoder {
    pub fn name(&self) -> String {
        match &self.gpu {
            Some(gpu) => format!("Hardware · VA-API · {} ({})", gpu.name, gpu.node),
            None => format!("Software · {}", self.factory.name()),
        }
    }

    pub fn codec(&self) -> Codec {
        self.codec
    }

    pub fn factory_name(&self) -> String {
        self.factory.name().into()
    }

    pub(crate) fn chain(&self, target: Target, force_copy: bool, resize: bool) -> String {
        let (suffix, _, codec, profile) = self.codec.elements();
        let name = self.factory.name();
        let size = if resize {
            format!(
                ",width={},height={},pixel-aspect-ratio=1/1",
                target.width, target.height
            )
        } else {
            String::new()
        };
        let (convert, caps) = if self.gpu.is_some() && !force_copy {
            let prefix = name.strip_suffix(suffix).expect("VA encoder factory");
            (
                format!("{prefix}postproc name=video_convert add-borders={resize}"),
                "video/x-raw(memory:VAMemory)",
            )
        } else {
            (
                "videoconvertscale name=video_convert add-borders=true".to_owned(),
                "video/x-raw",
            )
        };
        let format = match (self.gpu.is_some(), self.codec.ten_bit()) {
            (true, true) => "P010_10LE",
            (true, false) => "NV12",
            (false, true) => "I420_10LE",
            (false, false) => "I420",
        };
        let options = self.rate_options(target.rate_control);
        let key_interval = target.fps;
        let keyframes = match (self.gpu.is_none(), self.codec) {
            (true, Codec::Av1) => format!("keyframe-max-dist={key_interval}"),
            (true, Codec::Av110) => format!(
                "intra-period-length={} intra-refresh-type=IDR",
                key_interval - 1
            ),
            _ => format!("key-int-max={key_interval}"),
        };
        format!(
            "{convert} ! {caps},format={format}{size} ! {name} name=encoder {options} {keyframes} ! video/x-{codec},profile={profile} ! {codec}parse name=video_parse"
        )
    }

    fn rate_options(&self, rate: RateControl) -> String {
        let h26x = match rate {
            RateControl::Quality(Quality::Compact) => 32,
            RateControl::Quality(Quality::Standard) => 25,
            RateControl::Quality(Quality::High) => 19,
            RateControl::Bitrate(_) => 0,
        };
        if self.gpu.is_some() {
            return match rate {
                RateControl::Bitrate(kbps) => format!("bitrate={kbps} rate-control=cbr"),
                RateControl::Quality(_) if matches!(self.codec, Codec::Av1 | Codec::Av110) => {
                    format!("rate-control=cqp qp={}", h26x * 4)
                }
                RateControl::Quality(_) => {
                    format!("rate-control=cqp qpi={h26x} qpp={h26x} qpb={h26x}")
                }
            };
        }
        if self.codec == Codec::Av1 {
            let rate = match rate {
                RateControl::Bitrate(kbps) => format!("end-usage=cbr target-bitrate={kbps}"),
                RateControl::Quality(_) => {
                    let quantizer = h26x + 7;
                    format!("end-usage=q min-quantizer={quantizer} max-quantizer={quantizer}")
                }
            };
            return format!("{rate} usage-profile=realtime cpu-used=9 lag-in-frames=0 threads=4");
        }
        let rate = match (self.codec, rate) {
            (Codec::Av1 | Codec::Av110, RateControl::Bitrate(kbps)) => {
                format!("target-bitrate={kbps}")
            }
            (Codec::Av1 | Codec::Av110, RateControl::Quality(_)) => format!("crf={}", h26x + 7),
            (Codec::Hevc | Codec::Hevc10, RateControl::Bitrate(kbps)) => {
                format!("bitrate={kbps} option-string=open-gop=0")
            }
            (_, RateControl::Bitrate(kbps)) => format!("bitrate={kbps}"),
            (Codec::H264, RateControl::Quality(_)) => format!("pass=qual quantizer={h26x}"),
            (Codec::Hevc | Codec::Hevc10, RateControl::Quality(_)) => {
                format!("option-string=crf={h26x}:open-gop=0")
            }
        };
        match self.codec {
            Codec::H264 => {
                format!("{rate} speed-preset=ultrafast tune=zerolatency cabac=true dct8x8=true")
            }
            Codec::Hevc | Codec::Hevc10 => {
                format!("{rate} speed-preset=ultrafast tune=zerolatency")
            }
            Codec::Av1 | Codec::Av110 => format!(
                "{rate} preset=11 level-of-parallelism=2 parameters-string=lookahead=0:hierarchical-levels=2:enable-tf=0"
            ),
        }
    }

    pub(crate) fn aligned_target(&self, target: Target) -> Result<Target> {
        let caps = self
            .factory
            .static_pad_templates()
            .iter()
            .find(|pad| pad.direction() == gst::PadDirection::Sink)
            .context("The encoder has no video input")?
            .caps();
        let input = caps
            .iter()
            .find(|caps| caps.name() == "video/x-raw")
            .context("The encoder has no raw video input")?;
        let align = |value: u32, axis: &str| -> Result<u32> {
            let range = input.get::<gst::IntRange<i32>>(axis).ok();
            let minimum = range.map_or(2, |range| range.min());
            let value = (i32::try_from(value)?
                .max(minimum)
                .checked_add(1)
                .context("Video dimension overflow")?)
                & !1;
            ensure!(
                range.is_none_or(|range| value <= range.max()),
                "{axis} exceeds encoder limits"
            );
            Ok(value as u32)
        };
        Ok(Target {
            width: align(target.width, "width")?,
            height: align(target.height, "height")?,
            ..target
        })
    }
}

fn va_encoders() -> impl Iterator<Item = gst::ElementFactory> {
    gst::ElementFactory::factories_with_type(gst::ElementFactoryType::ENCODER, gst::Rank::NONE)
        .into_iter()
        .filter(|factory| {
            let name = factory.name();
            factory.plugin_name().as_deref() == Some("va")
                && ["h264enc", "h265enc", "av1enc"].into_iter().any(|suffix| {
                    name.strip_suffix(suffix)
                        .is_some_and(|prefix| prefix == "va" || prefix.starts_with("varenderD"))
                })
        })
}

fn gpu(factory: &gst::ElementFactory) -> Option<Gpu> {
    let node = factory
        .create()
        .build()
        .ok()?
        .property::<String>("device-path");
    let canonical = fs::canonicalize(&node).ok()?;
    let id = fs::read_dir("/dev/dri/by-path")
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .find(|entry| {
            entry.file_name().to_string_lossy().ends_with("-render")
                && fs::canonicalize(entry.path()).is_ok_and(|path| path == canonical)
        })
        .map_or_else(
            || node.clone(),
            |entry| entry.path().to_string_lossy().into_owned(),
        );
    let display_name = factory.longname();
    let fallback = display_name
        .split_once(" Encoder in ")
        .map_or(display_name, |(_, name)| name)
        .split(" in renderD")
        .next()?;
    let name = amd_gpu_name(&canonical).unwrap_or_else(|| fallback.to_owned());
    Some(Gpu { id, name, node })
}

fn amd_gpu_name(render_node: &Path) -> Option<String> {
    let device = Path::new("/sys/class/drm")
        .join(render_node.file_name()?)
        .join("device");
    let read_id = |entry| {
        let value = fs::read_to_string(device.join(entry)).ok()?;
        u16::from_str_radix(value.trim().strip_prefix("0x")?, 16).ok()
    };
    if read_id("vendor")? != 0x1002 {
        return None;
    }
    let (model, revision) = (read_id("device")?, read_id("revision")?);
    let ids = fs::read_to_string("/usr/share/libdrm/amdgpu.ids").ok()?;
    let entries = ids.lines().filter_map(|line| {
        let mut fields = line.splitn(3, ',').map(str::trim);
        let id = u16::from_str_radix(fields.next()?, 16).ok()?;
        let rev = u16::from_str_radix(fields.next()?, 16).ok()?;
        let name = fields.next()?;
        (id == model).then_some((rev, name))
    });
    if let Some((_, exact)) = entries.clone().find(|&(rev, _)| rev == revision) {
        return Some(exact.to_owned());
    }
    let mut names = entries.map(|(_, name)| name);
    let first = names.next()?;
    names.all(|name| name == first).then(|| first.to_owned())
}

pub fn gpus() -> Result<Vec<Gpu>> {
    gst::init()?;
    let mut devices: Vec<_> = va_encoders().filter_map(|factory| gpu(&factory)).collect();
    devices.sort_by(|a, b| a.id.cmp(&b.id));
    devices.dedup_by(|a, b| a.id == b.id);
    Ok(devices)
}

pub fn prepare(settings: &Settings, target: Target, force_copy: bool) -> Result<(Encoder, Target)> {
    gst::init()?;
    ensure!(
        target.width > 0 && target.height > 0 && matches!(target.fps, 24 | 30 | 60),
        "Invalid recording target"
    );
    if let RateControl::Bitrate(kbps) = target.rate_control {
        ensure!(
            (500..=100_000).contains(&kbps),
            "Set a target bitrate between 500 and 100,000 kbps"
        );
    }
    ensure!(
        settings.container.supports(settings.codec),
        "WebM recording requires AV1"
    );
    let (suffix, software, _, _) = settings.codec.elements();
    let mut candidates: Vec<_> = if settings.encoder == EncoderChoice::Software {
        let factory = gst::ElementFactory::find(software)
            .with_context(|| format!("The GStreamer {software} software encoder is unavailable"))?;
        vec![Encoder {
            factory,
            gpu: None,
            codec: settings.codec,
        }]
    } else {
        va_encoders()
            .filter(|factory| factory.name().ends_with(suffix))
            .filter_map(|factory| {
                let gpu = gpu(&factory)?;
                if let EncoderChoice::Gpu(id) = &settings.encoder
                    && gpu.id != *id
                {
                    return None;
                }
                Some(Encoder {
                    factory,
                    gpu: Some(gpu),
                    codec: settings.codec,
                })
            })
            .collect()
    };
    candidates.sort_by_key(|candidate| {
        candidate
            .gpu
            .as_ref()
            .map(|gpu| (!gpu.name.contains("9070 XT"), gpu.id.clone()))
    });
    ensure!(
        !candidates.is_empty(),
        "No encoder on the selected GPU supports {}",
        settings.codec.label()
    );
    let mut failures = Vec::new();
    for encoder in candidates {
        match encoder.aligned_target(target).and_then(|aligned| {
            check(&encoder, aligned, force_copy)?;
            Ok(aligned)
        }) {
            Ok(aligned) => return Ok((encoder, aligned)),
            Err(error) => failures.push(format!("{}: {error:#}", encoder.name())),
        }
    }
    bail!(
        "{} at {}×{} · {} fps is unavailable. {}",
        settings.codec.label(),
        target.width,
        target.height,
        target.fps,
        failures.join(" · ")
    )
}

#[derive(PartialEq, Eq)]
struct ProbeKey {
    factory: String,
    codec: Codec,
    target: Target,
    force_copy: bool,
    files: Vec<FileVersion>,
}

#[derive(PartialEq, Eq)]
struct FileVersion {
    path: PathBuf,
    inode: u64,
    size: u64,
    modified: Option<std::time::SystemTime>,
}

fn file_version(path: impl AsRef<Path>) -> Option<FileVersion> {
    let path = path.as_ref();
    let metadata = fs::metadata(path).ok()?;
    Some(FileVersion {
        path: path.to_owned(),
        inode: metadata.ino(),
        size: metadata.len(),
        modified: metadata.modified().ok(),
    })
}

fn fingerprint(encoder: &Encoder) -> Vec<FileVersion> {
    let mut files = Vec::new();
    for factory in [
        encoder.factory.name().to_string(),
        format!("{}parse", encoder.codec.elements().2),
    ] {
        if let Some(plugin) =
            gst::ElementFactory::find(&factory).and_then(|factory| factory.plugin())
            && let Some(filename) = plugin.filename()
        {
            files.extend(file_version(filename));
        }
    }
    if let Some(gpu) = &encoder.gpu {
        files.extend(file_version(&gpu.node));
        files.extend(file_version(&gpu.id));
        if let Some(node) = Path::new(&gpu.node).file_name() {
            let sysfs = Path::new("/sys/class/drm").join(node).join("device");
            for entry in ["uevent", "driver", "driver/module/version"] {
                files.extend(file_version(sysfs.join(entry)));
            }
        }
        let search = std::env::var_os("LIBVA_DRIVERS_PATH").unwrap_or_else(|| {
            "/usr/lib/dri:/usr/lib64/dri:/usr/lib/x86_64-linux-gnu/dri:/usr/lib/aarch64-linux-gnu/dri".into()
        });
        for path in std::env::split_paths(&search) {
            let mut drivers: Vec<_> = fs::read_dir(path)
                .ok()
                .into_iter()
                .flatten()
                .flatten()
                .map(|entry| entry.path())
                .filter(|path| path.to_string_lossy().ends_with("_drv_video.so"))
                .collect();
            drivers.sort();
            files.extend(drivers.into_iter().filter_map(file_version));
        }
    }
    files
}

fn check(encoder: &Encoder, target: Target, force_copy: bool) -> Result<()> {
    // Keeping this cache in the process also invalidates it when Snapctl,
    // GStreamer, or the loaded drivers restart.
    static SUCCESSES: OnceLock<Mutex<Vec<ProbeKey>>> = OnceLock::new();
    let cache = SUCCESSES.get_or_init(Mutex::default);
    let key = ProbeKey {
        factory: encoder.factory_name(),
        codec: encoder.codec,
        target,
        force_copy,
        files: fingerprint(encoder),
    };
    if cache.lock().unwrap().contains(&key) {
        return Ok(());
    }
    let Target {
        width, height, fps, ..
    } = target;
    let chain = encoder.chain(target, force_copy, false);
    let description = format!(
        "videotestsrc num-buffers=8 pattern=smpte ! video/x-raw,format=I420,width={width},height={height},framerate={fps}/1 ! {chain} ! fakesink name=output sync=false"
    );
    let pipeline = gst::parse::launch(&description)?
        .downcast::<gst::Pipeline>()
        .map_err(|_| anyhow::anyhow!("Invalid encoder probe pipeline"))?;
    let result = (|| {
        let received = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let counter = received.clone();
        let sink = pipeline
            .by_name("output")
            .context("No probe output")?
            .static_pad("sink")
            .context("No probe sink pad")?;
        sink.add_probe(gst::PadProbeType::BUFFER, move |_, _| {
            counter.store(true, std::sync::atomic::Ordering::Relaxed);
            gst::PadProbeReturn::Ok
        });
        pipeline.set_state(gst::State::Playing)?;
        let bus = pipeline.bus().context("No probe message bus")?;
        let deadline = Instant::now() + Duration::from_secs(7);
        while let Some(message) = bus.timed_pop(gst::ClockTime::from_nseconds(
            deadline
                .saturating_duration_since(Instant::now())
                .as_nanos() as u64,
        )) {
            match message.view() {
                gst::MessageView::Error(error) => bail!("{}", error.error()),
                gst::MessageView::Eos(_) => {
                    ensure!(
                        received.load(std::sync::atomic::Ordering::Relaxed),
                        "The encoder produced no frames"
                    );
                    let caps = sink.current_caps().context("No parsed video format")?;
                    let format = caps.structure(0).context("No parsed video caps")?;
                    let bits = if encoder.codec.ten_bit() { 10 } else { 8 };
                    ensure!(
                        format.get::<&str>("profile").ok() == Some(encoder.codec.elements().3)
                            && format.get::<u32>("bit-depth-luma").ok() == Some(bits),
                        "The encoder returned a different profile or bit depth: {format}"
                    );
                    return Ok(());
                }
                _ => {}
            }
            if Instant::now() >= deadline {
                break;
            }
        }
        bail!("The encoder probe timed out")
    })();
    let _ = pipeline.set_state(gst::State::Null);
    result?;
    let mut cache = cache.lock().unwrap();
    if cache.len() >= 64 {
        cache.remove(0);
    }
    cache.push(key);
    Ok(())
}
