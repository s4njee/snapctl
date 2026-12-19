use crate::theme::Palette;
use gpui::{
    App, Bounds, Context, Render, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use std::{path::PathBuf, time::SystemTime};

#[derive(Default)]
struct Recents {
    files: Option<Result<Vec<PathBuf>, String>>,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Recents>())
    {
        let _ = window.update(cx, |recents, window, cx| {
            window.activate_window();
            recents.refresh(cx);
        });
        return;
    }
    let bounds = Bounds::centered(None, size(px(460.), px(360.)), cx);
    if let Err(error) = cx.open_window(
        WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(bounds)),
            ..Default::default()
        },
        |window, cx| {
            window.set_window_title("Snapctl Recent Captures");
            cx.new(|cx| {
                let mut recent = Recents::default();
                recent.refresh(cx);
                recent
            })
        },
    ) {
        eprintln!("Open recent captures. {error}");
    }
}

impl Recents {
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let captures = crate::bar::capture_folder();
        let screenshots = cx.global::<crate::screenshot::Settings>().output_folder();
        let worker = cx
            .background_executor()
            .spawn(async move { scan([captures, screenshots]).map_err(|error| error.to_string()) });
        cx.spawn(async move |view, cx| {
            let result = worker.await;
            let _ = view.update(cx, |recents, cx| {
                recents.files = Some(result);
                cx.notify();
            });
        })
        .detach();
    }
}

fn scan(folders: [PathBuf; 2]) -> std::io::Result<Vec<PathBuf>> {
    let mut recent = Vec::new();
    let mut visited = std::collections::HashSet::new();
    for (index, folder) in folders.into_iter().enumerate() {
        if !folder.try_exists()? || !visited.insert(folder.canonicalize()?) {
            continue;
        }
        for entry in std::fs::read_dir(folder)? {
            let entry = entry?;
            if entry.file_type()?.is_file()
                && (index == 0 || entry.file_name().to_string_lossy().starts_with("Snapctl-"))
                && entry
                    .path()
                    .extension()
                    .and_then(|ext| ext.to_str())
                    .is_some_and(|ext| {
                        matches!(ext, "png" | "jpg" | "webp" | "avif" | "mkv" | "mp4")
                    })
            {
                let path = entry.path().canonicalize()?;
                let modified = entry
                    .metadata()?
                    .modified()
                    .unwrap_or(SystemTime::UNIX_EPOCH);
                recent.push((modified, path));
            }
        }
    }
    recent.sort_unstable_by(|first, second| second.cmp(first));
    Ok(recent.into_iter().take(20).map(|(_, path)| path).collect())
}

impl Render for Recents {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::current(cx);
        let mut content = div()
            .id("recents")
            .size_full()
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap_2()
            .p_4()
            .bg(palette.app)
            .text_color(palette.text);
        match &self.files {
            None => content = content.child("Loading…"),
            Some(Ok(files)) if files.is_empty() => content = content.child("No captures yet."),
            Some(Err(error)) => {
                content = content.child(format!("Could not read recent captures. {error}"))
            }
            Some(Ok(files)) => {
                for (index, path) in files.iter().enumerate() {
                    let path = path.clone();
                    let label = path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    content = content.child(
                        div()
                            .id(("capture", index))
                            .p_2()
                            .rounded(px(4.))
                            .bg(palette.elevated)
                            .hover(|style| style.bg(palette.control_hover))
                            .cursor_pointer()
                            .on_click(move |_, _, cx| cx.reveal_path(&path))
                            .child(label),
                    );
                }
            }
        }
        content
    }
}
