use anyhow::{Context, Result};
use cosmic_text::{Attrs, Buffer, Color, Family, FontSystem, Metrics, Shaping, SwashCache};
use image::{ImageEncoder, Pixel, Rgba, RgbaImage, imageops};
use snapctl_core::region::{FrameSize, Region};

pub type Point = (u32, u32);

#[derive(Clone)]
pub enum Mark {
    Crop(Region),
    Arrow(Point, Point),
    Highlight(Region),
    Redact(Region),
    Text(Point, String),
    Step(Point, u32),
}

pub fn area(image: &RgbaImage, marks: &[Mark]) -> Region {
    marks
        .iter()
        .rev()
        .find_map(|mark| {
            if let Mark::Crop(region) = mark {
                Some(*region)
            } else {
                None
            }
        })
        .unwrap_or_else(|| {
            Region::whole(FrameSize {
                width: image.width(),
                height: image.height(),
            })
        })
}

pub fn png(image: &RgbaImage, marks: &[Mark]) -> Result<Vec<u8>> {
    encode(&flatten(image, marks))
}

fn encode(pixels: &RgbaImage) -> Result<Vec<u8>> {
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            pixels.as_raw(),
            pixels.width(),
            pixels.height(),
            image::ExtendedColorType::Rgba8,
        )
        .context("Encode flattened screenshot")?;
    Ok(png)
}

pub(super) fn flatten(image: &RgbaImage, marks: &[Mark]) -> RgbaImage {
    let mut pixels = image.clone();
    let frame = FrameSize {
        width: pixels.width(),
        height: pixels.height(),
    };
    let stroke = (pixels.width().min(pixels.height()) as f32 * 0.006).clamp(2., 15.);
    let ink = Rgba([226, 58, 63, 255]);
    let mut fonts = None;
    for mark in marks {
        match mark {
            Mark::Crop(_) | Mark::Redact(_) => {}
            Mark::Highlight(region) => fill(&mut pixels, *region, Rgba([255, 215, 38, 108])),
            Mark::Arrow(start, end) => {
                let start = (start.0 as f32, start.1 as f32);
                let end = (end.0 as f32, end.1 as f32);
                let dx = end.0 - start.0;
                let dy = end.1 - start.1;
                let length = dx.hypot(dy);
                if length < 1. {
                    continue;
                }
                line(&mut pixels, start, end, stroke, ink);
                let back = (stroke * 4.).min(length * 0.65);
                let (nx, ny) = (dx / length, dy / length);
                let head = (end.0 - nx * back, end.1 - ny * back);
                for side in [-1., 1.] {
                    let tip = (
                        head.0 - side * ny * back * 0.52,
                        head.1 + side * nx * back * 0.52,
                    );
                    line(&mut pixels, end, tip, stroke, ink);
                }
            }
            Mark::Text(at, text) => {
                let fonts = fonts.get_or_insert_with(Text::new);
                let size = (stroke * 5.5).max(18.);
                fonts.paint(&mut pixels, *at, text, size, false);
            }
            Mark::Step(at, step) => {
                let diameter = (stroke * 7.).max(27.);
                let center = (at.0 as f32 + diameter / 2., at.1 as f32 + diameter / 2.);
                line(&mut pixels, center, center, diameter, ink);
                let fonts = fonts.get_or_insert_with(Text::new);
                fonts.paint(&mut pixels, *at, &step.to_string(), diameter * 0.67, true);
            }
        }
    }
    // Redaction must cover every lower layer and fully replace alpha as well as color.
    for mark in marks {
        if let Mark::Redact(region) = mark {
            for y in region.top..region.bottom.min(frame.height) {
                for x in region.left..region.right.min(frame.width) {
                    pixels.put_pixel(x, y, Rgba([0, 0, 0, 255]));
                }
            }
        }
    }
    let crop = area(image, marks);
    if crop == Region::whole(frame) || !crop.fits(frame) {
        pixels
    } else {
        imageops::crop_imm(&pixels, crop.left, crop.top, crop.width(), crop.height()).to_image()
    }
}

fn fill(image: &mut RgbaImage, region: Region, color: Rgba<u8>) {
    for y in region.top..region.bottom.min(image.height()) {
        for x in region.left..region.right.min(image.width()) {
            image.get_pixel_mut(x, y).blend(&color);
        }
    }
}

fn line(image: &mut RgbaImage, start: (f32, f32), end: (f32, f32), width: f32, ink: Rgba<u8>) {
    let radius = width * 0.5;
    let left = (start.0.min(end.0) - radius - 1.).floor().max(0.) as u32;
    let top = (start.1.min(end.1) - radius - 1.).floor().max(0.) as u32;
    let right = ((start.0.max(end.0) + radius + 1.).ceil() as u32).min(image.width());
    let bottom = ((start.1.max(end.1) + radius + 1.).ceil() as u32).min(image.height());
    let (dx, dy) = (end.0 - start.0, end.1 - start.1);
    let length2 = dx * dx + dy * dy;
    for y in top..bottom {
        for x in left..right {
            let (ax, ay) = (x as f32 + 0.5 - start.0, y as f32 + 0.5 - start.1);
            let along = if length2 > 0. {
                ((ax * dx + ay * dy) / length2).clamp(0., 1.)
            } else {
                0.
            };
            let distance = (ax - along * dx).hypot(ay - along * dy);
            let alpha = (radius + 0.5 - distance).clamp(0., 1.);
            if alpha > 0. {
                image.get_pixel_mut(x, y).blend(&Rgba([
                    ink[0],
                    ink[1],
                    ink[2],
                    (alpha * 255.).round() as u8,
                ]));
            }
        }
    }
}

