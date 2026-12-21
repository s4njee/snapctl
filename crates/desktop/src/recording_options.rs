use crate::theme::{self, Palette};
use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, Global, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use snapctl_capture::recording::{
    self, Codec, Container, EncoderChoice, FrameRate, Gpu, Preset, Quality, RateControl, Resolution,
};
use std::{io::Write, path::PathBuf};

#[derive(Default)]
pub struct Settings(pub recording::Settings);

impl Global for Settings {}

impl Settings {
    fn path() -> Result<PathBuf> {
        let config = std::env::var_os("XDG_CONFIG_HOME")
            .map(PathBuf::from)
            .filter(|path| path.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| PathBuf::from(home).join(".config")))
            .context("No configuration directory")?;
        Ok(config.join("snapctl/recording.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| match std::fs::read(path) {
                Ok(data) => Ok(Self(serde_json::from_slice(&data)?)),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                Err(error) => Err(error.into()),
            })
            .unwrap_or_else(|error| {
                eprintln!("Snapctl recording settings. {error:#}");
                Self::default()
            })
    }

    fn save(&self) -> Result<()> {
        let path = Self::path()?;
        let dir = path.parent().context("No configuration parent")?;
        std::fs::create_dir_all(dir)?;
        let mut file = tempfile::NamedTempFile::new_in(dir)?;
        serde_json::to_writer(&mut file, &self.0)?;
        file.flush()?;
        file.persist(path)?;
        Ok(())
    }
}

struct Options {
    focus: FocusHandle,
    gpus: Vec<Gpu>,
    probe: Option<Result<String>>,
    space: Option<(u64, u64)>,
    pending: Option<gpui::Task<()>>,
    error: Option<String>,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Options>())
    {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let bounds = Bounds::centered(None, theme::window_size(cx, 580., 748.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(450.), px(380.))),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Recording Settings");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                let mut panel = Options {
                    focus,
                    gpus: Vec::new(),
                    probe: None,
                    space: None,
                    pending: None,
                    error: None,
                };
                panel.check(cx);
                panel
            })
        },
    ) {
        eprintln!("Open recording settings. {error:#}");
    }
}

pub fn close(cx: &mut App) {
    for window in cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<Options>())
    {
        let _ = window.update(cx, |_, window, _| window.remove_window());
    }
}

impl Options {
    fn apply(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut recording::Settings)) {
        let settings = cx.global_mut::<Settings>();
        let previous = settings.0.clone();
        change(&mut settings.0);
        if previous == settings.0 {
            return;
        }
        self.error = settings
            .save()
            .err()
            .map(|error| format!("Could not save recording settings. {error}"));
        self.check(cx);
    }

    fn check(&mut self, cx: &mut Context<Self>) {
        let settings = cx.global::<Settings>().0.clone();
        let folder = crate::bar::capture_folder();
        self.probe = None;
        self.pending = Some(cx.spawn(async move |view, cx| {
            // Coalesce successive changes, such as clicking bitrate steps.
            let executor = cx.background_executor();
            executor.timer(std::time::Duration::from_millis(150)).await;
            let worker = executor.spawn(async move {
                let devices = recording::gpus();
                let result = recording::prepare(&settings, settings.preview(), false)
                    .map(|(encoder, _)| encoder.name());
                (
                    devices,
                    result,
                    snapctl_capture::storage::estimate(&folder).ok(),
                )
            });
            let (devices, result, space) = worker.await;
            let _ = view.update(cx, |options, cx| {
                match devices {
                    Ok(devices) => options.gpus = devices,
                    Err(error) => eprintln!("Discover recording GPUs. {error:#}"),
                }
                options.probe = Some(result);
                options.space = space;
                cx.notify();
            });
        }));
        cx.notify();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => window.remove_window(),
            "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }
}

