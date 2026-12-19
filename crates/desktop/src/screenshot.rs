use anyhow::{Context, Result, ensure};
use arboard::SetExtLinux;
use gpui::Global;
use image::{
    ExtendedColorType, ImageEncoder, ImageFormat,
    codecs::{avif::AvifEncoder, jpeg::JpegEncoder, webp::WebPEncoder},
};
use serde::{Deserialize, Serialize};
use snapctl_capture::{LinuxOptions, Request};
use std::{
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
    time::SystemTime,
};

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum Destination {
    Copy,
    #[default]
    Save,
    Both,
}

#[derive(Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum NameTemplate {
    #[default]
    Timestamp,
    DateTime,
    Sequence,
}

impl NameTemplate {
    pub fn filename(self, captured: SystemTime, number: u32, format: Format) -> String {
        let extension = format.extension();
        let stem = match self {
            Self::Timestamp => captured
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .to_string(),
            Self::DateTime => chrono::DateTime::<chrono::Utc>::from(captured)
                .format("%Y-%m-%d_%H-%M-%S")
                .to_string(),
            Self::Sequence => return format!("Snapctl-{number:04}.{extension}"),
        };
        if number == 1 {
            format!("Snapctl-{stem}.{extension}")
        } else {
            format!("Snapctl-{stem}-{number}.{extension}")
        }
    }
}

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Png,
    Jpeg,
    WebP,
    Avif,
}

impl Format {
    pub fn for_path(self, path: &mut PathBuf) -> Result<Self> {
        Ok(
            match path.extension().and_then(|extension| extension.to_str()) {
                None => {
                    path.set_extension(self.extension());
                    self
                }
                Some(extension) => match extension.to_ascii_lowercase().as_str() {
                    "png" => Self::Png,
                    "jpg" | "jpeg" => Self::Jpeg,
                    "webp" => Self::WebP,
                    "avif" => Self::Avif,
                    _ => anyhow::bail!("Choose a PNG, JPEG, WebP or AVIF extension"),
                },
            },
        )
    }

    pub fn next(self) -> Self {
        match self {
            Self::Png => Self::Jpeg,
            Self::Jpeg => Self::WebP,
            Self::WebP => Self::Avif,
            Self::Avif => Self::Png,
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::Png => "PNG",
            Self::Jpeg => "JPEG",
            Self::WebP => "WebP",
            Self::Avif => "AVIF",
        }
    }

    pub fn extension(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Jpeg => "jpg",
            Self::WebP => "webp",
            Self::Avif => "avif",
        }
    }

    fn write(self, png: &[u8], file: &mut impl Write) -> Result<()> {
        if matches!(self, Self::Png) {
            return Ok(file.write_all(png)?);
        }
        let decoded = image::load_from_memory_with_format(png, ImageFormat::Png)?.into_rgba8();
        let (width, height) = decoded.dimensions();
        match self {
            Self::Jpeg => {
                // JPEG has no alpha channel. Composite against white before encoding.
                let rgb: Vec<u8> = decoded
                    .pixels()
                    .flat_map(|pixel| {
                        let [r, g, b, alpha] = pixel.0;
                        let alpha = u16::from(alpha);
                        [r, g, b].map(|c| {
                            ((u16::from(c) * alpha + 255 * (255 - alpha) + 127) / 255) as u8
                        })
                    })
                    .collect();
                JpegEncoder::new_with_quality(file, 92).write_image(
                    &rgb,
                    width,
                    height,
                    ExtendedColorType::Rgb8,
                )?;
            }
            Self::WebP => WebPEncoder::new_lossless(file).write_image(
                &decoded,
                width,
                height,
                ExtendedColorType::Rgba8,
            )?,
            Self::Avif => AvifEncoder::new_with_speed_quality(file, 7, 88)
                .with_num_threads(Some(2))
                .write_image(&decoded, width, height, ExtendedColorType::Rgba8)?,
            Self::Png => unreachable!(),
        }
        Ok(())
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct Settings {
    pub destination: Destination,
    pub format: Format,
    pub folder: Option<PathBuf>,
    pub name_template: NameTemplate,
}

pub fn choose_folder(cx: &gpui::App) -> impl Future<Output = Result<Option<PathBuf>>> + use<> {
    let pick = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: false,
        directories: true,
        multiple: false,
        prompt: Some("Choose screenshot folder".into()),
    });
    async move { Ok(pick.await??.and_then(|paths| paths.into_iter().next())) }
}

