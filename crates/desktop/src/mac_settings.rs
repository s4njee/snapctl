//! Recording preferences and the offline export entry point on macOS.
use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, Global, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use snapctl_capture::macos::{Codec, Microphone};
use std::path::{Path, PathBuf};

use crate::theme::{self, Palette};

#[derive(Clone, Default, serde::Deserialize, serde::Serialize)]
#[serde(default)]
pub struct Settings {
    pub codec: Codec,
    pub microphone: Option<String>,
}

impl Global for Settings {}

impl Settings {
    fn path() -> Result<PathBuf> {
        let home = std::env::var_os("HOME").context("No home directory")?;
        Ok(PathBuf::from(home)
            .join("Library/Application Support/io.github.s4njee.snapctl/recording.json"))
    }

    pub fn load() -> Self {
        Self::path()
            .and_then(|path| match std::fs::read(path) {
                Ok(bytes) => Ok(serde_json::from_slice(&bytes)?),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
                Err(error) => Err(error.into()),
            })
            .unwrap_or_else(|error| {
                eprintln!("Read macOS recording settings. {error:#}");
                Self::default()
            })
    }

    fn save(&self) -> Result<()> {
        let path = Self::path()?;
        let directory = path.parent().context("No settings directory")?;
        std::fs::create_dir_all(directory)?;
        let mut staged = tempfile::NamedTempFile::new_in(directory)?;
        serde_json::to_writer(&mut staged, self)?;
        staged.persist(path)?;
        Ok(())
    }
}

struct Panel {
    focus: FocusHandle,
    devices: Vec<Microphone>,
    loading: bool,
    error: Option<String>,
}

pub fn open(cx: &mut App) {
    if let Some(panel) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Panel>())
    {
        let _ = panel.update(cx, |panel, window, cx| {
            window.activate_window();
            panel.refresh(cx);
        });
    } else {
        let bounds = Bounds::centered(None, theme::window_size(cx, 480., 360.), cx);
        if let Err(error) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(400.), px(300.))),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Snapctl Recording Settings");
                theme::observe_window(window, cx);
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    let mut panel = Panel {
                        focus,
                        devices: Vec::new(),
                        loading: false,
                        error: None,
                    };
                    panel.refresh(cx);
                    panel
                })
            },
        ) {
            eprintln!("Open recording settings. {error:#}");
        }
    }
    cx.activate(true);
}

pub fn close(cx: &mut App) {
    if let Some(panel) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Panel>())
    {
        let _ = panel.update(cx, |_, window, _| window.remove_window());
    }
}

impl Panel {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        if self.loading {
            return;
        }
        self.loading = true;
        self.error = None;
        let worker = cx
            .background_executor()
            .spawn(async { snapctl_capture::macos::microphones() });
        cx.spawn(async move |panel, cx| {
            let devices = worker.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.loading = false;
                match devices {
                    Ok(devices) => panel.devices = devices,
                    Err(error) => panel.error = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn apply(&mut self, change: impl FnOnce(&mut Settings), cx: &mut Context<Self>) {
        let mut settings = cx.global::<Settings>().clone();
        change(&mut settings);
        match settings.save() {
            Ok(()) => {
                self.error = None;
                cx.set_global(settings);
            }
            Err(error) => self.error = Some(format!("Could not save recording settings. {error}")),
        }
        cx.notify();
    }
}

fn choice(
    id: impl Into<gpui::ElementId>,
    label: String,
    selected: bool,
    palette: Palette,
    cx: &Context<Panel>,
    action: impl Fn(&mut Panel, &mut Context<Panel>) + Clone + 'static,
) -> Stateful<Div> {
    let click = action.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .cursor_pointer()
        .px_3()
        .py_2()
        .rounded_md()
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .focusable()
        .tab_stop(true)
        .focus(|style| style.border_color(palette.focus))
        .bg(if selected {
            palette.selected()
        } else {
            palette.elevated
        })
        .hover(|style| style.bg(palette.control_hover))
        .on_click(cx.listener(move |panel, _, _, cx| click(panel, cx)))
        .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                action(panel, cx);
                cx.stop_propagation();
            }
        }))
        .child(label)
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let settings = cx.global::<Settings>();
        let selected = settings.microphone.as_deref();
        let disconnected = !self.loading
            && selected.is_some_and(|id| self.devices.iter().all(|device| device.id != id));
        div()
            .id("mac-recording-settings")
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .gap_3()
            .p_5()
            .size_full()
            .overflow_y_scroll()
            .bg(palette.app)
            .text_color(palette.text)
            .child("Hardware recording codec")
            .child(
                div()
                    .flex()
                    .gap_2()
                    .children([Codec::H264, Codec::Hevc].map(|codec| {
                        choice(
                            codec.label(),
                            codec.label().into(),
                            settings.codec == codec,
                            palette,
                            cx,
                            move |panel, cx| panel.apply(|settings| settings.codec = codec, cx),
                        )
                    })),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Microphone")
                    .child(choice(
                        "refresh",
                        if self.loading {
                            "Scanning…".into()
                        } else {
                            "Refresh".into()
                        },
                        false,
                        palette,
                        cx,
                        Panel::refresh,
                    )),
            )
            .child(choice(
                "default-input",
                "System default input".into(),
                selected.is_none(),
                palette,
                cx,
                |panel, cx| panel.apply(|settings| settings.microphone = None, cx),
            ))
            .children(
                self.devices
                    .iter()
                    .enumerate()
                    .map(|(index, device)| {
                        let id = device.id.clone();
                        choice(
                            ("mic", index),
                            device.name.clone(),
                            selected == Some(id.as_str()),
                            palette,
                            cx,
                            move |panel, cx| {
                                panel.apply(|settings| settings.microphone = Some(id.clone()), cx)
                            },
                        )
                    })
                    .collect::<Vec<_>>(),
            )
            .when(disconnected, |panel| {
                panel.child("The saved microphone is disconnected.")
            })
            .when_some(self.error.clone(), |panel, error| panel.child(error))
    }
}

pub fn export_av1(cx: &mut App) {
    crate::show(cx);
    let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Choose a recording to export as AV1".into()),
    });
    cx.spawn(async move |cx| {
        let result = async {
            let Some(input) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                return Ok(None);
            };
            let suggestion = input.with_extension("webm");
            let parent = input.parent().unwrap_or(Path::new("."));
            let picker = cx.update(|app| {
                app.prompt_for_new_path(
                    parent,
                    suggestion.file_name().and_then(|name| name.to_str()),
                )
            });
            let Some(output) = picker.await?? else {
                return Ok(None);
            };
            cx.update(|app| show_export_status(app, Ok("Exporting AV1…".into())));
            cx.background_executor()
                .spawn(async move {
                    snapctl_capture::macos::export_av1(&input, &output)?;
                    Ok::<_, anyhow::Error>(Some(format!("Exported {}", output.display())))
                })
                .await
        }
        .await;
        cx.update(|app| match result {
            Ok(Some(message)) => show_export_status(app, Ok(message)),
            Ok(None) => {}
            Err(error) => show_export_status(app, Err(error)),
        });
    })
    .detach();
}

fn show_export_status(cx: &mut App, result: Result<String>) {
    if let Some(bar) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<crate::bar::CaptureBar>())
    {
        let _ = bar.update(cx, |bar, _, cx| bar.mac_notice(result, cx));
    }
}
