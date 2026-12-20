use gpui::{App, Global, Hsla, Pixels, Rgba, Size, Window, WindowAppearance, px, rgb, size};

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
#[cfg_attr(target_os = "linux", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub enum Theme {
    #[default]
    Blackbird,
    System,
    Light,
    Dark,
    HighContrast,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[cfg_attr(target_os = "linux", derive(serde::Deserialize, serde::Serialize))]
#[cfg_attr(not(any(target_os = "linux", test)), allow(dead_code))]
pub enum Scale {
    #[default]
    Normal,
    Large,
    ExtraLarge,
}

impl Scale {
    fn factor(self) -> f32 {
        match self {
            Self::Normal => 1.,
            Self::Large => 1.25,
            Self::ExtraLarge => 1.5,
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
    pub theme: Theme,
    pub scale: Scale,
    pub reduce_motion: bool,
}

impl Global for Preferences {}

impl Preferences {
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

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub struct SystemAppearance {
    pub accent: Option<u32>,
    portal_dark: Option<bool>,
    native_dark: bool,
    high_contrast: bool,
    reduce_motion: bool,
}

impl Global for SystemAppearance {}

impl SystemAppearance {
    fn resolve(self, choice: Theme) -> Theme {
        match choice {
            Theme::System if self.high_contrast => Theme::HighContrast,
            Theme::System if self.portal_dark.unwrap_or(self.native_dark) => Theme::Dark,
            Theme::System => Theme::Light,
            theme => theme,
        }
    }
}

#[derive(Clone, Copy)]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
struct BaseColors {
    canvas: u32,
    app: u32,
    panel: u32,
    toolbar: u32,
    elevated: u32,
    hover: u32,
    track: u32,
    border: u32,
    text: u32,
    muted: u32,
    accent: u32,
    error: u32,
    warning: u32,
    success: u32,
}

const BLACKBIRD: BaseColors = BaseColors {
    canvas: 0x0b0c0d,
    app: 0x101214,
    panel: 0x0e1012,
    toolbar: 0x131619,
    elevated: 0x1a1e22,
    hover: 0x1f2429,
    track: 0x1e2226,
    border: 0x26292e,
    text: 0xe8eaed,
    muted: 0x9aa0a7,
    accent: THEME_ACCENT,
    error: 0xe0705a,
    warning: 0xc9a86a,
    success: 0x3fb950,
};

const LIGHT: BaseColors = BaseColors {
    canvas: 0xdfe2e6,
    app: 0xf7f8f9,
    panel: 0xfcfcfd,
    toolbar: 0xf3f4f6,
    elevated: 0xffffff,
    hover: 0xe4e7eb,
    track: 0xe2e5e9,
    border: 0xd3d8dd,
    text: 0x121518,
    muted: 0x474e56,
    accent: 0x9a4a06,
    error: 0xb42318,
    warning: 0x805300,
    success: 0x1a7f37,
};

const DARK: BaseColors = BaseColors {
    canvas: 0x080808,
    app: 0x161616,
    panel: 0x161616,
    toolbar: 0x161616,
    elevated: 0x242424,
    hover: 0x2e2e2e,
    track: 0x2e2e2e,
    border: 0x2d2d2d,
    text: 0xfafafa,
    muted: 0xaeaeae,
    accent: 0x3b5cf6,
    error: 0xf17471,
    warning: 0xf2cf76,
    success: 0x6bd586,
};

const HIGH_CONTRAST: BaseColors = BaseColors {
    canvas: 0x000000,
    app: 0x000000,
    panel: 0x000000,
    toolbar: 0x000000,
    elevated: 0x000000,
    hover: 0x404040,
    track: 0x3a3a3a,
    border: 0xffffff,
    text: 0xffffff,
    muted: 0xf0f0f0,
    accent: 0xffff00,
    error: 0xff5555,
    warning: 0xffff00,
    success: 0x00ff66,
};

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
    #[cfg(target_os = "linux")]
    pub theme_accent: Rgba,
    #[cfg(target_os = "linux")]
    pub default_accent: Rgba,
    pub on_accent: Rgba,
    pub focus: Rgba,
    pub error: Rgba,
    #[cfg(target_os = "linux")]
    pub warning: Rgba,
    #[cfg(target_os = "linux")]
    pub success: Rgba,
    pub high_contrast: bool,
    #[cfg(target_os = "linux")]
    pub tints_allowed: bool,
    #[cfg(any(target_os = "linux", test))]
    pub reduced_motion: bool,
    pub scale: f32,
}

impl Global for Palette {}

impl Palette {
    fn build(preferences: Preferences, system: SystemAppearance) -> Self {
        let theme = system.resolve(preferences.theme);
        let colors = match theme {
            Theme::Blackbird => BLACKBIRD,
            Theme::Light | Theme::System => LIGHT,
            Theme::Dark => DARK,
            Theme::HighContrast => HIGH_CONTRAST,
        };
        let high_contrast = theme == Theme::HighContrast;
        let tints_allowed = matches!(theme, Theme::Blackbird | Theme::Dark);
        let tint = if tints_allowed {
            preferences.tint
        } else {
            Tint::Theme
        };
        let bg = |color| tint.apply(rgb(color), 0.45);
        let default_accent = if theme == Theme::Blackbird {
            DEFAULT_ACCENT
        } else {
            colors.accent
        };
        let accent = match preferences.accent {
            _ if high_contrast => colors.accent,
            Accent::Default => default_accent,
            Accent::Theme => colors.accent,
            Accent::Desktop => system.accent.unwrap_or(colors.accent),
            Accent::Custom(value) => value & 0xffffff,
        };
        Self {
            #[cfg(target_os = "linux")]
            canvas: bg(colors.canvas),
            app: bg(colors.app),
            #[cfg(any(target_os = "linux", test))]
            panel: bg(colors.panel),
            toolbar: bg(colors.toolbar),
            elevated: bg(colors.elevated),
            control_hover: bg(colors.hover),
            #[cfg(target_os = "linux")]
            track: bg(colors.track),
            border: tint.apply(rgb(colors.border), 1.),
            text: rgb(colors.text),
            muted: rgb(colors.muted),
            accent: rgb(accent),
            #[cfg(target_os = "linux")]
            theme_accent: rgb(colors.accent),
            #[cfg(target_os = "linux")]
            default_accent: rgb(default_accent),
            on_accent: accent_text(accent),
            focus: rgb(if high_contrast { 0x00ffff } else { colors.text }),
            error: rgb(colors.error),
            #[cfg(target_os = "linux")]
            warning: rgb(colors.warning),
            #[cfg(target_os = "linux")]
            success: rgb(colors.success),
            high_contrast,
            #[cfg(target_os = "linux")]
            tints_allowed,
            #[cfg(any(target_os = "linux", test))]
            reduced_motion: preferences.reduce_motion || system.reduce_motion,
            scale: preferences.scale.factor(),
        }
    }

    pub fn current(cx: &App) -> Self {
        *cx.global::<Self>()
    }

    pub fn for_window(window: &mut Window, cx: &App) -> Self {
        let palette = Self::current(cx);
        window.set_rem_size(palette.px(16.));
        palette
    }

    pub fn px(self, amount: f32) -> Pixels {
        px(amount * self.scale)
    }

    pub fn selected(self) -> Rgba {
        if self.high_contrast {
            self.control_hover
        } else {
            self.accent.opacity(0.10)
        }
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
    use std::borrow::Cow;
    let fonts: [&'static [u8]; 3] = [
        include_bytes!("../assets/fonts/IBMPlexSans-Regular.ttf"),
        include_bytes!("../assets/fonts/IBMPlexSans-SemiBold.ttf"),
        include_bytes!("../assets/fonts/IBMPlexMono-Regular.ttf"),
    ];
    if let Err(error) = cx
        .text_system()
        .add_fonts(fonts.into_iter().map(Cow::Borrowed).collect())
    {
        eprintln!("Load bundled fonts. {error:#}");
    }
    #[cfg(target_os = "linux")]
    cx.set_global(Preferences::load());
    #[cfg(not(target_os = "linux"))]
    cx.set_global(Preferences::default());
    cx.set_global(SystemAppearance::default());
    cx.set_global(Palette::build(
        *cx.global::<Preferences>(),
        SystemAppearance::default(),
    ));
    #[cfg(target_os = "linux")]
    cx.spawn(async move |cx| {
        use futures_lite::StreamExt;
        let Ok(portal) = ashpd::desktop::settings::Settings::new().await else {
            return;
        };
        let changes = portal.receive_setting_changed().await;
        let appearance = read_system_appearance(&portal).await;
        cx.update(|cx| apply_system_appearance(appearance, cx));
        if let Ok(changes) = changes {
            futures_lite::pin!(changes);
            while let Some(change) = changes.next().await {
                if change.namespace() == "org.freedesktop.appearance" {
                    let appearance = read_system_appearance(&portal).await;
                    cx.update(|cx| apply_system_appearance(appearance, cx));
                }
            }
        }
    })
    .detach();
}

#[cfg(target_os = "linux")]
async fn read_system_appearance(portal: &ashpd::desktop::settings::Settings) -> SystemAppearance {
    use ashpd::desktop::settings::{ColorScheme, Contrast, ReducedMotion};
    let pack = |value: f64| (value.clamp(0., 1.) * 255.).round() as u32;
    SystemAppearance {
        accent: portal
            .accent_color()
            .await
            .ok()
            .map(|color| pack(color.red()) << 16 | pack(color.green()) << 8 | pack(color.blue())),
        portal_dark: match portal.color_scheme().await {
            Ok(ColorScheme::PreferDark) => Some(true),
            Ok(ColorScheme::PreferLight) => Some(false),
            _ => None,
        },
        high_contrast: matches!(portal.contrast().await, Ok(Contrast::High)),
        reduce_motion: matches!(
            portal.reduced_motion().await,
            Ok(ReducedMotion::ReducedMotion)
        ),
        native_dark: false,
    }
}

#[cfg(target_os = "linux")]
fn apply_system_appearance(mut appearance: SystemAppearance, cx: &mut App) {
    let previous = *cx.global::<SystemAppearance>();
    appearance.native_dark = previous.native_dark;
    if appearance != previous {
        cx.set_global(appearance);
        refresh(cx);
    }
}

pub fn observe_window(window: &mut Window, cx: &mut App) {
    fn update(window: &mut Window, cx: &mut App) {
        let dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        let system = cx.global_mut::<SystemAppearance>();
        if system.native_dark != dark {
            system.native_dark = dark;
            refresh(cx);
        }
    }
    update(window, cx);
    window.observe_window_appearance(update).detach();
}

pub fn window_size(cx: &App, width: f32, height: f32) -> Size<Pixels> {
    let palette = Palette::current(cx);
    let dimensions = size(palette.px(width), palette.px(height));
    if let Some(display) = cx.primary_display() {
        let available = display.visible_bounds().size;
        dimensions.min(&size(available.width - px(24.), available.height - px(48.)))
    } else {
        dimensions
    }
}

pub fn refresh(cx: &mut App) {
    let old_scale = Palette::current(cx).scale;
    let palette = Palette::build(
        *cx.global::<Preferences>(),
        *cx.global::<SystemAppearance>(),
    );
    cx.set_global(palette);
    if old_scale != palette.scale {
        let factor = palette.scale / old_scale;
        cx.defer(move |cx| {
            for handle in cx.windows() {
                let _ = handle.update(cx, |_, window, cx| {
                    let mut dimensions = window.viewport_size().map(|length| length * factor);
                    if let Some(display) = window.display(cx) {
                        let available = display.visible_bounds().size;
                        dimensions = dimensions
                            .min(&size(available.width - px(24.), available.height - px(48.)));
                    }
                    window.resize(dimensions);
                });
            }
        });
    }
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
            let palette = Palette::build(
                Preferences {
                    accent,
                    tint: Tint::Theme,
                    ..Preferences::default()
                },
                SystemAppearance {
                    accent: desktop,
                    ..SystemAppearance::default()
                },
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
            let palette = Palette::build(
                Preferences {
                    accent: Accent::Custom(0x3478f6),
                    tint,
                    ..Preferences::default()
                },
                SystemAppearance::default(),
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
            ..Preferences::default()
        };
        let encoded = serde_json::to_vec(&actual)?;
        assert_eq!(serde_json::from_slice::<Preferences>(&encoded)?, actual);
        assert_ne!(actual.accent, Preferences::default().accent);
        Ok(())
    }

    #[test]
    fn system_theme_and_motion_follow_desktop_with_high_contrast_priority() {
        assert_eq!(Scale::ExtraLarge.factor(), 1.5);
        let preferences = Preferences {
            theme: Theme::System,
            tint: Tint::Blue,
            scale: Scale::Large,
            ..Preferences::default()
        };
        let light = Palette::build(
            preferences,
            SystemAppearance {
                portal_dark: Some(false),
                native_dark: true,
                ..SystemAppearance::default()
            },
        );
        assert_eq!(light.app, rgb(0xf7f8f9));
        assert_eq!(light.scale, 1.25);
        assert!(!light.reduced_motion);
        let high = Palette::build(
            preferences,
            SystemAppearance {
                portal_dark: Some(false),
                high_contrast: true,
                reduce_motion: true,
                accent: Some(0xff0000),
                ..SystemAppearance::default()
            },
        );
        assert_eq!(high.app, rgb(0x000000));
        assert_eq!(high.accent, rgb(0xffff00));
        assert_eq!(high.focus, rgb(0x00ffff));
        assert!(high.reduced_motion);
        let forced_dark = Palette::build(
            Preferences {
                theme: Theme::Dark,
                tint: Tint::Theme,
                reduce_motion: true,
                ..preferences
            },
            SystemAppearance::default(),
        );
        assert_eq!(forced_dark.accent, rgb(0x3b5cf6));
        assert_eq!(forced_dark.app, rgb(0x161616));
        assert!(forced_dark.reduced_motion);
    }
}
