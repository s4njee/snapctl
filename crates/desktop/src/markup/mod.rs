mod model;

use crate::theme::{self, Palette};
use anyhow::{Context as _, Result, ensure};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, MouseButton, MouseDownEvent,
    MouseMoveEvent, MouseUpEvent, Render, RenderImage, Role, Stateful, Window, WindowBounds,
    WindowOptions, div, img, prelude::*, px, size,
};
use image::RgbaImage;
use model::{Mark, Point};
use snapctl_core::region::{FrameSize, FrameView, Region};
use std::{
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

const HEADER: f32 = 108.;
const FOOTER: f32 = 48.;
const INSET: f32 = 12.;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Tool {
    Crop,
    Arrow,
    Highlight,
    Redact,
    Text,
    Step,
}

impl Tool {
    const ALL: [(Self, &'static str); 6] = [
        (Self::Crop, "Crop"),
        (Self::Arrow, "Arrow"),
        (Self::Highlight, "Highlight"),
        (Self::Redact, "Redact"),
        (Self::Text, "Text"),
        (Self::Step, "Step"),
    ];

    fn hint(self) -> &'static str {
        match self {
            Self::Crop => "Drag to keep a rectangular area.",
            Self::Arrow => "Drag toward the detail you want to point to.",
            Self::Highlight => "Drag over the area to highlight.",
            Self::Redact => "Drag to cover sensitive pixels with opaque black.",
            Self::Text => "Type a label, then click where it should appear.",
            Self::Step => "Click to place the next numbered step.",
        }
    }
}

struct Editor {
    source: Option<PathBuf>,
    owner: gpui::AnyWindowHandle,
    image: Arc<RgbaImage>,
    preview: Arc<RenderImage>,
    marks: Vec<Mark>,
    focus: FocusHandle,
    label_focus: FocusHandle,
    tool: Tool,
    label: String,
    drag: Option<(Point, Point)>,
    busy: bool,
    status: Option<String>,
}

pub fn pick_source(cx: &mut App) {
    let picker = cx.prompt_for_paths(gpui::PathPromptOptions {
        files: true,
        directories: false,
        multiple: false,
        prompt: Some("Choose a screenshot to edit".into()),
    });
    cx.spawn(async move |cx| {
        if let Ok(Ok(Some(paths))) = picker.await
            && let Some(path) = paths.into_iter().next()
        {
            let read = path.clone();
            let worker = cx
                .background_executor()
                .spawn(async move { std::fs::read(read) });
            match worker.await {
                Ok(bytes) => cx.update(|cx| open(bytes.into(), Some(path), cx)),
                Err(error) => cx.update(|cx| issue(error.to_string(), cx)),
            }
        }
    })
    .detach();
}

pub fn open(bytes: Arc<[u8]>, source: Option<PathBuf>, cx: &mut App) {
    let worker = cx.background_executor().spawn(async move {
        let image = image::load_from_memory(&bytes)
            .context("Read screenshot")?
            .into_rgba8();
        let preview = thumbnail(&image, &[]);
        Ok::<_, anyhow::Error>((Arc::new(image), preview))
    });
    cx.spawn(async move |cx| {
        let result = worker.await;
        cx.update(|cx| match result {
            Ok((image, preview)) => {
                if let Err(error) = open_editor(source, image, preview, cx) {
                    issue(error.to_string(), cx);
                }
            }
            Err(error) => issue(error.to_string(), cx),
        });
    })
    .detach();
}

fn issue(detail: String, cx: &mut App) {
    let bounds = Bounds::centered(None, size(px(430.), px(180.)), cx);
    let _ = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Screenshot Editor");
            cx.new(|_| Problem(detail))
        },
    );
}

struct Problem(String);

impl Render for Problem {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        div()
            .size_full()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text)
            .child(self.0.clone())
    }
}

