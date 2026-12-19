use gpui::{App, Global, Hsla, Rgba, rgb};

pub const THEME_ACCENT: u32 = 0xf59e0b;
pub const DEFAULT_ACCENT: u32 = 0xe5484d;

#[cfg(any(target_os = "linux", test))]
pub const SWATCHES: [(&str, u32); 8] = [
    ("Blue", 0x3478f6),
    ("Purple", 0x9b59d0),
    ("Pink", 0xe0569e),
    ("Red", DEFAULT_ACCENT),
    ("Orange", 0xf08c2c),
    ("Yellow", 0xe7b416),
    ("Green", 0x3fa94f),
    ("Graphite", 0x8e8e93),
];

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub enum Accent {
    #[default]
    Default,
    Theme,
    Desktop,
    Custom(u32),
}

#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub enum Tint {
    #[default]
    Theme,
    Neutral,
    Blue,
    Violet,
    Green,
    Teal,
    Red,
    Brown,
}

impl Tint {
    #[cfg(any(target_os = "linux", test))]
    pub const CHOICES: [(&str, Self); 8] = [
        ("Theme’s own", Self::Theme),
        ("Neutral", Self::Neutral),
        ("Blue", Self::Blue),
        ("Violet", Self::Violet),
        ("Green", Self::Green),
        ("Teal", Self::Teal),
        ("Red", Self::Red),
        ("Brown", Self::Brown),
    ];

    fn hue(self) -> Option<f32> {
        match self {
            Self::Theme | Self::Neutral => None,
            Self::Blue => Some(220.),
            Self::Violet => Some(265.),
            Self::Green => Some(145.),
            Self::Teal => Some(180.),
            Self::Red => Some(0.),
            Self::Brown => Some(28.),
        }
    }

