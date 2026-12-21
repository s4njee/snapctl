use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, ClipboardItem, Context, KeyDownEvent, Render, Role, Window, WindowBounds,
    WindowOptions, div, prelude::*, px, size,
};

struct Panel {
    report: String,
    copied: bool,
}

pub fn open(cx: &mut App) {
    let worker = cx
        .background_executor()
        .spawn(async { snapctl_capture::diagnostics::report() });
    cx.spawn(async move |cx| {
        let report = worker.await;
        cx.update(|cx| {
            let bounds = Bounds::centered(None, theme::window_size(cx, 540., 400.), cx);
            let result = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    window_min_size: Some(size(px(360.), px(275.))),
                    ..Default::default()
                },
                |window, cx| {
                    window.set_window_title("Snapctl Diagnostics");
                    theme::observe_window(window, cx);
                    cx.new(|_| Panel {
                        report,
                        copied: false,
                    })
                },
            );
            if let Err(error) = result {
                eprintln!("Open diagnostics. {error:#}");
            }
            cx.activate(true);
        });
    })
    .detach();
}

impl Panel {
    fn copy(&mut self, cx: &mut Context<Self>) {
        cx.write_to_clipboard(ClipboardItem::new_string(self.report.clone()));
        self.copied = true;
        cx.notify();
    }
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        div()
            .id("snapctl-diagnostics")
            .size_full()
            .flex()
            .flex_col()
            .gap_3()
            .p_4()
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
            .child(
                div()
                    .id("report-preview")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .p_3()
                    .rounded_md()
                    .bg(palette.elevated)
                    .font_family("IBM Plex Mono")
                    .children(self.report.lines().map(|line| div().child(line.to_owned()))),
            )
            .child(
                div()
                    .id("copy-diagnostics")
                    .role(Role::Button)
                    .aria_label("Copy report")
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .p_2()
                    .rounded_md()
                    .bg(palette.selected())
                    .focus(|style| style.border_1().border_color(palette.focus))
                    .hover(|style| style.bg(palette.control_hover))
                    .child(if self.copied {
                        "Copied report"
                    } else {
                        "Copy report"
                    })
                    .on_click(cx.listener(|panel, _, _, cx| panel.copy(cx)))
                    .on_key_down(cx.listener(|panel, event: &KeyDownEvent, _, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.is_held
                        {
                            panel.copy(cx);
                            cx.stop_propagation();
                        }
                    })),
            )
    }
}
