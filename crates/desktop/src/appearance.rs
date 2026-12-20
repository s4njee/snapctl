use crate::theme::{
    self, Accent, DEFAULT_ACCENT, Palette, Preferences, SWATCHES, Scale, SystemAppearance, Theme,
    Tint,
};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Rgba, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, rgb, size,
};

struct Appearance {
    root: FocusHandle,
    hex_focus: FocusHandle,
    hex: String,
    hex_selected: bool,
    message: Option<String>,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Appearance>())
    {
        let _ = window.update(cx, |_, window, _| window.activate_window());
        return;
    }
    let bounds = Bounds::centered(None, theme::window_size(cx, 535., 620.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(440.), px(350.))),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Appearance");
            cx.new(|cx| {
                let root = cx.focus_handle();
                window.focus(&root, cx);
                let Rgba { r, g, b, .. } = Palette::current(cx).accent;
                let [r, g, b] = [r, g, b].map(|channel| (channel * 255.).round() as u8);
                Appearance {
                    root,
                    hex_focus: cx.focus_handle().tab_stop(true),
                    hex: format!("{r:02X}{g:02X}{b:02X}"),
                    hex_selected: false,
                    message: None,
                }
            })
        },
    ) {
        eprintln!("Open appearance settings. {error:#}");
    }
}

impl Appearance {
    fn change(&mut self, cx: &mut Context<Self>, change: impl FnOnce(&mut Preferences)) {
        let preferences = cx.global_mut::<Preferences>();
        change(preferences);
        self.message = preferences
            .save()
            .err()
            .map(|error| format!("Could not remember appearance. {error}"));
        crate::theme::refresh(cx);
    }

    fn custom(&mut self, cx: &mut Context<Self>) {
        match parse_hex(&self.hex) {
            Some(color) => {
                self.change(cx, |preferences| preferences.accent = Accent::Custom(color))
            }
            None => {
                self.message = Some("Enter six hexadecimal digits for the accent.".into());
                cx.notify();
            }
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        match key.key.as_str() {
            "escape" => window.remove_window(),
            "tab" if key.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ if !self.hex_focus.is_focused(window) => return,
            "enter" => self.custom(cx),
            "a" if key.modifiers.control => self.hex_selected = true,
            "v" if key.modifiers.control => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && let Some(color) = parse_hex(&text)
                {
                    self.hex = format!("{color:06X}");
                    self.hex_selected = false;
                }
            }
            "backspace" | "delete" => {
                if self.hex_selected {
                    self.hex.clear();
                    self.hex_selected = false;
                } else {
                    self.hex.pop();
                }
            }
            _ => {
                let Some(value) = key.key_char.as_deref() else {
                    return;
                };
                if value == "#" {
                    cx.stop_propagation();
                    return;
                }
                if value.len() != 1 || !value.as_bytes()[0].is_ascii_hexdigit() {
                    return;
                }
                if self.hex_selected {
                    self.hex.clear();
                    self.hex_selected = false;
                }
                if self.hex.len() < 6 {
                    self.hex.push_str(&value.to_ascii_uppercase());
                }
            }
        }
        cx.stop_propagation();
        cx.notify();
    }
}

fn parse_hex(text: &str) -> Option<u32> {
    let text = text.trim().strip_prefix('#').unwrap_or(text.trim());
    (text.len() == 6 && text.as_bytes().iter().all(u8::is_ascii_hexdigit))
        .then(|| u32::from_str_radix(text, 16).ok())
        .flatten()
}