struct Text {
    fonts: FontSystem,
    cache: SwashCache,
}

impl Text {
    fn new() -> Self {
        let mut fonts = FontSystem::new();
        fonts
            .db_mut()
            .load_font_data(include_bytes!("../../assets/fonts/IBMPlexSans-SemiBold.ttf").to_vec());
        Self {
            fonts,
            cache: SwashCache::new(),
        }
    }

    fn paint(&mut self, image: &mut RgbaImage, at: Point, text: &str, size: f32, step: bool) {
        let width = if step {
            size / 0.67
        } else {
            image.width().saturating_sub(at.0) as f32
        };
        let line_height = if step { width } else { size * 1.25 };
        let mut buffer = Buffer::new(&mut self.fonts, Metrics::new(size, line_height));
        let mut buffer = buffer.borrow_with(&mut self.fonts);
        buffer.set_size(Some(width), None);
        buffer.set_text(
            text,
            &Attrs::new().family(Family::Name("IBM Plex Sans")),
            Shaping::Advanced,
            None,
        );
        buffer.shape_until_scroll(true);
        let aligned = if step {
            let text_width = buffer.layout_runs().next().map_or(width, |run| run.line_w);
            (width - text_width).max(0.) / 2.
        } else {
            0.
        };
        buffer.draw(
            &mut self.cache,
            Color::rgb(255, 255, 255),
            |x, y, w, h, color| {
                let x = i64::from(at.0) + i64::from(x) + aligned.round() as i64;
                let y = i64::from(at.1) + i64::from(y);
                if x < 0 || y < 0 {
                    return;
                }
                let tone = Rgba([color.r(), color.g(), color.b(), color.a()]);
                for row in y as u32..(y as u32).saturating_add(h).min(image.height()) {
                    for col in x as u32..(x as u32).saturating_add(w).min(image.width()) {
                        if !step
                            && let Some(shadow) = image
                                .get_pixel_mut_checked(col.saturating_add(1), row.saturating_add(1))
                        {
                            shadow.blend(&Rgba([0, 0, 0, color.a()]));
                        }
                        image.get_pixel_mut(col, row).blend(&tone);
                    }
                }
            },
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn markup_is_flattened_and_the_master_is_preserved() -> Result<()> {
        let image = RgbaImage::from_pixel(160, 120, Rgba([40, 75, 95, 255]));
        let bounds = Region::between((20, 10), (145, 110));
        let marks = [
            Mark::Highlight(Region::between((25, 25), (58, 46))),
            Mark::Arrow((40, 49), (135, 51)),
            Mark::Step((28, 63), 1),
            Mark::Text((70, 68), "Set up".to_owned()),
            Mark::Crop(bounds),
        ];
        let bytes = png(&image, &marks)?;
        let output = image::load_from_memory(&bytes)?.into_rgba8();
        assert_eq!(output.dimensions(), (125, 100));
        assert_ne!(output.get_pixel(5, 15), image.get_pixel(25, 25));
        assert_ne!(output.get_pixel(70, 40), image.get_pixel(90, 50));
        assert!(
            output
                .rows()
                .skip(60)
                .flat_map(|row| row.skip(50))
                .any(|pixel| *pixel == Rgba([255, 255, 255, 255]))
        );
        assert!(
            image
                .pixels()
                .all(|pixel| *pixel == Rgba([40, 75, 95, 255]))
        );
        Ok(())
    }
    #[test]
    fn redaction_replaces_pixels_and_alpha_and_emits_no_embedded_original() -> Result<()> {
        let original = RgbaImage::from_fn(32, 32, |x, y| Rgba([x as u8 * 7, y as u8 * 7, 161, 40]));
        let start = Region::between((7, 3), (24, 19));
        let crop = Region::between((4, 1), (28, 23));
        let png = png(
            &original,
            &[
                Mark::Redact(start),
                Mark::Highlight(start),
                Mark::Arrow((4, 8), (26, 8)),
                Mark::Crop(crop),
            ],
        )?;
        let exported = image::load_from_memory(&png)?.into_rgba8();
        for y in start.top..start.bottom {
            for x in start.left..start.right {
                assert_eq!(
                    *exported.get_pixel(x - crop.left, y - crop.top),
                    Rgba([0, 0, 0, 255])
                );
            }
        }
        assert_eq!(
            *exported.get_pixel(0, 0),
            *original.get_pixel(crop.left, crop.top)
        );
        assert_eq!(*original.get_pixel(7, 3), Rgba([49, 21, 161, 40]));
        let mut offset = 8;
        while offset < png.len() {
            let size = u32::from_be_bytes(png[offset..offset + 4].try_into().unwrap()) as usize;
            assert!(matches!(
                &png[offset + 4..offset + 8],
                b"IHDR" | b"IDAT" | b"IEND"
            ));
            offset += size + 12;
        }
        assert_eq!(offset, png.len());
        Ok(())
    }
}
