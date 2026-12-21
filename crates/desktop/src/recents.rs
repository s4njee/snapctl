use crate::{
    history::{self, Entry, History},
    screenshot,
    theme::{self, Palette},
};
use anyhow::Result;
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, SharedString, Stateful,
    Window, WindowBounds, WindowOptions, div, img, prelude::*, px,
};
use std::{path::PathBuf, sync::Arc};

struct Recents {
    focus: FocusHandle,
    history: Option<History>,
    selected: Option<history::Identity>,
    preview: Option<Arc<gpui::RenderImage>>,
    notice: Option<String>,
    busy: bool,
    generation: u64,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Recents>())
    {
        let _ = window.update(cx, |recents, window, cx| {
            window.activate_window();
            recents.refresh(cx);
        });
        return;
    }
    let bounds = Bounds::centered(None, theme::window_size(cx, 760., 530.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Recent Captures");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                let mut recent = Recents {
                    focus,
                    history: None,
                    selected: None,
                    preview: None,
                    notice: None,
                    busy: false,
                    generation: 0,
                };
                recent.refresh(cx);
                recent
            })
        },
    ) {
        eprintln!("Open recent captures. {error}");
    }
}

fn folders(cx: &App) -> [PathBuf; 2] {
    [
        crate::bar::capture_folder(),
        cx.global::<screenshot::Settings>().output_folder(),
    ]
}

impl Recents {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let dirs = folders(cx);
        self.generation += 1;
        let generation = self.generation;
        let worker = cx
            .background_executor()
            .spawn(async move { history::list(&dirs) });
        cx.spawn(async move |view, cx| {
            let result = worker.await;
            let _ = view.update(cx, |panel, cx| {
                if generation != panel.generation {
                    return;
                }
                match result {
                    Ok(state) => {
                        let entry = state
                            .entries
                            .iter()
                            .find(|entry| Some(entry.identity) == panel.selected)
                            .or_else(|| state.entries.first())
                            .cloned();
                        panel.history = Some(state);
                        if let Some(entry) = entry {
                            panel.select(entry, cx);
                        } else {
                            panel.selected = None;
                            panel.preview = None;
                        }
                    }
                    Err(error) => {
                        panel.notice = Some(format!("Could not read recent captures. {error:#}"))
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn select(&mut self, entry: Entry, cx: &mut Context<Self>) {
        self.generation += 1;
        let generation = self.generation;
        self.selected = Some(entry.identity);
        self.preview = None;
        if entry.exists() {
            let worker = cx
                .background_executor()
                .spawn(async move { history::preview(&entry).ok() });
            cx.spawn(async move |view, cx| {
                let preview = worker.await;
                let _ = view.update(cx, |panel, cx| {
                    if generation == panel.generation {
                        panel.preview = preview;
                        cx.notify();
                    }
                });
            })
            .detach();
        }
        cx.notify();
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.notice = None;
        cx.notify();
    }

    fn finish(&mut self, outcome: Result<Option<String>>, cx: &mut Context<Self>) {
        self.busy = false;
        self.notice = outcome.unwrap_or_else(|error| Some(format!("{error:#}")));
        self.refresh(cx);
        cx.notify();
    }

    fn work(
        &mut self,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<Option<String>> + Send + 'static,
    ) {
        self.start(cx);
        let worker = cx.background_executor().spawn(async move { work() });
        cx.spawn(async move |view, cx| {
            let result = worker.await;
            let _ = view.update(cx, |panel, cx| panel.finish(result, cx));
        })
        .detach();
    }

    fn confirm(
        &mut self,
        title: &'static str,
        accept: &'static str,
        window: &mut Window,
        cx: &mut Context<Self>,
        work: impl FnOnce() -> Result<Option<String>> + Send + 'static,
    ) {
        self.start(cx);
        let confirm = window.prompt(
            gpui::PromptLevel::Warning,
            title,
            None,
            &["Cancel", accept],
            cx,
        );
        cx.spawn(async move |view, cx| {
            let result = if confirm.await == Ok(1) {
                cx.background_executor().spawn(async move { work() }).await
            } else {
                Ok(None)
            };
            let _ = view.update(cx, |panel, cx| panel.finish(result, cx));
        })
        .detach();
    }

    fn choose_output(&mut self, entry: Entry, export: bool, cx: &mut Context<Self>) {
        let suggestion = if export {
            entry
                .path
                .with_extension(if entry.video() { "mp4" } else { "png" })
        } else {
            entry.path.clone()
        };
        let parent = entry.path.parent().unwrap_or(std::path::Path::new("."));
        let picker = cx.prompt_for_new_path(
            parent,
            suggestion.file_name().and_then(|name| name.to_str()),
        );
        self.start(cx);
        cx.spawn(async move |view, cx| {
            let outcome = async {
                let Some(output) = picker.await?? else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        if export {
                            history::export(&entry, output)
                                .map(|path| Some(format!("Exported {}", path.display())))
                        } else {
                            history::rename(&entry, output)
                                .map(|()| Some("Capture renamed.".into()))
                        }
                    })
                    .await
            }
            .await;
            let _ = view.update(cx, |panel, cx| panel.finish(outcome, cx));
        })
        .detach();
    }

    fn locate(&mut self, entry: Entry, cx: &mut Context<Self>) {
        let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
            files: true,
            directories: false,
            multiple: false,
            prompt: Some("Locate capture".into()),
        });
        self.start(cx);
        cx.spawn(async move |view, cx| {
            let outcome = async {
                let Some(path) = picker.await??.and_then(|paths| paths.into_iter().next()) else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        history::locate(&entry, &path).map(|()| Some("Capture located.".into()))
                    })
                    .await
            }
            .await;
            let _ = view.update(cx, |panel, cx| panel.finish(outcome, cx));
        })
        .detach();
    }

