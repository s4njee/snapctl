use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use snapctl_capture::export::{self, Capabilities, Preset};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
};

struct Panel {
    source: PathBuf,
    palette_focus: FocusHandle,
    capabilities: Option<Arc<Capabilities>>,
    preset: Preset,
    working: bool,
    notice: Option<String>,
}

pub fn pick_source(cx: &mut App) {
    let chooser = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Choose a recording to export".into()),
    });
    cx.spawn(async move |cx| match chooser.await {
        Ok(Ok(Some(paths))) => {
            if let Some(path) = paths.into_iter().next() {
                cx.update(|cx| open(path, cx));
            }
        }
        Ok(Ok(None)) => {}
        Ok(Err(error)) => eprintln!("Choose recording. {error:#}"),
        Err(error) => eprintln!("Choose recording. {error}"),
    })
    .detach();
}

pub fn open(source: PathBuf, cx: &mut App) {
    let bounds = Bounds::centered(None, theme::window_size(cx, 550., 660.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(410.), px(370.))),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Export Recording");
            theme::observe_window(window, cx);
            cx.new(|cx| {
                let palette_focus = cx.focus_handle();
                window.focus(&palette_focus, cx);
                let worker = cx
                    .background_executor()
                    .spawn(async { Capabilities::discover() });
                cx.spawn(async move |panel, cx| {
                    let result = worker.await;
                    let _ = panel.update(cx, |panel: &mut Panel, cx| {
                        match result {
                            Ok(capabilities) => panel.capabilities = Some(Arc::new(capabilities)),
                            Err(error) => {
                                panel.notice =
                                    Some(format!("Video export requires FFmpeg. {error}"))
                            }
                        }
                        cx.notify();
                    });
                })
                .detach();
                Panel {
                    source,
                    palette_focus,
                    capabilities: None,
                    preset: Preset::Compatible,
                    working: false,
                    notice: None,
                }
            })
        },
    ) {
        eprintln!("Open export window. {error:#}");
    }
    cx.activate(true);
}

impl Panel {
    fn start(&mut self, cx: &mut Context<Self>) {
        let preset = self.preset;
        let Some(capabilities) = self
            .capabilities
            .clone()
            .filter(|caps| caps.encoder(preset).is_ok())
        else {
            return;
        };
        if self.working {
            return;
        }
        self.working = true;
        self.notice = None;
        let source = self.source.clone();
        let parent = source.parent().unwrap_or(Path::new("."));
        let stem = source
            .file_stem()
            .and_then(|name| name.to_str())
            .unwrap_or("Snapctl");
        let suggestion = format!("{stem}-export.{}", preset.extension());
        let picker = cx.prompt_for_new_path(parent, Some(&suggestion));
        cx.spawn(async move |panel, cx| {
            let result = async {
                let Some(destination) = picker.await?? else {
                    return Ok(None);
                };
                let worker = cx.background_executor().spawn(async move {
                    export::transcode(&source, &destination, preset, &capabilities)?;
                    Ok::<_, anyhow::Error>(Some(destination))
                });
                worker.await
            }
            .await;
            let _ = panel.update(cx, |panel, cx| {
                panel.working = false;
                panel.notice = match result {
                    Ok(Some(path)) => Some(format!("Exported {}", path.display())),
                    Ok(None) => None,
                    Err(error) => Some(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    contents: Div,
    enabled: bool,
    selected: bool,
    cx: &Context<Panel>,
    on_press: impl Fn(&mut Panel, &mut Context<Panel>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let click = on_press.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_selected(selected)
        .p_2()
        .rounded_md()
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
        .child(contents)
        .when(!enabled, |row| row.opacity(0.65))
        .when(enabled, |row| {
            row.focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(palette.control_hover))
                .focus(|style| style.border_color(palette.focus))
                .on_click(cx.listener(move |panel, _, _, cx| click(panel, cx)))
                .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        on_press(panel, cx);
                        cx.stop_propagation();
                    }
                }))
        })
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let source = self
            .source
            .file_name()
            .unwrap_or_default()
            .to_string_lossy()
            .into_owned();
        let enabled = !self.working
            && self
                .capabilities
                .as_ref()
                .is_some_and(|caps| caps.encoder(self.preset).is_ok());
        div()
            .track_focus(&self.palette_focus)
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(palette.app)
            .text_color(palette.text)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .child(div().text_color(palette.muted).child(source))
            .child(
                div()
                    .id("export-presets")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .overflow_y_scroll()
                    .children(Preset::ALL.into_iter().enumerate().map(|(index, preset)| {
                        let capability =
                            self.capabilities.as_ref().map(|caps| caps.encoder(preset));
                        let description = match &capability {
                            Some(Ok(_)) => "Export only · Software".into(),
                            Some(Err(error)) => format!("Unavailable · {error}"),
                            None => "Checking FFmpeg…".into(),
                        };
                        let row = div().child(preset.label()).child(
                            div()
                                .text_sm()
                                .text_color(palette.muted)
                                .child(format!("{} · {description}", preset.details())),
                        );
                        button(
                            ("export-preset", index),
                            row,
                            !self.working && matches!(capability, Some(Ok(_))),
                            self.preset == preset,
                            cx,
                            move |panel, cx| {
                                panel.preset = preset;
                                cx.notify();
                            },
                        )
                    })),
            )
            .when_some(self.notice.clone(), |window, notice| window.child(notice))
            .child(button(
                "export",
                div().child(if self.working {
                    "Exporting…"
                } else {
                    "Export…"
                }),
                enabled,
                false,
                cx,
                Panel::start,
            ))
    }
}