    fn apply(self, color: Rgba, depth: f32) -> Rgba {
        if self == Self::Theme {
            return color;
        }
        let grey = (color.r + color.g + color.b) / 3. * depth;
        let lean = if let Some(hue) = self.hue() {
            let pure = Rgba::from(Hsla {
                h: hue / 360.,
                s: 1.,
                l: 0.5,
                a: 1.,
            });
            let mean = (pure.r + pure.g + pure.b) / 3.;
            let amount = (0.25 * grey).min(2. / 255.) * 1.5;
            [pure.r, pure.g, pure.b].map(|channel| (grey + amount * (channel - mean)).clamp(0., 1.))
        } else {
            [grey; 3]
        };
        let [r, g, b] = lean;
        Rgba {
            r,
            g,
            b,
            a: color.a,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(
    target_os = "linux",
    derive(serde::Deserialize, serde::Serialize),
    serde(default)
)]
pub struct Preferences {
    pub accent: Accent,
    pub tint: Tint,
}

impl Global for Preferences {}

impl Preferences {
    fn accent(self, desktop: Option<u32>) -> u32 {
        match self.accent {
            Accent::Default => DEFAULT_ACCENT,
            Accent::Theme => THEME_ACCENT,
            Accent::Desktop => desktop.unwrap_or(THEME_ACCENT),
            Accent::Custom(value) => value & 0xffffff,
        }
    }

    #[cfg(target_os = "linux")]
    fn path() -> anyhow::Result<std::path::PathBuf> {
        use anyhow::Context as _;
        use std::path::PathBuf;
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .context("No configuration directory")?;
        Ok(config.join("snapctl/appearance.json"))
    }

    #[cfg(target_os = "linux")]
    fn load() -> Self {
        Self::path()
            .and_then(|path| match std::fs::read(path) {
                Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                Err(error) => Err(error.into()),
            })
            .unwrap_or_else(|error| {
                eprintln!("Snapctl appearance settings. {error:#}");
                Self::default()
            })
    }

    #[cfg(target_os = "linux")]
    pub fn save(self) -> anyhow::Result<()> {
        use anyhow::Context as _;
        use std::io::Write;
        let path = Self::path()?;
        let directory = path.parent().context("No configuration parent")?;
        std::fs::create_dir_all(directory)?;
        let mut file = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut file, &self)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
#[derive(Default)]
pub struct DesktopAccent(pub Option<u32>);

#[cfg(target_os = "linux")]
impl Global for DesktopAccent {}

#[derive(Clone, Copy)]
pub struct Palette {
    #[cfg(target_os = "linux")]
    pub canvas: Rgba,
    pub app: Rgba,
    #[cfg(any(target_os = "linux", test))]
    pub panel: Rgba,
    pub toolbar: Rgba,
    pub elevated: Rgba,
    pub control_hover: Rgba,
    #[cfg(target_os = "linux")]
    pub track: Rgba,
    pub border: Rgba,
    pub text: Rgba,
    pub muted: Rgba,
    pub accent: Rgba,
    pub on_accent: Rgba,
}

impl Global for Palette {}

impl Palette {
    fn blackbird(preferences: Preferences, desktop: Option<u32>) -> Self {
        let bg = |color| preferences.tint.apply(rgb(color), 0.45);
        let accent = preferences.accent(desktop);
        Self {
            #[cfg(target_os = "linux")]
            canvas: bg(0x0b0c0d),
            app: bg(0x101214),
            #[cfg(any(target_os = "linux", test))]
            panel: bg(0x0e1012),
            toolbar: bg(0x131619),
            elevated: bg(0x1a1e22),
            control_hover: bg(0x1f2429),
            #[cfg(target_os = "linux")]
            track: bg(0x1e2226),
            border: preferences.tint.apply(rgb(0x26292e), 1.),
            text: rgb(0xe8eaed),
            muted: rgb(0x9aa0a7),
            accent: rgb(accent),
            on_accent: accent_text(accent),
        }
    }

    pub fn current(cx: &App) -> Self {
        *cx.global::<Self>()
    }
}

fn accent_text(color: u32) -> Rgba {
    let Rgba { r, g, b, .. } = rgb(color);
    let [r, g, b] = [r, g, b].map(|v| {
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    });
    let luminance = 0.2126 * r + 0.7152 * g + 0.0722 * b;
    if (luminance + 0.05) / 0.05 >= 1.05 / (luminance + 0.05) {
        rgb(0x000000)
    } else {
        rgb(0xffffff)
    }
}

pub fn install(cx: &mut App) {
    #[cfg(target_os = "linux")]
    cx.set_global(Preferences::load());
    #[cfg(not(target_os = "linux"))]
    cx.set_global(Preferences::default());
    #[cfg(target_os = "linux")]
    cx.set_global(DesktopAccent::default());
    cx.set_global(Palette::blackbird(*cx.global::<Preferences>(), None));
    #[cfg(target_os = "linux")]
    cx.spawn(async move |cx| {
        use futures_lite::StreamExt;
        let Ok(portal) = ashpd::desktop::settings::Settings::new().await else {
            return;
        };
        if let Ok(accent) = portal.accent_color().await {
            cx.update(|cx| apply_desktop_accent(accent, cx));
        }
        if let Ok(changes) = portal.receive_accent_color_changed().await {
            futures_lite::pin!(changes);
            while let Some(accent) = changes.next().await {
                cx.update(|cx| apply_desktop_accent(accent, cx));
            }
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
fn apply_desktop_accent(color: ashpd::desktop::Color, cx: &mut App) {
    let pack = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
    cx.set_global(DesktopAccent(Some(
        pack(color.red()) << 16 | pack(color.green()) << 8 | pack(color.blue()),
    )));
    refresh(cx);
}

#[cfg(target_os = "linux")]
pub fn refresh(cx: &mut App) {
    let preferences = *cx.global::<Preferences>();
    let desktop = cx.global::<DesktopAccent>().0;
    cx.set_global(Palette::blackbird(preferences, desktop));
    cx.refresh_windows();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rounded(color: Rgba) -> u32 {
        let [r, g, b] = [color.r, color.g, color.b].map(|channel| (channel * 255.).round() as u32);
        r << 16 | g << 8 | b
    }

    #[test]
    fn swatches_and_accent_sources_match_xxplorer() {
        assert_eq!(
            SWATCHES,
            [
                ("Blue", 0x3478f6),
                ("Purple", 0x9b59d0),
                ("Pink", 0xe0569e),
                ("Red", 0xe5484d),
                ("Orange", 0xf08c2c),
                ("Yellow", 0xe7b416),
                ("Green", 0x3fa94f),
                ("Graphite", 0x8e8e93),
            ]
        );
        let colors = [
            (Accent::Default, None, 0xe5484d),
            (Accent::Theme, Some(0x3daee9), 0xf59e0b),
            (Accent::Desktop, Some(0x3daee9), 0x3daee9),
            (Accent::Desktop, None, 0xf59e0b),
            (Accent::Custom(0x20a0ef), None, 0x20a0ef),
        ];
        for (accent, desktop, expected) in colors {
            let palette = Palette::blackbird(
                Preferences {
                    accent,
                    tint: Tint::Theme,
                },
                desktop,
            );
            assert_eq!(rounded(palette.accent), expected);
        }
        assert_eq!(accent_text(0x3478f6), rgb(0x000000));
        assert_eq!(accent_text(0x1e3ca0), rgb(0xffffff));
    }

    #[test]
    fn background_tints_match_reference_bytes_without_tinting_accent_or_text() {
        // Quantized from xxplorer's f32 tint function using the pinned GPUI color conversions.
        let expected = [
            [0x101214, 0x0e1012, 0x131619, 0x1a1e22, 0x26292e],
            [0x080808, 0x070707, 0x0a0a0a, 0x0e0e0e, 0x2a2a2a],
            [0x07080a, 0x060709, 0x090a0c, 0x0c0d0f, 0x28292b],
            [0x08070a, 0x070609, 0x0a080b, 0x0d0c0f, 0x2a282b],
            [0x070a08, 0x060907, 0x080b0a, 0x0c0f0d, 0x282b2a],
            [0x060909, 0x050808, 0x080b0b, 0x0b0f0f, 0x282b2b],
            [0x0a0707, 0x090606, 0x0c0909, 0x100d0d, 0x2c2929],
            [0x0a0807, 0x090706, 0x0b0a08, 0x0f0d0c, 0x2b2a28],
        ];
        for ((label, tint), expected) in Tint::CHOICES.into_iter().zip(expected) {
            let palette = Palette::blackbird(
                Preferences {
                    accent: Accent::Custom(0x3478f6),
                    tint,
                },
                None,
            );
            assert_eq!(
                [
                    palette.app,
                    palette.panel,
                    palette.toolbar,
                    palette.elevated,
                    palette.border
                ]
                .map(rounded),
                expected,
                "{label}"
            );
            assert_eq!(palette.accent, rgb(0x3478f6));
            assert_eq!(palette.text, rgb(0xe8eaed));
            assert_eq!(palette.muted, rgb(0x9aa0a7));
            assert_eq!(tint.apply(rgb(0x101214).opacity(0.5), 0.45).a, 0.5);
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn preference_round_trip_distinguishes_default_and_explicit_red() -> anyhow::Result<()> {
        let actual = Preferences {
            accent: Accent::Custom(0xe5484d),
            tint: Tint::Teal,
        };
        let encoded = serde_json::to_vec(&actual)?;
        assert_eq!(serde_json::from_slice::<Preferences>(&encoded)?, actual);
        assert_ne!(actual.accent, Preferences::default().accent);
        Ok(())
    }
}