impl Global for Settings {}

impl Settings {
    fn path() -> Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .context("No configuration directory")?;
        Ok(config.join("snapctl/screenshots.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| match std::fs::read(path) {
                Ok(data) => Ok(serde_json::from_slice(&data)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                Err(error) => Err(error.into()),
            })
            .unwrap_or_else(|error| {
                eprintln!("Snapctl screenshot settings. {error:#}");
                Self::default()
            })
    }

    pub fn save(&self) -> Result<()> {
        let path = Self::path()?;
        let dir = path.parent().context("No configuration parent")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, self)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }

    pub fn output_folder(&self) -> PathBuf {
        self.folder
            .clone()
            .unwrap_or_else(crate::bar::capture_folder)
    }
}

#[derive(Clone, Default)]
pub struct ImageClipboard(Arc<Mutex<Option<arboard::Clipboard>>>);

impl Global for ImageClipboard {}

impl ImageClipboard {
    pub fn copy(&self, png: &[u8]) -> Result<()> {
        let pixels = image::load_from_memory_with_format(png, ImageFormat::Png)?.into_rgba8();
        self.copy_pixels(&pixels)
    }

    fn copy_pixels(&self, pixels: &image::RgbaImage) -> Result<()> {
        let data = arboard::ImageData {
            width: pixels.width() as usize,
            height: pixels.height() as usize,
            bytes: pixels.as_raw().as_slice().into(),
        };
        // Keep the native clipboard owner alive after publishing the image.
        let mut current = self
            .0
            .lock()
            .map_err(|_| anyhow::anyhow!("Clipboard is unavailable"))?;
        if current.is_none() {
            *current = Some(arboard::Clipboard::new()?);
        }
        current
            .as_mut()
            .unwrap()
            .set()
            .exclude_from_history()
            .image(data)?;
        Ok(())
    }
}

pub struct Delivery {
    pub png: Arc<[u8]>,
    pub thumbnail: Arc<gpui::RenderImage>,
    pub dimensions: (u32, u32),
    pub settings: Settings,
    pub captured_at: SystemTime,
    copied: Option<Result<()>>,
    saved: Option<Result<PathBuf>>,
}

impl Delivery {
    pub fn saved_path(&self) -> Option<PathBuf> {
        self.saved.as_ref()?.as_ref().ok().cloned()
    }

    pub fn failed_to_save(&self) -> bool {
        self.saved.as_ref().is_some_and(Result::is_err)
    }

    pub fn failed(&self) -> bool {
        self.failed_to_save() || self.copied.as_ref().is_some_and(Result::is_err)
    }

    pub fn message(&self) -> String {
        let copy = self.copied.as_ref().map(|result| match result {
            Ok(()) => "Copied PNG".to_string(),
            Err(error) => format!("Could not copy PNG. {error}"),
        });
        let save = self.saved.as_ref().map(|result| match result {
            Ok(path) => format!("Saved to {}", path.display()),
            Err(error) => format!("Could not save screenshot. {error}"),
        });
        copy.into_iter().chain(save).collect::<Vec<_>>().join(" · ")
    }
}