fn open_editor(
    source: Option<PathBuf>,
    image: Arc<RgbaImage>,
    preview: Arc<RenderImage>,
    cx: &mut App,
) -> Result<()> {
    let bounds = Bounds::centered(None, theme::window_size(cx, 910., 660.), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(570.), px(350.))),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Screenshot Editor");
            theme::observe_window(window, cx);
            let owner = window.window_handle();
            let view = cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Editor {
                    source,
                    owner,
                    image,
                    preview,
                    marks: Vec::new(),
                    focus,
                    label_focus: cx.focus_handle().tab_stop(true),
                    tool: Tool::Arrow,
                    label: String::new(),
                    drag: None,
                    busy: false,
                    status: None,
                }
            });
            let weak = view.downgrade();
            window.on_window_should_close(cx, move |window, cx| {
                if let Some(editor) = weak.upgrade() {
                    let _ = window.drop_image(editor.read(cx).preview.clone());
                }
                true
            });
            view
        },
    )?;
    cx.activate(true);
    Ok(())
}

fn thumbnail(image: &RgbaImage, marks: &[Mark]) -> Arc<RenderImage> {
    let flat = model::flatten(image, marks);
    let mut preview = image::DynamicImage::ImageRgba8(flat)
        .thumbnail(1280, 900)
        .into_rgba8();
    for pixel in preview.pixels_mut() {
        pixel.0.swap(0, 2);
    }
    Arc::new(RenderImage::new([image::Frame::new(preview)]))
}

impl Editor {
    fn frame(&self, window: &Window) -> (FrameView, Region) {
        let region = model::area(&self.image, &self.marks);
        let viewport = window.viewport_size();
        let available_width = (f32::from(viewport.width) - 2. * INSET).max(1.);
        let available_height = (f32::from(viewport.height) - HEADER - FOOTER - 2. * INSET).max(1.);
        let size = FrameSize {
            width: region.width(),
            height: region.height(),
        };
        let scale =
            (available_width / size.width as f32).min(available_height / size.height as f32);
        let view = FrameView {
            x: INSET + (available_width - scale * size.width as f32) / 2.,
            y: HEADER + INSET + (available_height - scale * size.height as f32) / 2.,
            scale,
            size,
        };
        (view, region)
    }

    fn point(
        &self,
        position: gpui::Point<gpui::Pixels>,
        window: &Window,
        inside: bool,
    ) -> Option<Point> {
        let (view, region) = self.frame(window);
        let (x, y) = (f32::from(position.x), f32::from(position.y));
        if inside
            && (x < view.x
                || y < view.y
                || x >= view.x + view.scale * view.size.width as f32
                || y >= view.y + view.scale * view.size.height as f32)
        {
            return None;
        }
        let (x, y) = view.pixel(x, y);
        Some((x + region.left, y + region.top))
    }

    fn down(&mut self, event: &MouseDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let Some(point) = self.point(event.position, window, true) else {
            return;
        };
        match self.tool {
            Tool::Text if self.label.trim().is_empty() => {
                window.focus(&self.label_focus, cx);
                self.status = Some("Enter a text label.".into());
            }
            Tool::Text => self.commit(Mark::Text(point, self.label.trim().to_owned()), cx),
            Tool::Step => {
                let last = self
                    .marks
                    .iter()
                    .filter_map(|mark| {
                        if let Mark::Step(_, step) = mark {
                            Some(*step)
                        } else {
                            None
                        }
                    })
                    .max()
                    .unwrap_or(0);
                self.commit(Mark::Step(point, last.saturating_add(1)), cx);
            }
            _ => self.drag = Some((point, point)),
        }
        cx.notify();
    }

    fn movement(&mut self, event: &MouseMoveEvent, window: &mut Window, cx: &mut Context<Self>) {
        if let Some((start, _)) = self.drag
            && let Some(end) = self.point(event.position, window, false)
        {
            self.drag = Some((start, end));
            cx.notify();
        }
    }

