use crate::theme::{self, Palette};
use anyhow::{Context as _, Result};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, Image, ImageFormat, KeyDownEvent, Render, Role,
    Stateful, Window, WindowBounds, WindowOptions, div, img, prelude::*, px, size,
};
use snapctl_capture::export::{
    self, Capabilities, Control, Crop, Edits, Media, Preset, Quality,
    animation::{self, Avif, Dither, Gif, Repeat},
};
use std::{
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum Destination {
    #[default]
    Video,
    Gif,
    Avif,
}

enum Output {
    Video(Preset),
    Gif(Gif),
    Avif(Avif),
}

struct Preview {
    frames: Vec<Arc<Image>>,
    fps: u32,
    index: usize,
}

struct Panel {
    source: PathBuf,
    focus: FocusHandle,
    capabilities: Option<Arc<Capabilities>>,
    media: Option<Media>,
    preset: Preset,
    fields: [String; 8],
    destination: Destination,
    dither: Dither,
    preview: Option<Preview>,
    previewing: bool,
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
                    destination: Destination::Video,
                    dither: Dither::default(),
                    preview: None,
                    previewing: false,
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
        let [start, end, crop, width, fps, ..] = &self.fields;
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
        let kind = self.destination;
        let job = self.edits().and_then(|edits| {
            let duration = edits.duration(media)?;
            let output = match kind {
                Destination::Gif => {
                    animation::gif_available(&capabilities)?;
                    animation::size(edits, media)?;
                    Output::Gif(Gif {
                        dither: self.dither,
                        repeat: self.repeat()?,
                    })
                }
                Destination::Video => {
                    if edits.stream_copy {
                        edits.check_copy(media, preset)?;
                    } else {
                        capabilities.encoder(preset)?;
                    }
                    Output::Video(preset)
                }
                Destination::Avif => {
                    animation::avif_available(&capabilities)?;
                    animation::size(edits, media)?;
                    Output::Avif(self.avif()?)
                }
            };
            Ok((edits, duration, output))
        });
        let (edits, duration, output) = match job {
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
            let extension = match kind {
                Destination::Video => preset.extension(),
                Destination::Gif => "gif",
                Destination::Avif => "avif",
            };
            let suggestion = format!("{stem}-export.{extension}");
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
                    match output {
                        Output::Video(preset) => export::render(
                            &source,
                            &destination,
                            preset,
                            edits,
                            &capabilities,
                            &control,
                        )?,
                        Output::Gif(gif) => animation::render_gif(
                            &source,
                            &destination,
                            edits,
                            gif,
                            &capabilities,
                            &control,
                        )?,
                        Output::Avif(avif) => animation::render_avif(
                            &source,
                            &destination,
                            edits,
                            avif,
                            &capabilities,
                            &control,
                        )?,
                    }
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

    fn avif(&self) -> Result<Avif> {
        let options = Avif {
            quality: field_value(&self.fields[6], "AVIF quality")?.unwrap_or(75),
            speed: field_value(&self.fields[7], "AVIF speed")?.unwrap_or(6),
            repeat: self.repeat()?,
        };
        anyhow::ensure!(
            options.quality <= 100 && options.speed <= 8,
            "Use quality 0–100 and speed 0–8"
        );
        Ok(options)
    }

    fn preview_avif(&mut self, cx: &mut Context<Self>) {
        let Some(capabilities) = self.capabilities.clone() else {
            return;
        };
        let (edits, settings) = match self.edits().and_then(|edits| Ok((edits, self.avif()?))) {
            Ok(pair) => pair,
            Err(error) => {
                self.notice = Some(error.to_string());
                cx.notify();
                return;
            }
        };
        self.previewing = true;
        self.preview = None;
        self.notice = None;
        let source = self.source.clone();
        let worker = cx
            .background_executor()
            .spawn(async move { animation::preview_avif(&source, edits, settings, &capabilities) });
        cx.spawn(async move |panel, cx| {
            let result = worker.await;
            let _ = panel.update(cx, |panel, cx| {
                panel.previewing = false;
                match result {
                    Ok(preview) => {
                        panel.preview = Some(Preview {
                            frames: preview
                                .frames
                                .into_iter()
                                .map(|frame| Arc::new(Image::from_bytes(ImageFormat::Png, frame)))
                                .collect(),
                            fps: preview.fps,
                            index: 0,
                        })
                    }
                    Err(error) => panel.notice = Some(error.to_string()),
                }
                cx.notify();
            });
        })
        .detach();
        cx.notify();
    }

    fn field_key(&mut self, index: usize, event: &KeyDownEvent, cx: &mut Context<Self>) {
        if self.working || self.previewing {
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
        self.preview = None;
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
                    .when(!self.working && !self.previewing, |field| {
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

    fn repeat(&self) -> Result<Repeat> {
        Ok(
            match field_value::<u16>(&self.fields[5], "number of plays")?.unwrap_or(0) {
                0 => Repeat::Forever,
                1 => Repeat::Once,
                plays => Repeat::Additional(plays - 1),
            },
        )
    }

    fn edit_controls(&self, cx: &Context<Self>) -> Div {
        let end = self
            .media
            .as_ref()
            .map_or_else(|| "End".into(), |media| format!("{:.3}", media.duration));
        let animated = self.destination != Destination::Video;
        let gif = self.destination == Destination::Gif;
        let avif = self.destination == Destination::Avif;
        let width_hint = if animated { "Up to 480" } else { "Source" };
        let fps_hint = if animated { "10" } else { "Source" };
        let info = self
            .media
            .as_ref()
            .and_then(|media| animation::size(self.edits().ok()?, media).ok());
        div()
            .flex()
            .flex_col()
            .gap_2()
            .child(
                div().flex().gap_2().flex_wrap().children(
                    [
                        (Destination::Video, "Video"),
                        (Destination::Gif, "Animated GIF"),
                        (Destination::Avif, "Animated AVIF"),
                    ]
                    .map(|(destination, label)| {
                        button(
                            label,
                            div().child(label),
                            !self.working && !self.previewing,
                            self.destination == destination,
                            cx,
                            move |panel, cx| {
                                panel.destination = destination;
                                panel.last_destination = None;
                                panel.preview = None;
                                cx.notify();
                            },
                        )
                    }),
                ),
            )
            .child(
                div()
                    .flex()
                    .gap_2()
                    .flex_wrap()
                    .child(self.field(0, "Start (s)", "0".into(), 85., cx))
                    .child(self.field(1, "End (s)", end, 85., cx))
                    .child(self.field(2, "Crop x,y,w,h", "Whole frame".into(), 132., cx))
                    .child(self.field(3, "Width", width_hint.into(), 80., cx))
                    .child(self.field(4, "FPS", fps_hint.into(), 64., cx))
                    .when(animated, |row| {
                        row.child(self.field(5, "Plays", "Forever".into(), 75., cx))
                    }),
            )
            .when(!animated, |panel| panel.child(self.video_controls(cx)))
            .when(avif, |panel| panel.child(self.avif_controls(cx)))
            .when(gif, |panel| {
                panel
                    .child(
                        div()
                            .flex()
                            .gap_2()
                            .flex_wrap()
                            .children(Dither::ALL.map(|dither| {
                                button(
                                    dither.label(),
                                    div().child(dither.label()),
                                    !self.working,
                                    self.dither == dither,
                                    cx,
                                    move |panel, cx| {
                                        panel.dither = dither;
                                        cx.notify();
                                    },
                                )
                            })),
                    )
                    .child(
                        div()
                            .text_sm()
                            .text_color(Palette::current(cx).muted)
                            .child(info.map_or_else(
                                || "Choose a valid range and size. GIF omits audio.".into(),
                                |size| {
                                    let repeats = self.repeat().map_or_else(
                                        |_| "Invalid play count".into(),
                                        |repeat| match repeat {
                                            Repeat::Forever => "Loops forever".into(),
                                            Repeat::Once => "Plays once".into(),
                                            Repeat::Additional(count) => {
                                                format!("Plays {} times", count + 1)
                                            }
                                        },
                                    );
                                    format!(
                                        "{} × {} · {} fps · {repeats} · About {:.1} MB · No audio",
                                        size.width,
                                        size.height,
                                        size.fps,
                                        size.gif_estimate() as f64 / 1_000_000.
                                    )
                                },
                            )),
                    )
            })
    }

    fn avif_controls(&self, cx: &Context<Self>) -> Div {
        let palette = Palette::current(cx);
        let available = self
            .capabilities
            .as_ref()
            .map(|caps| animation::avif_available(caps));
        div().flex().flex_col().gap_2()
            .child(div().flex().gap_2().items_end().flex_wrap()
                .child(self.field(6, "Quality (0–100)", "75".into(), 120., cx))
                .child(self.field(7, "Speed (0–8)", "6".into(), 110., cx))
                .child(button("preview-avif", div().child(if self.previewing { "Decoding preview…" } else { "Preview frames" }),
                    !self.working && !self.previewing && matches!(available, Some(Ok(()))), false, cx, Panel::preview_avif)))
            .child(div().text_sm().text_color(palette.muted).child(
                match available {
                    Some(Err(error)) => format!("Unavailable · {error}"),
                    Some(Ok(())) => "Export only · Software · No audio. Some viewers display only the first frame.".into(),
                    None => "Checking FFmpeg…".into(),
                }))
            .when_some(self.preview.as_ref(), |view, preview| {
                view.child(img(preview.frames[preview.index].clone())
                    .max_h(px(180.)).max_w_full().object_fit(gpui::ObjectFit::Contain))
                    .child(div().flex().items_center().gap_2()
                        .child(button("previous-frame", div().child("Previous"), preview.index > 0, false, cx, |panel, cx| {
                            if let Some(preview) = panel.preview.as_mut() {
                                preview.index = preview.index.saturating_sub(1);
                                cx.notify();
                            }
                        }))
                        .child(format!("Frame {} of {} · {} fps", preview.index + 1, preview.frames.len(), preview.fps))
                        .child(button("next-frame", div().child("Next"), preview.index + 1 < preview.frames.len(), false, cx, |panel, cx| {
                            if let Some(preview) = panel.preview.as_mut() {
                                preview.index = (preview.index + 1).min(preview.frames.len() - 1);
                                cx.notify();
                            }
                        })))
            })
    }

    fn video_controls(&self, cx: &Context<Self>) -> Div {
        div().flex().flex_col().gap_2()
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
            && !self.previewing
            && self.media.is_some()
            && self
                .capabilities
                .as_ref()
                .is_some_and(|caps| match self.destination {
                    Destination::Video => self.stream_copy || caps.encoder(self.preset).is_ok(),
                    Destination::Gif => animation::gif_available(caps).is_ok(),
                    Destination::Avif => animation::avif_available(caps).is_ok(),
                });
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
            .when(self.destination == Destination::Video, |panel| {
                panel.child(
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
            })
            .when(self.destination == Destination::Gif, |panel| {
                let status = self
                    .capabilities
                    .as_ref()
                    .map(|caps| animation::gif_available(caps));
                panel.child(div().text_color(palette.muted).child(match status {
                    Some(Ok(())) => "Export only · Software".into(),
                    Some(Err(error)) => format!("Unavailable · {error}"),
                    None => "Checking FFmpeg…".into(),
                }))
            })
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