fn choice(
    label: &'static str,
    selected: bool,
    chip: Option<Rgba>,
    enabled: bool,
    cx: &Context<Appearance>,
    apply: impl Fn(&mut Appearance, &mut Context<Appearance>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let click = apply.clone();
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .aria_selected(selected)
        .flex()
        .items_center()
        .justify_center()
        .gap_2()
        .px_3()
        .h(palette.px(34.))
        .rounded(px(3.))
        .border_1()
        .bg(if selected {
            palette.selected()
        } else {
            palette.elevated
        })
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .when_some(chip, |button, color| {
            button.child(div().size(palette.px(15.)).rounded(px(2.)).bg(color))
        })
        .when(!enabled, |button| button.opacity(0.5))
        .when(enabled, |button| {
            button
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(palette.control_hover))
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

impl Render for Appearance {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let preferences = *cx.global::<Preferences>();
        let desktop = cx.global::<SystemAppearance>().accent;
        let hex_selection = self.hex_selected && self.hex_focus.is_focused(window);
        let row = || div().flex().flex_wrap().items_center().gap_2();
        div()
            .id("appearance")
            .track_focus(&self.root)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .gap_3()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child("Theme")
            .child(
                row().id("theme-choices").children(
                    [
                        ("Blackbird", Theme::Blackbird),
                        ("Follow system", Theme::System),
                        ("Light", Theme::Light),
                        ("Dark", Theme::Dark),
                        ("High contrast", Theme::HighContrast),
                    ]
                    .map(|(label, theme)| {
                        choice(
                            label,
                            preferences.theme == theme,
                            None,
                            true,
                            cx,
                            move |panel, cx| panel.change(cx, |p| p.theme = theme),
                        )
                    }),
                ),
            )
            .child("Accent")
            .child(
                row()
                    .id("accent-sources")
                    .child(choice(
                        "Default",
                        preferences.accent == Accent::Default,
                        Some(palette.default_accent),
                        !palette.high_contrast,
                        cx,
                        |panel, cx| panel.change(cx, |p| p.accent = Accent::Default),
                    ))
                    .child(choice(
                        "Theme",
                        preferences.accent == Accent::Theme,
                        Some(palette.theme_accent),
                        !palette.high_contrast,
                        cx,
                        |panel, cx| panel.change(cx, |p| p.accent = Accent::Theme),
                    ))
                    .child(choice(
                        "Desktop",
                        preferences.accent == Accent::Desktop,
                        desktop.map(rgb),
                        desktop.is_some() && !palette.high_contrast,
                        cx,
                        |panel, cx| panel.change(cx, |p| p.accent = Accent::Desktop),
                    )),
            )
            .child(
                row()
                    .id("accent-swatches")
                    .children(SWATCHES.map(|(label, ink)| {
                        choice(
                            label,
                            preferences.accent == Accent::Custom(ink),
                            Some(rgb(ink)),
                            !palette.high_contrast,
                            cx,
                            move |panel, cx| panel.change(cx, |p| p.accent = Accent::Custom(ink)),
                        )
                    })),
            )
            .child(
                row()
                    .child("Custom accent")
                    .child(
                        div()
                            .id("custom-accent")
                            .role(Role::TextInput)
                            .aria_label("Custom accent hexadecimal value")
                            .w(palette.px(102.))
                            .h(palette.px(34.))
                            .px_3()
                            .flex()
                            .items_center()
                            .bg(if hex_selection {
                                palette.accent.opacity(0.20)
                            } else {
                                palette.panel
                            })
                            .border_1()
                            .border_color(if self.hex_focus.is_focused(window) {
                                palette.focus
                            } else {
                                palette.border
                            })
                            .rounded(px(3.))
                            .font_family("IBM Plex Mono")
                            .when(palette.high_contrast, |field| field.opacity(0.5))
                            .when(!palette.high_contrast, |field| {
                                field.track_focus(&self.hex_focus).on_click(cx.listener(
                                    |panel, _, window, cx| {
                                        window.focus(&panel.hex_focus, cx);
                                        panel.hex_selected = true;
                                        cx.notify();
                                    },
                                ))
                            })
                            .child(format!("#{}", self.hex)),
                    )
                    .child(choice(
                        "Apply",
                        false,
                        parse_hex(&self.hex).map(rgb),
                        !palette.high_contrast,
                        cx,
                        Appearance::custom,
                    )),
            )
            .child(div().mt_2().child("Background tint"))
            .child(
                row()
                    .id("background-tints")
                    .children(Tint::CHOICES.map(|(label, tint)| {
                        choice(
                            label,
                            preferences.tint == tint,
                            None,
                            palette.tints_allowed,
                            cx,
                            move |panel, cx| panel.change(cx, |p| p.tint = tint),
                        )
                    })),
            )
            .child("Interface size")
            .child(
                row().id("scales").children(
                    [
                        ("100%", Scale::Normal),
                        ("125%", Scale::Large),
                        ("150%", Scale::ExtraLarge),
                    ]
                    .map(|(label, scale)| {
                        choice(
                            label,
                            preferences.scale == scale,
                            None,
                            true,
                            cx,
                            move |panel, cx| panel.change(cx, |p| p.scale = scale),
                        )
                    }),
                ),
            )
            .child(row().child(choice(
                "Reduce motion",
                preferences.reduce_motion,
                None,
                true,
                cx,
                |panel, cx| panel.change(cx, |p| p.reduce_motion = !p.reduce_motion),
            )))
            .child(
                row()
                    .child(choice(
                        "Reset appearance",
                        false,
                        None,
                        true,
                        cx,
                        |panel, cx| {
                            panel.hex = format!("{DEFAULT_ACCENT:06X}");
                            panel.change(cx, |p| *p = Preferences::default());
                        },
                    ))
                    .child(choice(
                        "Keyboard shortcuts…",
                        false,
                        None,
                        true,
                        cx,
                        |_, cx| cx.defer(crate::shortcuts::open),
                    )),
            )
            .when_some(self.message.clone(), |pane, message| {
                pane.child(div().text_color(palette.muted).child(message))
            })
    }
}