    fn up(&mut self, event: &MouseUpEvent, window: &mut Window, cx: &mut Context<Self>) {
        let Some((start, _)) = self.drag.take() else {
            return;
        };
        let Some(end) = self.point(event.position, window, false) else {
            return;
        };
        let region = Region::between(start, end);
        match self.tool {
            Tool::Crop if region.width() > 0 && region.height() > 0 => {
                self.commit(Mark::Crop(region), cx)
            }
            Tool::Highlight if region.width() > 0 && region.height() > 0 => {
                self.commit(Mark::Highlight(region), cx)
            }
            Tool::Redact if region.width() > 0 && region.height() > 0 => {
                self.commit(Mark::Redact(region), cx)
            }
            Tool::Arrow if start != end => self.commit(Mark::Arrow(start, end), cx),
            _ => cx.notify(),
        }
    }

    fn commit(&mut self, mark: Mark, cx: &mut Context<Self>) {
        self.marks.push(mark);
        self.refresh(cx);
    }

    fn undo(&mut self, cx: &mut Context<Self>) {
        if !self.busy && self.marks.pop().is_some() {
            self.refresh(cx);
        }
    }

    fn refresh(&mut self, cx: &mut Context<Self>) {
        self.busy = true;
        self.status = None;
        let image = self.image.clone();
        let marks = self.marks.clone();
        let worker = cx
            .background_executor()
            .spawn(async move { thumbnail(&image, &marks) });
        let handle = cx.weak_entity();
        cx.spawn(async move |_, cx| {
            let next = worker.await;
            let _ = handle.update(cx, |editor, cx| {
                let previous = std::mem::replace(&mut editor.preview, next);
                let owner = editor.owner;
                editor.busy = false;
                cx.defer(move |cx| {
                    let _ = owner.update(cx, |_, window, _| window.drop_image(previous));
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn copy(&mut self, cx: &mut Context<Self>) {
        let image = self.image.clone();
        let marks = self.marks.clone();
        self.busy = true;
        #[cfg(target_os = "linux")]
        let clipboard = cx.global::<crate::screenshot::ImageClipboard>().clone();
        let worker = cx.background_executor().spawn(async move {
            let png = model::png(&image, &marks)?;
            #[cfg(target_os = "linux")]
            clipboard.copy(&png)?;
            Ok::<_, anyhow::Error>(png)
        });
        cx.spawn(async move |view, cx| {
            let result = worker.await;
            let _ = view.update(cx, |editor, cx| {
                editor.busy = false;
                editor.status = Some(match result {
                    Ok(_png) => {
                        #[cfg(target_os = "macos")]
                        cx.write_to_clipboard(gpui::ClipboardItem::new_image(
                            &gpui::Image::from_bytes(gpui::ImageFormat::Png, _png),
                        ));
                        "Copied PNG".into()
                    }
                    Err(error) => error.to_string(),
                });
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn save(&mut self, cx: &mut Context<Self>) {
        let folder = self
            .source
            .as_deref()
            .and_then(Path::parent)
            .map(Path::to_path_buf)
            .unwrap_or_else(crate::bar::capture_folder);
        let stem = self
            .source
            .as_deref()
            .and_then(Path::file_stem)
            .and_then(|name| name.to_str())
            .unwrap_or("Snapctl");
        let suffix = if self.has_redaction() {
            "redacted"
        } else {
            "edited"
        };
        let suggestion = format!("{stem}-{suffix}.png");
        let picker = cx.prompt_for_new_path(&folder, Some(&suggestion));
        let image = self.image.clone();
        let marks = self.marks.clone();
        self.busy = true;
        cx.spawn(async move |view, cx| {
            let result = async {
                let Some(path) = picker.await?? else {
                    return Ok(None);
                };
                cx.background_executor()
                    .spawn(async move {
                        save_png(&path, &model::png(&image, &marks)?)?;
                        #[cfg(target_os = "linux")]
                        crate::history::remember(&path);
                        Ok::<_, anyhow::Error>(Some(path))
                    })
                    .await
            }
            .await;
            let _ = view.update(cx, |editor, cx| {
                editor.busy = false;
                editor.status = match result {
                    Ok(Some(path)) => Some(format!("Saved {}", path.display())),
                    Ok(None) => None,
                    Err(error) => Some(error.to_string()),
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn has_redaction(&self) -> bool {
        self.marks
            .iter()
            .any(|mark| matches!(mark, Mark::Redact(_)))
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let key = &event.keystroke;
        let command = key.modifiers.control || key.modifiers.platform;
        match key.key.as_str() {
            "escape" => {
                let _ = window.drop_image(self.preview.clone());
                window.remove_window();
            }
            "tab" if key.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            "z" if command => self.undo(cx),
            "v" if command && self.label_focus.is_focused(window) => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text()) {
                    self.label.push_str(&text);
                    cx.notify();
                }
            }
            "backspace" | "delete" if self.label_focus.is_focused(window) => {
                self.label.pop();
                cx.notify();
            }
            _ if self.label_focus.is_focused(window) && !command => {
                let Some(text) = key.key_char.as_deref() else {
                    return;
                };
                self.label.push_str(text);
                cx.notify();
            }
            _ => return,
        }
        cx.stop_propagation();
    }
}

fn save_png(path: &Path, png: &[u8]) -> Result<()> {
    ensure!(
        path.extension()
            .and_then(|ext| ext.to_str())
            .is_some_and(|ext| ext.eq_ignore_ascii_case("png")),
        "Save the edited screenshot as .png"
    );
    let absolute = std::path::absolute(path)?;
    let folder = absolute
        .parent()
        .context("No screenshot destination folder")?;
    let mut staged = tempfile::NamedTempFile::new_in(folder)?;
    staged.write_all(png)?;
    staged.as_file().sync_all()?;
    staged
        .persist_noclobber(absolute)
        .context("Save PNG without overwriting an existing file")?;
    Ok(())
}

fn choice(
    label: &'static str,
    enabled: bool,
    selected: bool,
    cx: &Context<Editor>,
    action: impl Fn(&mut Editor, &mut Window, &mut Context<Editor>) + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let click = action.clone();
    div()
        .id(label)
        .role(Role::Button)
        .aria_label(label)
        .aria_selected(selected)
        .bg(if selected {
            palette.selected()
        } else {
            palette.elevated
        })
        .rounded_md()
        .px_2()
        .py_1()
        .border_1()
        .border_color(if selected {
            palette.accent
        } else {
            palette.border
        })
        .child(label)
        .when(!enabled, |button| button.opacity(0.55))
        .when(enabled, |button| {
            button
                .focusable()
                .tab_stop(true)
                .cursor_pointer()
                .hover(|style| style.bg(palette.control_hover))
                .focus(|style| style.border_color(palette.focus))
                .on_click(cx.listener(move |editor, _, window, cx| click(editor, window, cx)))
                .on_key_down(
                    cx.listener(move |editor, event: &KeyDownEvent, window, cx| {
                        if matches!(event.keystroke.key.as_str(), "enter" | "space")
                            && !event.is_held
                        {
                            action(editor, window, cx);
                            cx.stop_propagation();
                        }
                    }),
                )
        })
}

impl Render for Editor {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let (frame, region) = self.frame(window);
        let draft = self
            .drag
            .map(|(first, second)| Region::between(first, second));
        div()
            .relative()
            .track_focus(&self.focus)
            .size_full()
            .bg(palette.app)
            .text_color(palette.text)
            .on_key_down(cx.listener(Self::key))
            .child(
                div()
                    .absolute()
                    .left(px(frame.x))
                    .top(px(frame.y))
                    .w(px(frame.size.width as f32 * frame.scale))
                    .h(px(frame.size.height as f32 * frame.scale))
                    .on_mouse_down(MouseButton::Left, cx.listener(Self::down))
                    .on_mouse_move(cx.listener(Self::movement))
                    .on_mouse_up(MouseButton::Left, cx.listener(Self::up))
                    .on_mouse_up_out(MouseButton::Left, cx.listener(Self::up))
                    .child(img(self.preview.clone()).size_full())
                    .when_some(draft, |plane, draft| {
                        plane.child(
                            div()
                                .absolute()
                                .left(px((draft.left - region.left) as f32 * frame.scale))
                                .top(px((draft.top - region.top) as f32 * frame.scale))
                                .w(px((draft.width() as f32 * frame.scale).max(1.)))
                                .h(px((draft.height() as f32 * frame.scale).max(1.)))
                                .border_1()
                                .border_color(palette.accent)
                                .bg(palette.accent.opacity(0.12)),
                        )
                    }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .left_0()
                    .right_0()
                    .h(px(HEADER))
                    .bg(palette.toolbar)
                    .p_2()
                    .gap_2()
                    .flex()
                    .flex_col()
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .children(Tool::ALL.map(|(tool, label)| {
                                choice(
                                    label,
                                    !self.busy,
                                    self.tool == tool,
                                    cx,
                                    move |editor, window, cx| {
                                        editor.tool = tool;
                                        editor.drag = None;
                                        editor.status = None;
                                        if tool == Tool::Text {
                                            window.focus(&editor.label_focus, cx);
                                        }
                                        cx.notify();
                                    },
                                )
                            }))
                            .child(choice(
                                "Undo",
                                !self.busy && !self.marks.is_empty(),
                                false,
                                cx,
                                |editor, _, cx| editor.undo(cx),
                            )),
                    )
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .items_center()
                            .when(self.tool == Tool::Text, |row| {
                                row.child(
                                    div()
                                        .id("markup-label")
                                        .track_focus(&self.label_focus)
                                        .role(Role::TextInput)
                                        .aria_label("Annotation text")
                                        .px_2()
                                        .py_1()
                                        .min_w(px(145.))
                                        .rounded_md()
                                        .bg(palette.elevated)
                                        .border_1()
                                        .border_color(palette.border)
                                        .focus(|style| style.border_color(palette.focus))
                                        .on_click(cx.listener(|editor, _, window, cx| {
                                            window.focus(&editor.label_focus, cx)
                                        }))
                                        .child(if self.label.is_empty() {
                                            "Enter text".into()
                                        } else {
                                            self.label.clone()
                                        }),
                                )
                            })
                            .child(
                                div()
                                    .text_sm()
                                    .text_color(palette.muted)
                                    .child(self.tool.hint()),
                            ),
                    ),
            )
            .when(self.has_redaction() && self.source.is_some(), |view| {
                view.child(
                    div()
                        .absolute()
                        .top(px(HEADER - 24.))
                        .left(px(10.))
                        .text_sm()
                        .text_color(palette.accent)
                        .child("The unredacted original still exists."),
                )
            })
            .child(
                div()
                    .absolute()
                    .bottom_0()
                    .left_0()
                    .right_0()
                    .h(px(FOOTER))
                    .bg(palette.toolbar)
                    .p_2()
                    .flex()
                    .gap_2()
                    .items_center()
                    .child(choice(
                        "Copy PNG",
                        !self.busy,
                        false,
                        cx,
                        |editor, _, cx| editor.copy(cx),
                    ))
                    .child(choice(
                        if self.has_redaction() {
                            "Save Redacted Copy…"
                        } else {
                            "Save Copy…"
                        },
                        !self.busy,
                        false,
                        cx,
                        |editor, _, cx| editor.save(cx),
                    ))
                    .child(
                        div().text_sm().text_color(palette.muted).child(
                            self.status.clone().unwrap_or_else(|| {
                                format!("{} × {}", region.width(), region.height())
                            }),
                        ),
                    ),
            )
    }
}