    fn details(&self, entry: &Entry, cx: &Context<Self>) -> Div {
        let palette = Palette::current(cx);
        let enabled = !self.busy;
        let mut body = div()
            .flex()
            .flex_col()
            .gap_3()
            .min_w_0()
            .flex_1()
            .child(div().text_color(palette.text).child(entry.name()))
            .child(
                div()
                    .text_color(palette.muted)
                    .text_size(palette.px(12.))
                    .child(entry.path.display().to_string()),
            );
        if !entry.exists() {
            let entry = entry.clone();
            return body
                .child("The capture moved or is unavailable.")
                .child(button(
                    "locate",
                    "Locate…",
                    enabled,
                    false,
                    cx,
                    move |panel, _, cx| {
                        panel.locate(entry.clone(), cx);
                    },
                ));
        }
        if let Some(preview) = &self.preview {
            body = body.child(
                img(preview.clone())
                    .max_w_full()
                    .max_h(palette.px(180.))
                    .object_fit(gpui::ObjectFit::Contain),
            );
        }
        let (open, reveal, rename, export, trash) = (
            entry.clone(),
            entry.clone(),
            entry.clone(),
            entry.clone(),
            entry.clone(),
        );
        body.child(
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(button(
                    "open",
                    if entry.video() { "Play" } else { "Open" },
                    enabled,
                    false,
                    cx,
                    move |panel, _, cx| {
                        let entry = open.clone();
                        panel.work(cx, move || history::open(&entry).map(|()| None));
                    },
                ))
                .child(button(
                    "reveal",
                    "Reveal",
                    enabled,
                    false,
                    cx,
                    move |panel, _, cx| match reveal.checked_path() {
                        Ok(path) => cx.reveal_path(path),
                        Err(error) => {
                            panel.notice = Some(error.to_string());
                            panel.refresh(cx);
                        }
                    },
                ))
                .child(button(
                    "rename",
                    "Rename…",
                    enabled,
                    false,
                    cx,
                    move |panel, _, cx| {
                        panel.choose_output(rename.clone(), false, cx);
                    },
                ))
                .child(button(
                    "export",
                    if entry.video() {
                        "Export Recording…"
                    } else {
                        "Export PNG…"
                    },
                    enabled,
                    false,
                    cx,
                    move |panel, _, cx| {
                        if export.video() {
                            match export.checked_path() {
                                Ok(path) => {
                                    let source = path.to_path_buf();
                                    cx.defer(move |app| crate::export_window::open(source, app));
                                }
                                Err(error) => panel.notice = Some(error.to_string()),
                            }
                            cx.notify();
                        } else {
                            panel.choose_output(export.clone(), true, cx);
                        }
                    },
                ))
                .child(button(
                    "trash",
                    "Move to Trash…",
                    enabled,
                    false,
                    cx,
                    move |panel, window, cx| {
                        let entry = trash.clone();
                        panel.confirm(
                            "Move this capture to the Trash?",
                            "Move to Trash",
                            window,
                            cx,
                            move || {
                                history::trash(&entry)
                                    .map(|()| Some("Capture moved to Trash.".into()))
                            },
                        );
                    },
                )),
        )
    }
}

