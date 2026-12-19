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
    io::Write,
    path::PathBuf,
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

#[derive(Clone, Copy, Default, Serialize, Deserialize)]
pub enum Format {
    #[default]
    Png,
    Jpeg,
    WebP,
    Avif,
}

impl Format {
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
        let data = arboard::ImageData {
            width: pixels.width() as usize,
            height: pixels.height() as usize,
            bytes: pixels.into_raw().into(),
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
    copied: Option<Result<()>>,
    saved: Option<Result<PathBuf>>,
}

impl Delivery {
    pub fn message(self) -> String {
        let copy = self.copied.map(|result| match result {
            Ok(()) => "Copied PNG".to_string(),
            Err(error) => format!("Could not copy PNG. {error}"),
        });
        let save = self.saved.map(|result| match result {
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
    let png = std::fs::read(path).context("Read captured PNG")?;
    Ok(Delivery {
        copied: (settings.destination != Destination::Save).then(|| clipboard.copy(&png)),
        saved: (settings.destination != Destination::Copy).then(|| save(&png, settings)),
    })
}

fn save(png: &[u8], settings: &Settings) -> Result<PathBuf> {
    let folder = settings.output_folder();
    std::fs::create_dir_all(&folder).with_context(|| format!("Open {}", folder.display()))?;
    let timestamp = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();
    let path = folder.join(format!(
        "Snapctl-{timestamp}.{}",
        settings.format.extension()
    ));
    let mut file = tempfile::NamedTempFile::new_in(&folder)?;
    settings.format.write(png, &mut file)?;
    file.flush()?;
    file.persist_noclobber(&path)?;
    Ok(path)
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