pub fn capture(
    request: Request,
    options: LinuxOptions<'_>,
    settings: &Settings,
    clipboard: &ImageClipboard,
) -> Result<Delivery> {
    ensure!(
        request.seconds.is_none(),
        "A screenshot request is required"
    );
    let scratch = tempfile::tempdir()?;
    let path = scratch.path().join("screenshot.png");
    request.capture_linux(&path, options)?;
    let captured_at = SystemTime::now();
    let png = std::fs::read(path).context("Read captured PNG")?;
    let pixels = image::load_from_memory_with_format(&png, ImageFormat::Png)?.into_rgba8();
    let dimensions = pixels.dimensions();
    let copied =
        (settings.destination != Destination::Save).then(|| clipboard.copy_pixels(&pixels));
    let mut preview = if pixels.width() > 1280 || pixels.height() > 1280 {
        image::DynamicImage::ImageRgba8(pixels)
            .thumbnail(1280, 1280)
            .into_rgba8()
    } else {
        pixels
    };
    for pixel in preview.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    let thumbnail = Arc::new(gpui::RenderImage::new([image::Frame::new(preview)]));
    Ok(Delivery {
        copied,
        saved: (settings.destination != Destination::Copy)
            .then(|| save(&png, settings, captured_at)),
        png: png.into(),
        thumbnail,
        dimensions,
        settings: settings.clone(),
        captured_at,
    })
}

pub fn save_as(png: &[u8], mut path: PathBuf, format: Format) -> Result<PathBuf> {
    let chosen_extension = path.extension().is_some();
    let format = format.for_path(&mut path)?;
    let file = encode_to(png, &path, format)?;
    if chosen_extension {
        file.persist(&path)?;
    } else {
        file.persist_noclobber(&path)?;
    }
    Ok(path)
}

fn encode_to(png: &[u8], path: &Path, format: Format) -> Result<tempfile::NamedTempFile> {
    let folder = path.parent().context("No screenshot destination folder")?;
    let mut file = tempfile::NamedTempFile::new_in(folder)?;
    format.write(png, &mut file)?;
    file.flush()?;
    Ok(file)
}

