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
            Self::Av1 | Self::Av110 => ("av1enc", "svtav1enc", "av1", "main"),
        }
    }

    fn ten_bit(self) -> bool {
        matches!(self, Self::Hevc10 | Self::Av110)
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub encoder: EncoderChoice,
    pub codec: Codec,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Target {
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub bitrate: u32,
}

impl Target {
    pub const PREVIEW: Self = Self {
        width: 1920,
        height: 1080,
        fps: 30,
        bitrate: 6000,
    };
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
            Some(gpu) => format!("VA-API · {} ({})", gpu.name, gpu.node),
            None => format!("Software · {}", self.factory.name()),
        }
    }

    pub fn factory_name(&self) -> String {
        self.factory.name().into()
    }

    pub(crate) fn chain(&self, bitrate: u32, force_copy: bool) -> String {
        let (suffix, _, codec, profile) = self.codec.elements();
        let name = self.factory.name();
        let (convert, options) = if self.gpu.is_some() {
            let format = if self.codec.ten_bit() {
                "P010_10LE"
            } else {
                "NV12"
            };
            let convert = if force_copy {
                format!("videoconvert ! video/x-raw,format={format}")
            } else {
                let prefix = name.strip_suffix(suffix).expect("VA encoder factory");
                format!("{prefix}postproc ! video/x-raw(memory:VAMemory),format={format}")
            };
            (convert, format!("bitrate={bitrate}"))
        } else {
            let format = if self.codec.ten_bit() {
                "I420_10LE"
            } else {
                "I420"
            };
            let options = match self.codec {
                Codec::H264 => format!(
                    "bitrate={bitrate} speed-preset=ultrafast tune=zerolatency cabac=true dct8x8=true"
                ),
                Codec::Hevc | Codec::Hevc10 => {
                    format!("bitrate={bitrate} speed-preset=ultrafast tune=zerolatency")
                }
                Codec::Av1 | Codec::Av110 => format!("target-bitrate={bitrate} preset=12"),
            };
            (
                format!("videoconvert ! video/x-raw,format={format}"),
                options,
            )
        };
        format!(
            "{convert} ! {name} name=encoder {options} ! video/x-{codec},profile={profile} ! {codec}parse"
        )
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
        target.width > 0 && target.height > 0 && target.fps > 0 && target.bitrate > 0,
        "Invalid recording target"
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
        width,
        height,
        fps,
        bitrate,
    } = target;
    let chain = encoder.chain(bitrate, force_copy);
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
