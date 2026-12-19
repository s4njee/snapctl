use crate::screenshot::{self, NameTemplate, Settings};
use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use std::time::SystemTime;

struct Options {
    focus: FocusHandle,
    picking: bool,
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
    let bounds = Bounds::centered(None, theme::window_size(cx, 480., 330.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(420.), px(320.))),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Screenshot Options");
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Options {
                    focus,
                    picking: false,
                    error: None,
                }
            })
        },
    ) {
        eprintln!("Open screenshot options. {error:#}");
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
    fn apply(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Settings)) {
        let settings = cx.global_mut::<Settings>();
        change(settings);
        self.error = settings
            .save()
            .err()
            .map(|error| format!("Could not remember screenshot settings. {error}"));
        cx.notify();
    }

    fn pick_folder(&mut self, cx: &mut Context<Self>) {
        if self.picking {
            return;
        }
        self.picking = true;
        let choice = screenshot::choose_folder(cx);
        cx.notify();
        cx.spawn(async move |view, cx| {
            let choice = choice.await;
            let _ = view.update(cx, |options, cx| {
                options.picking = false;
                match choice {
                    Ok(Some(path)) => options.apply(cx, |settings| settings.folder = Some(path)),
                    Ok(None) => cx.notify(),
                    Err(error) => {
                        options.error =
                            Some(format!("Could not choose screenshot folder. {error}"));
                        cx.notify();
                    }
                }
            });
        })
        .detach();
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
    label: &'static str,
    enabled: bool,
    selected: bool,
    cx: &Context<Options>,
    apply: impl Fn(&mut Options, &mut Context<Options>) + Clone + 'static,
) -> Stateful<Div> {
    let click = apply.clone();
    let palette = Palette::current(cx);
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .flex()
        .gap_2()
        .items_center()
        .justify_between()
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
        .when(!enabled, |button| button.opacity(0.5))
        .when(enabled, |button| {
            button
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .focus(|style| style.border_color(palette.focus))
                .on_click(cx.listener(move |panel, _, _, cx| click(panel, cx)))
                .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                    if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                        apply(panel, cx);
                        cx.stop_propagation();
                    }
                }))
        })
        .child(label)
}

impl Render for Options {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let settings = cx.global::<Settings>();
        let now = SystemTime::now();
        div()
            .id("screenshot-options")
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
            .child("Screenshot folder")
            .child(
                div()
                    .text_color(palette.muted)
                    .overflow_hidden()
                    .whitespace_nowrap()
                    .child(settings.output_folder().display().to_string()),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        "Choose folder…",
                        !self.picking,
                        false,
                        cx,
                        Options::pick_folder,
                    ))
                    .child(button(
                        "Use default",
                        settings.folder.is_some() && !self.picking,
                        false,
                        cx,
                        |panel, cx| panel.apply(cx, |settings| settings.folder = None),
                    )),
            )
            .child(div().mt_2().child("Filename template"))
            .children(
                [
                    ("Unix timestamp", NameTemplate::Timestamp),
                    ("Date and time (UTC)", NameTemplate::DateTime),
                    ("Sequence", NameTemplate::Sequence),
                ]
                .map(|(label, template)| {
                    button(
                        label,
                        true,
                        settings.name_template == template,
                        cx,
                        move |panel, cx| {
                            panel.apply(cx, |settings| settings.name_template = template);
                        },
                    )
                    .child(
                        div().text_color(palette.muted).child(template.filename(
                            now,
                            1,
                            settings.format,
                        )),
                    )
                }),
            )
            .when_some(self.error.clone(), |pane, error| pane.child(error))
    }
}