pub fn save(png: &[u8], settings: &Settings, captured_at: SystemTime) -> Result<PathBuf> {
    let folder = settings.output_folder();
    std::fs::create_dir_all(&folder).with_context(|| format!("Open {}", folder.display()))?;
    let mut file = tempfile::NamedTempFile::new_in(&folder)
        .with_context(|| format!("Write to {}", folder.display()))?;
    settings.format.write(png, &mut file)?;
    file.flush()?;
    for number in 1..=u32::MAX {
        let name = settings
            .name_template
            .filename(captured_at, number, settings.format);
        let path = folder.join(name);
        match file.persist_noclobber(&path) {
            Ok(_) => return Ok(path),
            Err(failed) if failed.error.kind() == ErrorKind::AlreadyExists => file = failed.file,
            Err(failed) => {
                return Err(failed.error).with_context(|| format!("Save to {}", path.display()));
            }
        }
    }
    anyhow::bail!("No available screenshot filename in {}", folder.display())
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{Rgba, RgbaImage, codecs::png::PngEncoder};

    fn fixture() -> Result<(RgbaImage, Vec<u8>)> {
        let pixels = RgbaImage::from_fn(101, 79, |x, _| {
            Rgba(match x {
                0..=32 => [217, 34, 52, 255],
                33..=65 => [40, 213, 92, 128],
                _ => [39, 55, 227, 0],
            })
        });
        let mut png = Vec::new();
        PngEncoder::new(&mut png).write_image(
            &pixels,
            pixels.width(),
            pixels.height(),
            ExtendedColorType::Rgba8,
        )?;
        Ok((pixels, png))
    }

    #[test]
    fn same_second_saves_get_distinct_names_without_replacing_files() -> Result<()> {
        let (_, png) = fixture()?;
        let root = tempfile::tempdir()?;
        let settings = Settings {
            folder: Some(root.path().to_owned()),
            name_template: NameTemplate::DateTime,
            ..Settings::default()
        };
        let date = SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_000);
        let first = root.path().join("Snapctl-2023-11-14_22-13-20.png");
        std::fs::write(&first, b"existing file")?;
        let concurrent = std::thread::scope(|scope| -> Result<_> {
            let earlier = scope.spawn(|| save(&png, &settings, date));
            let later = save(&png, &settings, date)?;
            Ok([earlier.join().unwrap()?, later])
        })?;
        assert_eq!(std::fs::read(first)?, b"existing file");
        assert_ne!(concurrent[0], concurrent[1]);
        for path in concurrent {
            assert_eq!(std::fs::read(path)?, png);
        }
        Ok(())
    }

    #[test]
    fn screenshot_can_be_saved_elsewhere_after_its_folder_becomes_unwritable() -> Result<()> {
        let (_, png) = fixture()?;
        let root = tempfile::tempdir()?;
        let blocked = root.path().join("blocked");
        std::fs::write(&blocked, b"a file at the configured folder path")?;
        let mut settings = Settings {
            folder: Some(blocked.clone()),
            name_template: NameTemplate::Sequence,
            ..Settings::default()
        };
        let date = SystemTime::now();
        assert!(save(&png, &settings, date).is_err());
        settings.folder = Some(root.path().join("alternate"));
        let recovered = save(&png, &settings, date)?;
        assert_eq!(recovered.file_name().unwrap(), "Snapctl-0001.png");
        assert_eq!(std::fs::read(recovered)?, png);
        assert_eq!(
            std::fs::read(blocked)?,
            b"a file at the configured folder path"
        );
        Ok(())
    }

    #[test]
    fn png_and_webp_round_trip_and_jpeg_composites_transparent_pixels() -> Result<()> {
        let (pixels, png) = fixture()?;
        for (format, decoder) in [
            (Format::Png, ImageFormat::Png),
            (Format::WebP, ImageFormat::WebP),
        ] {
            let mut output = Vec::new();
            format.write(&png, &mut output)?;
            assert_eq!(
                image::load_from_memory_with_format(&output, decoder)?.into_rgba8(),
                pixels
            );
        }
        let mut jpeg = Vec::new();
        Format::Jpeg.write(&png, &mut jpeg)?;
        let decoded = image::load_from_memory_with_format(&jpeg, ImageFormat::Jpeg)?.into_rgb8();
        assert_eq!(decoded.dimensions(), pixels.dimensions());
        for (x, expected) in [(16, [217, 34, 52]), (49, [147, 234, 173]), (82, [255; 3])] {
            for (actual, expected) in decoded.get_pixel(x, 35).0.into_iter().zip(expected) {
                assert!(
                    actual.abs_diff(expected) <= 4,
                    "JPEG channel {actual}, expected {expected}"
                );
            }
        }
        Ok(())
    }

    #[test]
    #[ignore = "requires the independent libavif avifdec tool"]
    fn avif_preserves_color_and_alpha_in_libavif() -> Result<()> {
        let (pixels, png) = fixture()?;
        let folder = tempfile::tempdir()?;
        let encoded = folder.path().join("shot.avif");
        let decoded = folder.path().join("decoded.png");
        Format::Avif.write(&png, &mut std::fs::File::create(&encoded)?)?;
        let result = std::process::Command::new("avifdec")
            .arg(&encoded)
            .arg(&decoded)
            .output()?;
        ensure!(
            result.status.success(),
            "{}",
            String::from_utf8_lossy(&result.stderr)
        );
        let decoded = image::open(decoded)?.into_rgba8();
        assert_eq!(decoded.dimensions(), pixels.dimensions());
        for x in [16, 49, 82] {
            let actual = decoded.get_pixel(x, 35).0;
            let expected = pixels.get_pixel(x, 35).0;
            assert!(actual[3].abs_diff(expected[3]) <= 2);
            if expected[3] != 0 {
                for (actual, expected) in actual[..3].iter().zip(&expected[..3]) {
                    assert!(
                        actual.abs_diff(*expected) <= 8,
                        "AVIF channel {actual}, expected {expected}"
                    );
                }
            }
        }
        Ok(())
    }
}
