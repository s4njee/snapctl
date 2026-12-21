use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, Context, FocusHandle, KeyDownEvent, Render, Role, Window, WindowBounds,
    WindowHandle, WindowOptions, div, prelude::*, px, size,
};
use snapctl_capture::x11::Prompt;

pub struct Picker {
    prompt: Prompt,
    focus: FocusHandle,
}

pub fn open(prompt: Prompt, cx: &mut App) -> anyhow::Result<WindowHandle<Picker>> {
    let bounds = Bounds::centered(None, theme::window_size(cx, 480., 470.), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(360.), px(280.))),
            is_minimizable: false,
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl X11 Source");
            theme::observe_window(window, cx);
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Picker { prompt, focus }
            })
        },
    )
}

impl Picker {
    fn choose(&mut self, index: usize, window: &mut Window) {
        // Unmap the picker before allowing display capture to start.
        window.remove_window();
        let _ = self.prompt.reply.send(index);
    }
}

impl Render for Picker {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        div()
            .track_focus(&self.focus)
            .flex()
            .flex_col()
            .size_full()
            .gap_3()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .on_key_down(cx.listener(|_, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => window.remove_window(),
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child("Choose a source")
            .child(
                div()
                    .text_color(palette.muted)
                    .child("Keep the chosen window visible during X11 capture."),
            )
            .child(
                div()
                    .id("x11-sources")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .gap_2()
                    .overflow_y_scroll()
                    .children(self.prompt.labels.iter().enumerate().map(|(index, label)| {
                        div()
                            .id(("x11-source", index))
                            .role(Role::Button)
                            .aria_label(label.clone())
                            .focusable()
                            .tab_stop(true)
                            .cursor_pointer()
                            .p_2()
                            .rounded_md()
                            .border_1()
                            .border_color(palette.border)
                            .focus(|style| style.border_color(palette.focus))
                            .bg(palette.elevated)
                            .hover(|style| style.bg(palette.control_hover))
                            .child(label.clone())
                            .on_click(
                                cx.listener(move |picker, _, window, _| {
                                    picker.choose(index, window)
                                }),
                            )
                            .on_key_down(cx.listener(
                                move |picker, event: &KeyDownEvent, window, cx| {
                                    if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                        && !event.is_held
                                    {
                                        picker.choose(index, window);
                                        cx.stop_propagation();
                                    }
                                },
                            ))
                    })),
            )
    }
}
