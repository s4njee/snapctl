use crate::theme::{self, Palette};
use gpui::{
    App, Bounds, Context, CursorStyle, Div, FocusHandle, Image, ImageFormat, KeyDownEvent,
    MouseButton, MouseDownEvent, MouseMoveEvent, ObjectFit, Pixels, Point, Role, Stateful, Window,
    WindowBounds, WindowHandle, WindowOptions, div, img, point, prelude::*, px, rgb, rgba, size,
};
use snapctl_capture::RegionPrompt;
use snapctl_core::region::{FrameSize, FrameView, Region};
use std::{
    sync::{Arc, mpsc::Sender},
    time::Duration,
};

const TOOLBAR: f32 = 52.;
const FOOTER: f32 = 42.;
const INSET: f32 = 12.;

#[derive(Clone, Copy)]
enum Drag {
    Draw((u32, u32)),
    Resize((u32, u32)),
}

pub struct RegionSelector {
    image: Arc<Image>,
    frame: FrameSize,
    remembered: Option<Region>,
    privacy: bool,
    selection: Option<Region>,
    drag: Option<Drag>,
    zoom_center: Option<(f32, f32)>,
    focus: FocusHandle,
    reply: Option<Sender<Region>>,
}

pub fn open(prompt: RegionPrompt, cx: &mut App) -> anyhow::Result<WindowHandle<RegionSelector>> {
    let default = theme::window_size(cx, 900., 620.);
    let bounds = Bounds::centered(None, default, cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(590.), px(300.))),
            is_minimizable: false,
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title(if prompt.privacy {
                "Snapctl Privacy Mask"
            } else {
                "Snapctl Select Region"
            });
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                RegionSelector {
                    image: Arc::new(Image::from_bytes(ImageFormat::Png, prompt.png)),
                    frame: prompt.frame,
                    remembered: prompt.previous,
                    privacy: prompt.privacy,
                    selection: None,
                    drag: None,
                    zoom_center: None,
                    focus,
                    reply: Some(prompt.reply),
                }
            })
        },
    )
}

impl RegionSelector {
    fn preview(&self, window: &Window, scale: f32) -> FrameView {
        let viewport = window.viewport_size();
        let inset = INSET * scale;
        let toolbar = TOOLBAR * scale;
        let footer = FOOTER * scale;
        let width = (f32::from(viewport.width) - inset * 2.).max(1.);
        let height = (f32::from(viewport.height) - toolbar - footer - inset * 2.).max(1.);
        let (frame_w, frame_h) = (self.frame.width as f32, self.frame.height as f32);
        let fit = (width / frame_w).min(height / frame_h);
        let scale = if self.zoom_center.is_some() {
            fit * 2.
        } else {
            fit
        };
        let (center_x, center_y) = self.zoom_center.unwrap_or((frame_w / 2., frame_h / 2.));
        let origin = |length: f32, area: f32, middle: f32| {
            if length > area {
                (area / 2. - middle * scale).clamp(area - length, 0.)
            } else {
                (area - length) / 2.
            }
        };
        FrameView {
            x: inset + origin(frame_w * scale, width, center_x),
            y: toolbar + inset + origin(frame_h * scale, height, center_y),
            scale,
            size: self.frame,
        }
    }

