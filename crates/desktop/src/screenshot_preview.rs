use crate::screenshot::{self, Delivery, ImageClipboard, Settings};
use crate::theme::{self, Palette};
use anyhow::Result;
use gpui::{
    App, Bounds, Context, Div, FocusHandle, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, img, prelude::*, px, size,
};
use std::{path::PathBuf, sync::Arc};

struct Preview {
    capture: Delivery,
    focus: FocusHandle,
    saved: Option<PathBuf>,
    edit_folder: Option<Arc<tempfile::TempDir>>,
    working: bool,
    needs_folder: bool,
    status: String,
}

pub fn open(capture: Delivery, cx: &mut App) -> Result<()> {
    close(cx);
    let bounds = Bounds::centered(None, theme::window_size(cx, 660., 480.), cx);
    cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            window_min_size: Some(size(px(440.), px(250.))),
            app_id: Some("io.github.s4njee.snapctl".into()),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Screenshot Preview");
            let thumbnail = capture.thumbnail.clone();
            window.on_window_should_close(cx, move |window, _| {
                let _ = window.drop_image(thumbnail.clone());
                true
            });
            cx.new(|cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Preview {
                    status: capture.message(),
                    saved: capture.saved_path(),
                    needs_folder: capture.failed_to_save(),
                    capture,
                    focus,
                    edit_folder: None,
                    working: false,
                }
            })
        },
    )?;
    Ok(())
}

pub fn close(cx: &mut App) {
    for window in cx
        .windows()
        .into_iter()
        .filter_map(|window| window.downcast::<Preview>())
    {
        let _ = window.update(cx, Preview::dismiss);
    }
}

impl Preview {
    fn dismiss(&mut self, window: &mut Window, _: &mut Context<Self>) {
        let _ = window.drop_image(self.capture.thumbnail.clone());
        window.remove_window();
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        match event.keystroke.key.as_str() {
            "escape" => self.dismiss(window, cx),
            "tab" if event.keystroke.modifiers.shift => window.focus_prev(cx),
            "tab" => window.focus_next(cx),
            _ => return,
        }
        cx.stop_propagation();
    }

    fn copy(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        let clipboard = cx.global::<ImageClipboard>().clone();
        let png = self.capture.png.clone();
        self.run(cx, async move {
            clipboard.copy(&png)?;
            Ok("Copied PNG".into())
        });
    }

