//! Selection coordinates are local to the approved frame and measured in source pixels.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FrameSize {
    pub width: u32,
    pub height: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub left: u32,
    pub top: u32,
    pub right: u32,
    pub bottom: u32,
}

impl Region {
    pub fn whole(size: FrameSize) -> Self {
        Self {
            left: 0,
            top: 0,
            right: size.width,
            bottom: size.height,
        }
    }

    /// The right and bottom edges are exclusive.
    pub fn between(first: (u32, u32), second: (u32, u32)) -> Self {
        Self {
            left: first.0.min(second.0),
            top: first.1.min(second.1),
            right: first.0.max(second.0),
            bottom: first.1.max(second.1),
        }
    }

    pub fn width(self) -> u32 {
        self.right.saturating_sub(self.left)
    }

    pub fn height(self) -> u32 {
        self.bottom.saturating_sub(self.top)
    }

    pub fn fits(self, size: FrameSize) -> bool {
        self.width() > 0
            && self.height() > 0
            && self.right <= size.width
            && self.bottom <= size.height
    }

    pub fn nudge(self, dx: i32, dy: i32, size: FrameSize) -> Self {
        let width = self.width();
        let height = self.height();
        let left = self
            .left
            .saturating_add_signed(dx)
            .min(size.width.saturating_sub(width));
        let top = self
            .top
            .saturating_add_signed(dy)
            .min(size.height.saturating_sub(height));
        Self {
            left,
            top,
            right: left + width,
            bottom: top + height,
        }
    }

    pub fn resize(self, dx: i32, dy: i32, size: FrameSize) -> Self {
        Self {
            right: self
                .right
                .saturating_add_signed(dx)
                .max(self.left + 1)
                .min(size.width),
            bottom: self
                .bottom
                .saturating_add_signed(dy)
                .max(self.top + 1)
                .min(size.height),
            ..self
        }
    }

    pub fn padding_to_even(self) -> (u32, u32) {
        (self.width() % 2, self.height() % 2)
    }
}

/// The position and uniform scale of the displayed frame in logical UI coordinates.
#[derive(Clone, Copy)]
pub struct FrameView {
    pub x: f32,
    pub y: f32,
    pub scale: f32,
    pub size: FrameSize,
}

impl FrameView {
    pub fn pixel(self, x: f32, y: f32) -> (u32, u32) {
        let local = |screen: f32, origin: f32, limit: u32| {
            ((screen - origin) / self.scale)
                .round()
                .clamp(0., limit as f32) as u32
        };
        (
            local(x, self.x, self.size.width),
            local(y, self.y, self.size.height),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fractional_display_preview_with_negative_origin_keeps_odd_crop_exact() {
        let size = FrameSize {
            width: 1920,
            height: 1080,
        };
        let view = FrameView {
            x: -1500.,
            y: -300.,
            scale: 0.625,
            size,
        };
        let selection =
            Region::between(view.pixel(-1437.5, -250.), view.pixel(-1374.375, -200.625));
        assert_eq!(
            selection,
            Region {
                left: 100,
                top: 80,
                right: 201,
                bottom: 159
            }
        );
        assert!(selection.fits(size));
        assert_eq!(selection.padding_to_even(), (1, 1));
    }

    #[test]
    fn portrait_frame_nudges_and_resizes_within_the_source() {
        let size = FrameSize {
            width: 1080,
            height: 1920,
        };
        let region = Region::between((10, 1890), (29, 1919)).nudge(-50, 50, size);
        assert_eq!(
            region,
            Region {
                left: 0,
                top: 1891,
                right: 19,
                bottom: 1920
            }
        );
        let resized = region.resize(-50, 30, size);
        assert_eq!((resized.width(), resized.height()), (1, 29));
        assert!(resized.fits(size));
    }
}