fn button(
    id: String,
    label: String,
    selected: bool,
    cx: &Context<Options>,
    change: impl Fn(&mut recording::Settings) + Clone + 'static,
) -> Stateful<Div> {
    let click = change.clone();
    let palette = Palette::current(cx);
    div()
        .id(gpui::SharedString::from(id))
        .role(Role::Button)
        .aria_label(label.clone())
        .px_3()
        .py_2()
        .rounded(px(3.))
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .bg(if selected {
            palette.selected()
        } else {
            palette.elevated
        })
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .focus(|style| style.border_color(palette.focus))
        .on_click(cx.listener(move |panel, _, _, cx| panel.apply(cx, &click)))
        .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                panel.apply(cx, &change);
                cx.stop_propagation();
            }
        }))
        .child(label)
}

impl Render for Options {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let settings = &cx.global::<Settings>().0;
        let mut encoders = vec![
            (EncoderChoice::Auto, "Auto".to_owned()),
            (EncoderChoice::Software, "Software".to_owned()),
        ];
        encoders.extend(
            self.gpus
                .iter()
                .map(|gpu| (EncoderChoice::Gpu(gpu.id.clone()), gpu.name.clone())),
        );
        if let EncoderChoice::Gpu(id) = &settings.encoder
            && !self.gpus.iter().any(|gpu| gpu.id == *id)
        {
            encoders.push((settings.encoder.clone(), format!("Saved GPU ({id})")));
        }
        let (status, ink) = match &self.probe {
            Some(Ok(path)) => (path.clone(), palette.text),
            Some(Err(error)) => (error.to_string(), palette.error),
            None => ("Checking encoder…".to_owned(), palette.muted),
        };
        let preview = settings.preview();
        let scope = if settings.resolution == Resolution::Source {
            format!(
                "Source size is checked after selection. Preview at {}×{} · {} fps.",
                preview.width, preview.height, preview.fps
            )
        } else {
            format!("{}×{} · {} fps", preview.width, preview.height, preview.fps)
        };
        let estimate = settings.estimated_mb_per_minute();
        let estimate = match settings.rate_control {
            RateControl::Bitrate(_) => format!("Est. {estimate:.1} MB/min"),
            RateControl::Quality(_) => {
                format!("Est. {estimate:.1} MB/min · varies by content")
            }
        };
        let rate = settings.rate_control;
        div()
            .id("recording-options")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap_2()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .px_3()
                    .py_2()
                    .border_1()
                    .rounded(px(3.))
                    .border_color(palette.border)
                    .bg(palette.panel)
                    .child(
                        div()
                            .id("encoder-status")
                            .role(Role::Status)
                            .text_color(ink)
                            .child(status),
                    )
                    .child(div().text_color(palette.muted).child(scope))
                    .child(
                        div()
                            .text_color(palette.muted)
                            .child(format!("{estimate} · +0.5 MB/min with audio")),
                    )
                    .when_some(self.space, |status, (local, output)| {
                        let gib = 1024_f64.powi(3);
                        let per_minute = settings.estimated_mb_per_minute() * 1_000_000.;
                        let low = (output as f64) < per_minute || (local as f64) < per_minute * 2.;
                        let ink = if low { palette.warning } else { palette.muted };
                        status.child(div().text_color(ink).child(format!(
                            "{}{:.2} GiB free in output · {:.2} GiB free locally",
                            if low { "Low disk space · " } else { "" },
                            output as f64 / gib,
                            local as f64 / gib,
                        )))
                    }),
            )
            .child(div().mt_2().child("Preset"))
            .child(row().children(Preset::ALL.map(|(preset, label)| {
                button(
                    label.to_owned(),
                    label.to_owned(),
                    preset.matches(settings),
                    cx,
                    move |settings| preset.apply(settings),
                )
            })))
            .child(div().mt_2().child("Encoder"))
            .child(
                row().children(
                    encoders
                        .into_iter()
                        .enumerate()
                        .map(|(index, (choice, label))| {
                            button(
                                format!("encoder-{index}"),
                                label,
                                settings.encoder == choice,
                                cx,
                                move |settings| settings.encoder = choice.clone(),
                            )
                        }),
                ),
            )
            .child(button(
                "software-fallback".to_owned(),
                if settings.allow_software_fallback {
                    "Software fallback · Ask first"
                } else {
                    "Software fallback · Off"
                }
                .to_owned(),
                settings.allow_software_fallback,
                cx,
                |settings| settings.allow_software_fallback = !settings.allow_software_fallback,
            ))
            .child(button(
                "privacy-mask".to_owned(),
                if settings.privacy_mask {
                    "Privacy mask · Select before recording"
                } else {
                    "Privacy mask · Off"
                }
                .to_owned(),
                settings.privacy_mask,
                cx,
                |settings| settings.privacy_mask = !settings.privacy_mask,
            ))
            .when(settings.privacy_mask, |panel| {
                panel.child(
                    div()
                        .text_color(palette.muted)
                        .child("Masking processes frames in system memory before encoding."),
                )
            })
            .child(div().mt_2().child("Codec"))
            .child(row().children(Codec::ALL.map(|codec| {
                let label = codec.label();
                button(
                    label.to_owned(),
                    label.to_owned(),
                    settings.codec == codec,
                    cx,
                    move |settings| settings.codec = codec,
                )
            })))
            .child(div().mt_2().child("Container"))
            .child(row().children(Container::ALL.map(|(container, label)| {
                button(
                    label.to_owned(),
                    label.to_owned(),
                    settings.container == container,
                    cx,
                    move |settings| settings.container = container,
                )
            })))
            .child(div().mt_2().child("Resolution"))
            .child(row().children(Resolution::ALL.map(|(resolution, label)| {
                button(
                    label.to_owned(),
                    label.to_owned(),
                    settings.resolution == resolution,
                    cx,
                    move |settings| settings.resolution = resolution,
                )
            })))
            .child(div().mt_2().child("Frame rate"))
            .child(row().children(FrameRate::ALL.map(|frame_rate| {
                let label = format!("{} fps", frame_rate.fps());
                button(
                    label.clone(),
                    label,
                    settings.frame_rate == frame_rate,
                    cx,
                    move |settings| settings.frame_rate = frame_rate,
                )
            })))
            .child(div().mt_2().child("Rate control"))
            .child(
                row()
                    .child(button(
                        "quality".into(),
                        "Quality".into(),
                        matches!(rate, RateControl::Quality(_)),
                        cx,
                        |settings| {
                            if !matches!(settings.rate_control, RateControl::Quality(_)) {
                                settings.rate_control = RateControl::Quality(Quality::Standard);
                            }
                        },
                    ))
                    .child(button(
                        "bitrate".into(),
                        "Target bitrate".into(),
                        matches!(rate, RateControl::Bitrate(_)),
                        cx,
                        |settings| {
                            if !matches!(settings.rate_control, RateControl::Bitrate(_)) {
                                settings.rate_control = RateControl::default();
                            }
                        },
                    )),
            )
            .child(match rate {
                RateControl::Quality(current) => {
                    row().children(Quality::ALL.map(|(quality, label)| {
                        button(
                            label.to_owned(),
                            label.to_owned(),
                            current == quality,
                            cx,
                            move |settings| settings.rate_control = RateControl::Quality(quality),
                        )
                    }))
                }
                RateControl::Bitrate(kbps) => row()
                    .items_center()
                    .child(button(
                        "decrease-bitrate".into(),
                        "− 0.5 Mbps".into(),
                        false,
                        cx,
                        move |settings| {
                            settings.rate_control =
                                RateControl::Bitrate(kbps.saturating_sub(500).max(500));
                        },
                    ))
                    .child(
                        div()
                            .px_2()
                            .child(format!("{:.1} Mbps", f64::from(kbps) / 1000.)),
                    )
                    .child(button(
                        "increase-bitrate".into(),
                        "+ 0.5 Mbps".into(),
                        false,
                        cx,
                        move |settings| {
                            settings.rate_control =
                                RateControl::Bitrate(kbps.saturating_add(500).min(100_000));
                        },
                    )),
            })
            .when_some(self.error.clone(), |view, error| {
                view.child(div().text_color(palette.error).child(error))
            })
    }
}

fn row() -> Div {
    div().flex().flex_wrap().gap_2()
}