    fn on_down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let scale = Palette::current(cx).scale;
        let view = self.preview(window, scale);
        let x = f32::from(event.position.x);
        let y = f32::from(event.position.y);
        let pointer = view.pixel(x, y);
        let handle = self.selection.and_then(|r| {
            let corners = [
                (r.left, r.top, r.right, r.bottom),
                (r.right, r.top, r.left, r.bottom),
                (r.left, r.bottom, r.right, r.top),
                (r.right, r.bottom, r.left, r.top),
            ];
            corners.into_iter().find_map(|(cx, cy, ox, oy)| {
                let close = (view.x + cx as f32 * view.scale - x).abs() < 10. * scale
                    && (view.y + cy as f32 * view.scale - y).abs() < 10. * scale;
                close.then_some((ox, oy))
            })
        });
        self.drag = if let Some(anchor) = handle {
            Some(Drag::Resize(anchor))
        } else {
            self.selection = None;
            Some(Drag::Draw(pointer))
        };
        window.focus(&self.focus, cx);
        cx.notify();
    }

    fn on_move(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if event.pressed_button == Some(MouseButton::Left) {
            self.drag_to(event.position, window, cx);
        }
    }

    fn drag_to(&mut self, position: Point<Pixels>, window: &Window, cx: &mut Context<Self>) {
        let Some(Drag::Draw(anchor) | Drag::Resize(anchor)) = self.drag else {
            return;
        };
        let pointer = self
            .preview(window, Palette::current(cx).scale)
            .pixel(position.x.into(), position.y.into());
        self.selection =
            Some(Region::between(anchor, pointer)).filter(|rect| rect.fits(self.frame));
        cx.notify();
    }

    fn on_key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let (dx, dy) = match key.key.as_str() {
            "left" => (-1, 0),
            "right" => (1, 0),
            "up" => (0, -1),
            "down" => (0, 1),
            "escape" => {
                self.finish(false, window, cx);
                cx.stop_propagation();
                return;
            }
            "enter" => {
                if self.focus.is_focused(window) {
                    self.finish(true, window, cx);
                    cx.stop_propagation();
                }
                return;
            }
            "tab" => {
                if key.modifiers.shift {
                    window.focus_prev(cx);
                } else {
                    window.focus_next(cx);
                }
                cx.stop_propagation();
                return;
            }
            _ => return,
        };
        let rect = self.selection.unwrap_or_else(|| Region::whole(self.frame));
        let step = if key.modifiers.alt { 10 } else { 1 };
        self.selection = Some(if key.modifiers.shift {
            rect.resize(dx * step, dy * step, self.frame)
        } else {
            rect.nudge(dx * step, dy * step, self.frame)
        });
        cx.notify();
        cx.stop_propagation();
    }

    fn finish(&mut self, apply: bool, window: &mut Window, cx: &mut Context<Self>) {
        if apply {
            let Some(region) = self.selection else { return };
            if let Some(reply) = self.reply.take() {
                // The selector contains a copy of the source. Let its surface
                // leave the desktop before requesting fresh capture frames.
                cx.spawn(async move |_, cx| {
                    cx.background_executor()
                        .timer(Duration::from_millis(250))
                        .await;
                    let _ = reply.send(region);
                })
                .detach();
            }
        } else {
            self.reply.take();
        }
        window.remove_window();
    }
}

impl Render for RegionSelector {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let view = self.preview(window, palette.scale);
        let frame_w = self.frame.width as f32 * view.scale;
        let frame_h = self.frame.height as f32 * view.scale;
        let label = self.selection.map_or_else(
            || "Drag to select".to_owned(),
            |r| format!("{} × {} px", r.width(), r.height()),
        );
        let mut image = div()
            .absolute()
            .left(px(view.x - INSET * palette.scale))
            .top(px(view.y - (TOOLBAR + INSET) * palette.scale))
            .w(px(frame_w))
            .h(px(frame_h))
            .child(
                img(self.image.clone())
                    .size_full()
                    .object_fit(ObjectFit::Fill),
            );
        if let Some(region) = self.selection {
            let at = |pixel| px(pixel as f32 * view.scale);
            let left = at(region.left);
            let top = at(region.top);
            let right = at(region.right);
            let bottom = at(region.bottom);
            let shade = |x, y, w, h| {
                div()
                    .absolute()
                    .left(x)
                    .top(y)
                    .w(w)
                    .h(h)
                    .bg(rgba(0x00000084))
            };
            image = image
                .child(shade(px(0.), px(0.), px(frame_w), top))
                .child(shade(px(0.), bottom, px(frame_w), px(frame_h) - bottom))
                .child(shade(px(0.), top, left, bottom - top))
                .child(shade(right, top, px(frame_w) - right, bottom - top))
                .child(
                    div()
                        .absolute()
                        .top(top)
                        .left(left)
                        .w(right - left)
                        .h(bottom - top)
                        .when(self.privacy, |selection| selection.bg(rgb(0x000000)))
                        .border_1()
                        .border_color(rgb(0xffffff)),
                );
            for position in [
                point(left, top),
                point(right, top),
                point(left, bottom),
                point(right, bottom),
            ] {
                image = image.child(
                    div()
                        .absolute()
                        .left(position.x - palette.px(3.))
                        .top(position.y - palette.px(3.))
                        .size(palette.px(7.))
                        .rounded(px(1.))
                        .bg(rgb(0xffffff))
                        .border_1()
                        .border_color(rgb(0x101214)),
                );
            }
        }

