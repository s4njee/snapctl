use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px,
};
use snapctl_capture::recovery::{self, PendingRecording};
use std::path::PathBuf;

struct RecoveryWindow {
    focus: FocusHandle,
    result: Result<Vec<PendingRecording>, String>,
    notice: Option<String>,
    busy: bool,
}

pub fn check_at_start(cx: &mut App) {
    scan(cx, true);
}

pub fn open(cx: &mut App) {
    scan(cx, false);
}

fn scan(cx: &mut App, only_if_pending: bool) {
    let task = cx
        .background_executor()
        .spawn(async { recovery::pending().map_err(|e| e.to_string()) });
    cx.spawn(async move |cx| {
        let result = task.await;
        if only_if_pending && result.as_ref().is_ok_and(Vec::is_empty) {
            return;
        }
        cx.update(|cx| show(cx, result));
    })
    .detach();
}

fn show(cx: &mut App, result: Result<Vec<PendingRecording>, String>) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<RecoveryWindow>())
    {
        let _ = window.update(cx, |panel, window, cx| {
            if !panel.busy {
                panel.result = result;
                cx.notify();
            }
            window.activate_window();
        });
        return;
    }
    let bounds = Bounds::centered(None, theme::window_size(cx, 520., 340.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Recover Recordings");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                RecoveryWindow {
                    focus,
                    result,
                    notice: None,
                    busy: false,
                }
            })
        },
    ) {
        eprintln!("Open recording recovery. {error}");
    }
}

impl RecoveryWindow {
    fn recover(&mut self, session: PendingRecording, cx: &mut Context<Self>) {
        let original = session.destination.clone();
        let direct = !original.exists() && original.parent().is_some_and(|parent| parent.is_dir());
        let picker = if direct {
            None
        } else {
            let folder = original
                .parent()
                .filter(|parent| parent.is_dir())
                .map_or_else(crate::bar::capture_folder, std::path::Path::to_owned);
            let name = original.file_name().and_then(|name| name.to_str());
            Some(cx.prompt_for_new_path(&folder, name))
        };
        self.busy = true;
        self.notice = Some("Recovering recording…".into());
        cx.notify();
        cx.spawn(async move |panel, cx| {
            let outcome = async {
                let output = match picker {
                    Some(picker) => picker
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| error.to_string())?,
                    None => Some(original),
                };
                let Some(output) = output else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        session
                            .recover(&output)
                            .map(|path| {
                                crate::history::remember(&path);
                                Some(path)
                            })
                            .map_err(|error| format!("{error:#}"))
                    })
                    .await
            }
            .await;
            let _ = panel.update(cx, |panel, cx| panel.finish(outcome, cx));
        })
        .detach();
    }

    fn discard(&mut self, session: PendingRecording, window: &mut Window, cx: &mut Context<Self>) {
        self.busy = true;
        cx.notify();
        let confirmation = window.prompt(
            gpui::PromptLevel::Warning,
            "Discard this interrupted recording?",
            Some("This removes the recovered segments from Snapctl."),
            &["Keep Recording", "Discard"],
            cx,
        );
        cx.spawn(async move |panel, cx| {
            let outcome = if confirmation.await == Ok(1) {
                cx.background_executor()
                    .spawn(async move {
                        session
                            .discard()
                            .map(|()| None)
                            .map_err(|error| format!("{error:#}"))
                    })
                    .await
            } else {
                Ok(None)
            };
            let _ = panel.update(cx, |panel, cx| panel.finish(outcome, cx));
        })
        .detach();
    }

    fn finish(&mut self, outcome: Result<Option<PathBuf>, String>, cx: &mut Context<Self>) {
        self.busy = false;
        self.notice = match outcome {
            Ok(Some(path)) => Some(format!("Recovered {}", path.display())),
            Ok(None) => None,
            Err(error) => Some(error),
        };
        cx.notify();
        let worker = cx
            .background_executor()
            .spawn(async { recovery::pending().map_err(|error| error.to_string()) });
        cx.spawn(async move |panel, cx| {
            let result = worker.await;
            let _ = panel.update(cx, |panel, cx| {
                if !panel.busy {
                    panel.result = result;
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

fn action(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    enabled: bool,
    cx: &Context<RecoveryWindow>,
    handler: impl Fn(&mut RecoveryWindow, &mut Window, &mut Context<RecoveryWindow>) + Clone + 'static,
) -> Stateful<Div> {
    let click = handler.clone();
    let palette = Palette::current(cx);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .rounded(px(3.))
        .px_3()
        .py_2()
        .border_1()
        .border_color(palette.border)
        .child(label)
        .when(!enabled, |button| button.opacity(0.5))
        .when(enabled, |button| {
            button
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus(|style| style.border_color(palette.focus))
                .on_click(cx.listener(move |panel, _, window, cx| click(panel, window, cx)))
                .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, window, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        handler(panel, window, cx);
                        cx.stop_propagation();
                    }
                }))
        })
}

impl Render for RecoveryWindow {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let mut list = div()
            .id("recovery")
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
            list = list.child(
                div()
                    .id("recovery-status")
                    .role(Role::Status)
                    .child(notice.clone()),
            );
        }
        match &self.result {
            Ok(items) if items.is_empty() => list.child("No interrupted recordings."),
            Ok(items) => list.children(items.iter().enumerate().map(|(index, session)| {
                let recover = session.clone();
                let discard = session.clone();
                let name = session
                    .destination
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                let count = session.segments;
                div()
                    .flex()
                    .flex_col()
                    .gap_2()
                    .p_3()
                    .rounded(px(3.))
                    .bg(palette.elevated)
                    .child(name)
                    .child(div().text_color(palette.muted).child(format!(
                        "{count} playable segment{}",
                        if count == 1 { "" } else { "s" }
                    )))
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .child(action(
                                ("recover", index),
                                "Recover",
                                !self.busy,
                                cx,
                                move |panel, _, cx| {
                                    panel.recover(recover.clone(), cx);
                                },
                            ))
                            .child(action(
                                ("discard", index),
                                "Discard",
                                !self.busy,
                                cx,
                                move |panel, window, cx| {
                                    panel.discard(discard.clone(), window, cx);
                                },
                            )),
                    )
            })),
            Err(error) => list.child(format!("Could not read interrupted recordings. {error}")),
        }
    }
}