    fn save_as(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let settings = &self.capture.settings;
        let folder = self
            .saved
            .as_ref()
            .and_then(|path| path.parent())
            .map(PathBuf::from)
            .unwrap_or_else(|| settings.output_folder());
        let format = settings.format;
        let suggestion = settings
            .name_template
            .filename(self.capture.captured_at, 1, format);
        let destination = cx.prompt_for_new_path(&folder, Some(&suggestion));
        let png = self.capture.png.clone();
        self.working = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let result = match destination.await {
                Ok(Ok(Some(chosen))) => cx
                    .background_executor()
                    .spawn(async move {
                        screenshot::save_as(&png, chosen, format)
                            .inspect(|path| crate::history::remember(path))
                    })
                    .await
                    .map(Some),
                Ok(Ok(None)) => Ok(None),
                Ok(Err(error)) => Err(error),
                Err(error) => Err(error.into()),
            };
            let _ = view.update(cx, |preview, cx| preview.finish_save(result, cx));
        })
        .detach();
    }

    fn retry_in_folder(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.working {
            return;
        }
        let pick = screenshot::choose_folder(cx);
        let mut settings = self.capture.settings.clone();
        let png = self.capture.png.clone();
        let captured_at = self.capture.captured_at;
        self.working = true;
        cx.notify();
        cx.spawn(async move |view, cx| {
            let mut saved_folder = None;
            let result = match pick.await {
                Ok(Some(folder)) => {
                    settings.folder = Some(folder.clone());
                    cx.background_executor()
                        .spawn(async move {
                            screenshot::save(&png, &settings, captured_at)
                                .inspect(|path| crate::history::remember(path))
                        })
                        .await
                        .map(|path| {
                            saved_folder = Some(folder);
                            Some(path)
                        })
                }
                Ok(None) => Ok(None),
                Err(error) => Err(error),
            };
            let _ = view.update(cx, |preview, cx| {
                preview.finish_save(result, cx);
                if let Some(folder) = saved_folder {
                    let settings = cx.global_mut::<Settings>();
                    settings.folder = Some(folder);
                    if let Err(error) = settings.save() {
                        preview
                            .status
                            .push_str(&format!(". Could not remember folder. {error}"));
                    }
                }
            });
        })
        .detach();
    }

    fn finish_save(&mut self, result: Result<Option<PathBuf>>, cx: &mut Context<Self>) {
        self.working = false;
        match result {
            Ok(Some(path)) => {
                self.status = format!("Saved to {}", path.display());
                self.saved = Some(path);
                self.needs_folder = false;
            }
            Ok(None) => {}
            Err(error) => {
                self.status = format!("Could not save screenshot. {error:#}");
                self.needs_folder = true;
            }
        }
        cx.notify();
    }

    fn edit(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if self.edit_folder.is_none() {
            match tempfile::tempdir() {
                Ok(folder) => self.edit_folder = Some(Arc::new(folder)),
                Err(error) => {
                    self.status = format!("Could not prepare an editable copy. {error}");
                    cx.notify();
                    return;
                }
            }
        }
        let folder = self.edit_folder.as_ref().unwrap().clone();
        let png = self.capture.png.clone();
        self.run(cx, async move {
            let path = folder.path().join("Snapctl.png");
            if !path.try_exists()? {
                screenshot::save_as(&png, path.clone(), screenshot::Format::Png)?;
            }
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)?;
            ashpd::desktop::open_uri::OpenFileRequest::default()
                .writeable(true)
                .ask(true)
                .send_file(&file)
                .await?
                .response()?;
            Ok("Opened an editable copy. Save your changes from the editor.".into())
        });
    }

    fn reveal(&mut self, _: &mut Window, cx: &mut Context<Self>) {
        if let Some(path) = &self.saved {
            cx.reveal_path(path);
        }
    }

    fn run(
        &mut self,
        cx: &mut Context<Self>,
        work: impl Future<Output = Result<String>> + Send + 'static,
    ) {
        if self.working {
            return;
        }
        self.working = true;
        cx.notify();
        let task = cx.background_executor().spawn(work);
        cx.spawn(async move |view, cx| {
            let status = task.await.unwrap_or_else(|error| format!("{error:#}"));
            let _ = view.update(cx, |preview, cx| {
                preview.working = false;
                preview.status = status;
                cx.notify();
            });
        })
        .detach();
    }

    fn action(
        &self,
        label: &'static str,
        enabled: bool,
        cx: &Context<Self>,
        apply: fn(&mut Self, &mut Window, &mut Context<Self>),
    ) -> Stateful<Div> {
        let palette = Palette::current(cx);
        div()
            .id(label)
            .role(Role::Button)
            .aria_label(label)
            .px_3()
            .py_2()
            .rounded(px(3.))
            .border_1()
            .border_color(palette.border)
            .bg(palette.elevated)
            .when(!enabled, |button| button.opacity(0.5))
            .when(enabled, |button| {
                button
                    .focusable()
                    .tab_stop(true)
                    .cursor_pointer()
                    .focus(|style| style.border_color(palette.focus))
                    .hover(|style| style.bg(palette.control_hover))
                    .on_click(cx.listener(move |preview, _, window, cx| apply(preview, window, cx)))
                    .on_key_down(
                        cx.listener(move |preview, event: &KeyDownEvent, window, cx| {
                            if matches!(event.keystroke.key.as_str(), "enter" | "space")
                                && !event.is_held
                            {
                                apply(preview, window, cx);
                                cx.stop_propagation();
                            }
                        }),
                    )
            })
            .child(label)
    }
}

impl Render for Preview {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let (width, height) = self.capture.dimensions;
        div()
            .track_focus(&self.focus)
            .on_key_down(cx.listener(Self::key))
            .size_full()
            .flex()
            .flex_col()
            .bg(palette.app)
            .text_color(palette.text)
            .font_family("IBM Plex Sans")
            .text_size(palette.px(14.))
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .p_3()
                    .child(img(self.capture.thumbnail.clone()).size_full()),
            )
            .child(
                div()
                    .flex()
                    .flex_wrap()
                    .items_center()
                    .gap_2()
                    .px_3()
                    .py_2()
                    .bg(palette.toolbar)
                    .child(self.action("Copy", !self.working, cx, Self::copy))
                    .child(self.action("Save As…", !self.working, cx, Self::save_as))
                    .child(self.action("Edit…", !self.working, cx, Self::edit))
                    .child(self.action("Reveal", self.saved.is_some(), cx, Self::reveal))
                    .when(self.needs_folder, |row| {
                        row.child(self.action(
                            "Choose folder…",
                            !self.working,
                            cx,
                            Self::retry_in_folder,
                        ))
                    })
                    .child(
                        div()
                            .ml_auto()
                            .text_color(palette.muted)
                            .child(format!("{width} × {height} px")),
                    ),
            )
            .child(
                div()
                    .px_3()
                    .py_2()
                    .text_color(palette.muted)
                    .child(self.status.clone()),
            )
    }
}