        let remembered = self.remembered;
        div()
            .id("region-selector")
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::on_key))
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child(
                div()
                    .flex()
                    .h(palette.px(TOOLBAR))
                    .flex_shrink_0()
                    .items_center()
                    .justify_between()
                    .px_3()
                    .bg(palette.toolbar)
                    .border_b_1()
                    .border_color(palette.border)
                    .child(
                        div().flex().items_center().gap_3().child(label).child(
                            div().text_color(palette.muted).child(format!(
                                "{:.0}%",
                                view.scale * window.scale_factor() * 100.
                            )),
                        ),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .when_some(remembered, |row, previous| {
                                row.child(button(
                                    "last-region",
                                    "Last region",
                                    false,
                                    cx,
                                    move |this, _, cx| {
                                        this.selection = Some(previous);
                                        this.zoom_center = None;
                                        cx.notify();
                                    },
                                ))
                            })
                            .child(button(
                                "zoom",
                                if self.zoom_center.is_some() {
                                    "Fit"
                                } else {
                                    "Zoom ×2"
                                },
                                false,
                                cx,
                                |this, _, cx| {
                                    this.zoom_center = if this.zoom_center.is_some() {
                                        None
                                    } else {
                                        let r = this
                                            .selection
                                            .unwrap_or_else(|| Region::whole(this.frame));
                                        Some((
                                            (r.left + r.right) as f32 / 2.,
                                            (r.top + r.bottom) as f32 / 2.,
                                        ))
                                    };
                                    cx.notify();
                                },
                            ))
                            .child(button("cancel", "Cancel", false, cx, |this, window, cx| {
                                this.finish(false, window, cx)
                            }))
                            .child(button(
                                "confirm",
                                if self.privacy {
                                    "Apply mask"
                                } else {
                                    "Use region"
                                },
                                self.selection.is_some(),
                                cx,
                                |this, window, cx| this.finish(true, window, cx),
                            )),
                    ),
            )
            .child(
                div().flex_1().min_h_0().p(palette.px(INSET)).child(
                    div()
                        .id("frame-preview")
                        .size_full()
                        .relative()
                        .overflow_hidden()
                        .bg(palette.canvas)
                        .cursor(CursorStyle::Crosshair)
                        .on_mouse_down(MouseButton::Left, cx.listener(Self::on_down))
                        .on_mouse_move(cx.listener(Self::on_move))
                        .on_mouse_up(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                                this.drag_to(event.position, window, cx);
                                this.drag = None;
                            }),
                        )
                        .on_mouse_up_out(
                            MouseButton::Left,
                            cx.listener(|this, event: &gpui::MouseUpEvent, window, cx| {
                                this.drag_to(event.position, window, cx);
                                this.drag = None;
                            }),
                        )
                        .child(image),
                ),
            )
            .child(
                div()
                    .h(palette.px(FOOTER))
                    .flex_shrink_0()
                    .px_3()
                    .flex()
                    .items_center()
                    .text_color(palette.muted)
                    .child("Arrow keys move  ·  Shift + arrows resize  ·  Alt changes by 10 px"),
            )
    }
}

fn button(
    id: &'static str,
    label: &'static str,
    primary: bool,
    cx: &Context<RegionSelector>,
    activate: impl Fn(&mut RegionSelector, &mut Window, &mut Context<RegionSelector>) + Clone + 'static,
) -> Stateful<Div> {
    let click = activate.clone();
    let palette = Palette::current(cx);
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .px_3()
        .py_2()
        .rounded(px(3.))
        .border_1()
        .border_color(if palette.high_contrast {
            palette.border
        } else {
            rgba(0x00000000)
        })
        .bg(if primary {
            palette.accent
        } else {
            palette.elevated
        })
        .text_color(if primary {
            palette.on_accent
        } else {
            palette.text
        })
        .focus(|style| style.border_color(palette.focus))
        .on_click(cx.listener(move |this, _, window, cx| click(this, window, cx)))
        .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                activate(this, window, cx);
                cx.stop_propagation();
            }
        }))
        .child(label)
}
