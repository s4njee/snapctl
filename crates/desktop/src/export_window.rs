use crate::theme::{self, Palette};
use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use snapctl_capture::export::{self, Capabilities, Control, Crop, Edits, Media, Preset, Quality};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

struct Panel {
    source: PathBuf,
    focus: FocusHandle,
    capabilities: Option<Arc<Capabilities>>,
    media: Option<Media>,
    preset: Preset,
    fields: [String; 5],
    selected_field: Option<usize>,
    quality: Quality,
    remove_audio: bool,
    stream_copy: bool,
    working: bool,
    control: Option<Arc<Control>>,
    progress: Option<f64>,
    last_destination: Option<PathBuf>,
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
    let bounds = Bounds::centered(None, theme::window_size(cx, 680., 740.), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(490.), px(430.))),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Export Recording");
            theme::observe_window(window, cx);
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                let handle: gpui::WeakEntity<Panel> = cx.weak_entity();
                window.on_window_should_close(cx, move |_, cx| {
                    if let Some(panel) = handle.upgrade() {
                        panel.read(cx).cancel();
                    }
                    true
                });
                let inspect = source.clone();
                let worker = cx.background_executor().spawn(async move {
                    Ok::<_, anyhow::Error>((Capabilities::discover()?, export::inspect(&inspect)?))
                });
                cx.spawn(async move |panel, cx| {
                    let result = worker.await;
                    let _ = panel.update(cx, |panel: &mut Panel, cx| {
                        match result {
                            Ok((capabilities, media)) => {
                                panel.capabilities = Some(Arc::new(capabilities));
                                panel.media = Some(media);
                            }
                            Err(error) => panel.notice = Some(format!("{error:#}")),
                        }
                        cx.notify();
                    });
                })
                .detach();
                Panel {
                    source,
                    focus,
                    capabilities: None,
                    media: None,
                    preset: Preset::Compatible,
                    fields: Default::default(),
                    selected_field: None,
                    quality: Quality::Standard,
                    remove_audio: false,
                    stream_copy: false,
                    working: false,
                    control: None,
                    progress: None,
                    last_destination: None,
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
    fn edits(&self) -> Result<Edits> {
        let [start, end, crop, width, fps] = &self.fields;
        let crop = if crop.is_empty() {
            None
        } else {
            let values = crop
                .split(',')
                .map(|value| value.trim().parse::<u32>())
                .collect::<std::result::Result<Vec<_>, _>>()
                .context("Enter crop as x,y,width,height")?;
            let &[x, y, width, height] = values.as_slice() else {
                anyhow::bail!("Enter crop as x,y,width,height");
            };
            Some(Crop {
                x,
                y,
                width,
                height,
            })
        };
        Ok(Edits {
            start: if start.is_empty() {
                0.
            } else {
                start.parse().context("Enter the start in seconds")?
            },
            end: field_value(end, "end in seconds")?,
            crop,
            width: field_value(width, "output width")?,
            fps: field_value(fps, "output frame rate")?,
            quality: self.quality,
            remove_audio: self.remove_audio,
            stream_copy: self.stream_copy,
        })
    }

    fn cancel(&self) {
        if let Some(control) = &self.control {
            control.cancel();
        }
    }

    fn start(&mut self, cx: &mut Context<Self>) {
        self.start_to(None, cx);
    }

    fn retry(&mut self, cx: &mut Context<Self>) {
        self.start_to(self.last_destination.clone(), cx);
    }

    fn start_to(&mut self, retry: Option<PathBuf>, cx: &mut Context<Self>) {
        let (Some(capabilities), Some(media)) = (self.capabilities.clone(), self.media.as_ref())
        else {
            return;
        };
        if self.working {
            return;
        }
        let preset = self.preset;
        let job = self.edits().and_then(|edits| {
            let duration = edits.duration(media)?;
            if edits.stream_copy {
                edits.check_copy(media, preset)?;
            } else {
                capabilities.encoder(preset)?;
            }
            Ok((edits, duration))
        });
        let (edits, duration) = match job {
            Ok(job) => job,
            Err(error) => {
                self.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.working = true;
        self.notice = None;
        self.progress = None;
        self.last_destination = None;
        let source = self.source.clone();
        let picker = retry.is_none().then(|| {
            let parent = source.parent().unwrap_or(Path::new("."));
            let stem = source
                .file_stem()
                .and_then(|name| name.to_str())
                .unwrap_or("Snapctl");
            let suggestion = format!("{stem}-export.{}", preset.extension());
            cx.prompt_for_new_path(parent, Some(&suggestion))
        });
        cx.spawn(async move |panel, cx| {
            let mut attempted = None;
            let result = async {
                let destination = match picker {
                    Some(picker) => picker.await??,
                    None => retry,
                };
                let Some(destination) = destination else {
                    return Ok(None);
                };
                attempted = Some(destination.clone());
                let control = Arc::new(Control::default());
                let _ = panel.update(cx, |panel, cx| {
                    panel.control = Some(control.clone());
                    panel.progress = Some(0.);
                    cx.notify();
                });
                let progress = control.clone();
                let source = source.clone();
                let worker = cx.background_executor().spawn(async move {
                    export::render(
                        &source,
                        &destination,
                        preset,
                        edits,
                        &capabilities,
                        &control,
                    )?;
                    Ok::<_, anyhow::Error>(Some(destination))
                });
                let view = panel.clone();
                let reporting = cx.spawn(async move |cx| {
                    loop {
                        cx.background_executor()
                            .timer(Duration::from_millis(100))
                            .await;
                        if !view
                            .update(cx, |panel, cx| {
                                if !panel
                                    .control
                                    .as_ref()
                                    .is_some_and(|active| Arc::ptr_eq(active, &progress))
                                {
                                    return false;
                                }
                                panel.progress =
                                    Some((progress.position() / duration).clamp(0., 0.99));
                                cx.notify();
                                true
                            })
                            .unwrap_or(false)
                        {
                            break;
                        }
                    }
                });
                let completed = worker.await;
                drop(reporting);
                completed
            }
            .await;
            let _ = panel.update(cx, |panel, cx| {
                panel.working = false;
                panel.control = None;
                panel.progress = None;
                panel.notice = match result {
                    Ok(Some(path)) => Some(format!("Exported {}", path.display())),
                    Ok(None) => None,
                    Err(error) => {
                        panel.last_destination = attempted;
                        Some(error.to_string())
                    }
                };
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn field_key(&mut self, index: usize, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let key = &event.keystroke;
        let command = key.modifiers.control || key.modifiers.platform;
        let field = &mut self.fields[index];
        let last = self.selected_field == Some(index);
        match key.key.as_str() {
            "a" if command => self.selected_field = Some(index),
            "v" if command => {
                if let Some(text) = cx.read_from_clipboard().and_then(|item| item.text())
                    && text.len() <= 48
                    && text
                        .chars()
                        .all(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '.' | ' '))
                {
                    *field = text;
                    self.selected_field = None;
                }
            }
            "backspace" | "delete" => {
                if last {
                    field.clear();
                } else {
                    field.pop();
                }
                self.selected_field = None;
            }
            _ => {
                let Some(text) = key.key_char.as_deref() else {
                    return;
                };
                if !text
                    .chars()
                    .all(|ch| ch.is_ascii_digit() || matches!(ch, ',' | '.' | ' '))
                {
                    return;
                }
                if last {
                    field.clear();
                }
                if field.len() + text.len() <= 48 {
                    field.push_str(text);
                }
                self.selected_field = None;
            }
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn field(
        &self,
        index: usize,
        label: &'static str,
        placeholder: String,
        width: f32,
        cx: &Context<Self>,
    ) -> Div {
        let palette = Palette::current(cx);
        let text = &self.fields[index];
        div()
            .flex()
            .flex_col()
            .gap_1()
            .w(px(width))
            .child(div().text_sm().child(label))
            .child(
                div()
                    .id(("export-field", index))
                    .role(Role::TextInput)
                    .aria_label(label)
                    .text_color(if text.is_empty() {
                        palette.muted
                    } else {
                        palette.text
                    })
                    .bg(if self.selected_field == Some(index) {
                        palette.selected()
                    } else {
                        palette.elevated
                    })
                    .border_1()
                    .border_color(palette.border)
                    .rounded_md()
                    .px_2()
                    .py_1()
                    .when(!self.working, |field| {
                        field
                            .focusable()
                            .tab_stop(true)
                            .focus(|style| style.border_color(palette.focus))
                            .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
                                panel.field_key(index, event, cx)
                            }))
                    })
                    .child(if text.is_empty() {
                        placeholder
                    } else {
                        text.clone()
                    }),
            )
    }

    fn edit_controls(&self, cx: &Context<Self>) -> Div {
        let end = self
            .media
            .as_ref()
            .map_or_else(|| "End".into(), |media| format!("{:.3}", media.duration));
        div().flex().flex_col().gap_2()
            .child(div().flex().gap_2().flex_wrap()
                .child(self.field(0, "Start (s)", "0".into(), 92., cx))
                .child(self.field(1, "End (s)", end, 92., cx))
                .child(self.field(2, "Crop x,y,w,h", "Whole frame".into(), 148., cx))
                .child(self.field(3, "Width", "Source".into(), 82., cx))
                .child(self.field(4, "FPS", "Source".into(), 67., cx)))
            .child(div().flex().gap_2().flex_wrap()
                .children([Quality::Compact, Quality::Standard, Quality::High].map(|quality| {
                    button(quality.label(), div().child(quality.label()), !self.working,
                           self.quality == quality, cx, move |panel, cx| {
                               panel.quality = quality;
                               cx.notify();
                           })
                }))
                .child(button("export-mute", div().child(if self.remove_audio { "Audio off" } else { "Keep audio" }),
                    !self.working, self.remove_audio, cx, |panel, cx| {
                        panel.remove_audio = !panel.remove_audio;
                        cx.notify();
                    }))
                .child(button("export-copy", div().child("Copy streams"), !self.working, self.stream_copy, cx,
                    |panel, cx| {
                        panel.stream_copy = !panel.stream_copy;
                        cx.notify();
                    })))
            .child(div().text_sm().text_color(Palette::current(cx).muted)
                .child("Copy streams preserves compatible video and audio. Cuts and effects re-encode video."))
    }
}

fn field_value<T: std::str::FromStr>(text: &str, field: &str) -> Result<Option<T>> {
    if text.is_empty() {
        return Ok(None);
    }
    let value = text
        .parse()
        .map_err(|_| anyhow::anyhow!("Enter the {field}"))?;
    Ok(Some(value))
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
            && self.media.is_some()
            && self
                .capabilities
                .as_ref()
                .is_some_and(|caps| self.stream_copy || caps.encoder(self.preset).is_ok());
        div()
            .track_focus(&self.focus)
            .size_full()
            .p_4()
            .flex()
            .flex_col()
            .gap_3()
            .bg(palette.app)
            .text_color(palette.text)
            .on_key_down(cx.listener(|panel, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "escape" => {
                        panel.cancel();
                        window.remove_window();
                    }
                    "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
                    "tab" => window.focus_next(cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            .child(div().text_color(palette.muted).child(source))
            .child(self.edit_controls(cx))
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
                            !self.working
                                && (self.stream_copy || matches!(capability, Some(Ok(_)))),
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
            .when_some(self.progress, |panel, progress| {
                panel.child(
                    div()
                        .id("export-progress")
                        .role(Role::Status)
                        .child(format!("Exporting… {:.0}%", progress * 100.))
                        .child(
                            div().h(px(3.)).bg(palette.elevated).child(
                                div()
                                    .h_full()
                                    .w(gpui::relative(progress as f32))
                                    .bg(palette.accent),
                            ),
                        ),
                )
            })
            .child(
                div()
                    .flex()
                    .gap_2()
                    .child(button(
                        "export",
                        div().child("Export…"),
                        enabled,
                        false,
                        cx,
                        Panel::start,
                    ))
                    .when(self.control.is_some(), |row| {
                        row.child(button(
                            "export-cancel",
                            div().child("Cancel"),
                            true,
                            false,
                            cx,
                            |panel, _| panel.cancel(),
                        ))
                    })
                    .when(self.last_destination.is_some(), |row| {
                        row.child(button(
                            "export-retry",
                            div().child("Retry"),
                            enabled,
                            false,
                            cx,
                            Panel::retry,
                        ))
                    }),
            )
    }
}