fn button(
    id: impl Into<gpui::ElementId>,
    label: impl Into<SharedString>,
    enabled: bool,
    selected: bool,
    cx: &Context<Recents>,
    action: impl Fn(&mut Recents, &mut Window, &mut Context<Recents>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let label = label.into();
    let click = action.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label.clone())
        .aria_selected(selected)
        .rounded(px(3.))
        .px_3()
        .py_2()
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
        .child(label)
        .when(!enabled, |button| button.opacity(0.5))
        .when(enabled, |button| {
            button
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(palette.control_hover))
                .focus(|style| style.border_color(palette.focus))
                .on_click(cx.listener(move |panel, _, window, cx| click(panel, window, cx)))
                .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        action(panel, window, cx);
                        cx.stop_propagation();
                    }
                }))
        })
}

impl Render for Recents {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let mut content = div()
            .id("recents")
            .track_focus(&self.focus)
            .on_key_down(|event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            })
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.));
        if let Some(notice) = &self.notice {
            content = content.child(
                div()
                    .id("history-status")
                    .role(Role::Status)
                    .child(notice.clone()),
            );
        }
        let Some(history) = &self.history else {
            return content.when(self.notice.is_none(), |view| {
                view.child("Loading captures…")
            });
        };
        let enabled = history.enabled;
        content = content.child(
            div()
                .flex()
                .gap_2()
                .flex_wrap()
                .child(button(
                    "enabled",
                    if enabled { "History on" } else { "History off" },
                    !self.busy,
                    enabled,
                    cx,
                    move |panel, _, cx| {
                        let dirs = folders(cx);
                        if enabled {
                            panel.preview = None;
                        }
                        panel.work(cx, move || {
                            history::set_enabled(!enabled, &dirs).map(|()| None)
                        });
                    },
                ))
                .child(button(
                    "clear",
                    "Clear history…",
                    !self.busy,
                    false,
                    cx,
                    |panel, window, cx| {
                        let dirs = folders(cx);
                        panel.confirm(
                            "Clear capture history and previews?",
                            "Clear History",
                            window,
                            cx,
                            move || history::clear(&dirs).map(|()| Some("History cleared.".into())),
                        );
                    },
                ))
                .child(button(
                    "refresh",
                    "Refresh",
                    !self.busy,
                    false,
                    cx,
                    |panel, _, cx| panel.refresh(cx),
                ))
                .child(button(
                    "export-file",
                    "Export a File…",
                    !self.busy,
                    false,
                    cx,
                    |_, _, cx| cx.defer(crate::export_window::pick_source),
                ))
                .child(button(
                    "recovery",
                    "Recover recordings",
                    !self.busy,
                    false,
                    cx,
                    |_, _, cx| cx.defer(crate::recovery_window::open),
                )),
        );
        if !enabled {
            return content;
        }
        if history.entries.is_empty() {
            return content.child("No captures in history.");
        }
        let items = history.entries.iter().enumerate().map(|(index, entry)| {
            let item = entry.clone();
            button(
                ("capture", index),
                entry.name(),
                !self.busy,
                self.selected == Some(entry.identity),
                cx,
                move |panel, _, cx| panel.select(item.clone(), cx),
            )
            .overflow_hidden()
            .whitespace_nowrap()
        });
        content.child(
            div()
                .flex()
                .gap_4()
                .min_h_0()
                .flex_1()
                .child(
                    div()
                        .id("history-list")
                        .w_1_2()
                        .flex_shrink_0()
                        .overflow_y_scroll()
                        .flex()
                        .flex_col()
                        .gap_2()
                        .children(items),
                )
                .when_some(
                    history
                        .entries
                        .iter()
                        .find(|entry| Some(entry.identity) == self.selected),
                    |row, entry| row.child(self.details(entry, cx)),
                ),
        )
    }
}
