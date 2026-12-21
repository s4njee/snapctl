//! Persistent, single-worker video export queue.
use crate::theme::{self, Palette};
use anyhow::{Context as _, Result, ensure};
use gpui::{
    App, Bounds, Context, Div, FocusHandle, Global, KeyDownEvent, Render, Role, Stateful, Window,
    WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use serde::{Deserialize, Serialize};
use snapctl_capture::export::{
    self, Capabilities, Control, Edits, Preset,
    animation::{self, Avif, Gif},
};
use std::{
    io::ErrorKind,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};

#[derive(Clone, Copy, Deserialize, Serialize)]
pub enum Output {
    Video(Preset),
    Gif(Gif),
    Avif(Avif),
}

#[derive(Clone, Deserialize, Serialize)]
struct Job {
    id: u64,
    source: PathBuf,
    destination: PathBuf,
    edits: Edits,
    output: Output,
    duration: f64,
    status: Status,
}

#[derive(Clone, Deserialize, Serialize, PartialEq)]
enum Status {
    Queued,
    Running,
    Completed,
    Cancelled,
    Failed(String),
    Interrupted,
}

impl Status {
    fn retryable(&self) -> bool {
        matches!(self, Self::Failed(_) | Self::Interrupted | Self::Cancelled)
    }
}

struct Active {
    id: u64,
    control: Arc<Control>,
    finished: Arc<AtomicBool>,
}

struct Queue {
    path: Result<PathBuf>,
    jobs: Vec<Job>,
    active: Option<Active>,
    recording: bool,
    quitting: bool,
    error: Option<String>,
}

impl Global for Queue {}

fn queue_path() -> Result<PathBuf> {
    let home = || std::env::var_os("HOME").map(PathBuf::from);
    #[cfg(target_os = "macos")]
    let directory =
        home().map(|home| home.join("Library/Application Support/io.github.s4njee.snapctl"));
    #[cfg(target_os = "linux")]
    let directory = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .map(|path| path.join("snapctl"))
        .or_else(|| home().map(|home| home.join(".local/state/snapctl")));
    Ok(directory
        .context("No local state directory")?
        .join("export-queue.json"))
}

fn load(path: &Path) -> Result<Vec<Job>> {
    let mut jobs: Vec<Job> = match std::fs::read(path) {
        Ok(bytes) => serde_json::from_slice(&bytes).context("Read export queue")?,
        Err(error) if error.kind() == ErrorKind::NotFound => Vec::new(),
        Err(error) => return Err(error.into()),
    };
    for job in &mut jobs {
        if job.status == Status::Running {
            job.status = Status::Interrupted;
        }
    }
    Ok(jobs)
}

fn store(path: &Path, jobs: &[Job]) -> Result<()> {
    let folder = path.parent().context("No export queue directory")?;
    std::fs::create_dir_all(folder)?;
    let mut stage = tempfile::NamedTempFile::new_in(folder)?;
    serde_json::to_writer(&mut stage, jobs).context("Serialize export queue")?;
    stage.as_file().sync_all()?;
    stage.persist(path).context("Save export queue")?;
    Ok(())
}

impl Queue {
    fn update(&mut self, change: impl FnOnce(&mut Vec<Job>) -> Result<()>) -> Result<()> {
        let mut jobs = self.jobs.clone();
        change(&mut jobs)?;
        store(
            self.path
                .as_deref()
                .map_err(|error| anyhow::anyhow!("{error}"))?,
            &jobs,
        )?;
        self.jobs = jobs;
        self.error = None;
        Ok(())
    }

    fn status(&mut self, id: u64, status: Status) -> Result<()> {
        self.update(|jobs| {
            let job = jobs
                .iter_mut()
                .find(|job| job.id == id)
                .context("Export job disappeared")?;
            job.status = status;
            Ok(())
        })
    }
}

pub fn install(cx: &mut App, resume: bool) {
    let path = queue_path().and_then(|path| Ok((load(&path)?, path)));
    let (jobs, path, error) = match path {
        Ok((jobs, path)) => (jobs, Ok(path), None),
        Err(error) => {
            let message = format!("{error:#}");
            (Vec::new(), Err(error), Some(message))
        }
    };
    cx.set_global(Queue {
        path,
        jobs,
        active: None,
        recording: false,
        quitting: false,
        error,
    });
    cx.on_app_quit(|cx| {
        let queue = cx.global_mut::<Queue>();
        queue.quitting = true;
        let active = queue.active.as_ref().map(|active| {
            active.control.cancel();
            active.finished.clone()
        });
        let executor = cx.background_executor().clone();
        async move {
            if let Some(active) = active {
                for _ in 0..8 {
                    if active.load(Ordering::Acquire) {
                        break;
                    }
                    executor.timer(Duration::from_millis(25)).await;
                }
            }
        }
    })
    .detach();
    if resume {
        start(cx);
    }
}

pub fn enqueue(
    source: PathBuf,
    destination: PathBuf,
    output: Output,
    edits: Edits,
    duration: f64,
    cx: &mut App,
) -> Result<()> {
    let source = std::path::absolute(source)?;
    let destination = std::path::absolute(destination)?;
    ensure!(!destination.try_exists()?, "Destination already exists");
    cx.global_mut::<Queue>().update(|jobs| {
        ensure!(
            !jobs.iter().any(|job| job.destination == destination
                && matches!(job.status, Status::Running | Status::Queued)),
            "An export already has this destination"
        );
        let id = jobs
            .iter()
            .map(|job| job.id)
            .max()
            .unwrap_or(0)
            .checked_add(1)
            .context("Export job ID overflow")?;
        jobs.push(Job {
            id,
            source,
            destination,
            edits,
            output,
            duration,
            status: Status::Queued,
        });
        Ok(())
    })?;
    start(cx);
    cx.refresh_windows();
    Ok(())
}

pub fn recording(active: bool, cx: &mut App) {
    let queue = cx.global_mut::<Queue>();
    queue.recording = active;
    if let Some(job) = &queue.active {
        job.control.set_paused(active);
    }
    if !active {
        start(cx);
    }
    cx.refresh_windows();
}

fn start(cx: &mut App) {
    let queue = cx.global_mut::<Queue>();
    if queue.active.is_some() || queue.recording || queue.quitting {
        return;
    }
    let Some(job) = queue
        .jobs
        .iter()
        .find(|job| job.status == Status::Queued)
        .cloned()
    else {
        return;
    };
    if let Err(error) = queue.status(job.id, Status::Running) {
        queue.error = Some(format!("Could not start the queued export. {error:#}"));
        return;
    }
    let id = job.id;
    let control = Arc::new(Control::default());
    let finished = Arc::new(AtomicBool::new(false));
    queue.active = Some(Active {
        id,
        control: control.clone(),
        finished: finished.clone(),
    });
    let worker = cx.background_executor().spawn(async move {
        let result = process(job, &control);
        finished.store(true, Ordering::Release);
        result
    });
    cx.spawn(async move |cx| {
        let result = worker.await;
        cx.update(|cx| {
            let queue = cx.global_mut::<Queue>();
            queue.active = None;
            let status = match result {
                Ok(()) => Status::Completed,
                Err(error) if error.is::<export::Cancelled>() => Status::Cancelled,
                Err(error) => Status::Failed(format!("{error:#}")),
            };
            if let Err(error) = queue.status(id, status.clone()) {
                if let Some(job) = queue.jobs.iter_mut().find(|job| job.id == id) {
                    job.status = status;
                }
                queue.error = Some(format!("Could not save the export status. {error:#}"));
            }
            start(cx);
            cx.refresh_windows();
        });
    })
    .detach();
}

fn process(job: Job, control: &Control) -> Result<()> {
    let caps = Capabilities::discover()?;
    match job.output {
        Output::Video(preset) => export::render(
            &job.source,
            &job.destination,
            preset,
            job.edits,
            &caps,
            control,
        ),
        Output::Gif(gif) => animation::render_gif(
            &job.source,
            &job.destination,
            job.edits,
            gif,
            &caps,
            control,
        ),
        Output::Avif(avif) => animation::render_avif(
            &job.source,
            &job.destination,
            job.edits,
            avif,
            &caps,
            control,
        ),
    }
}

fn cancel(id: u64, cx: &mut App) -> Result<()> {
    let queue = cx.global_mut::<Queue>();
    if let Some(active) = &queue.active
        && active.id == id
    {
        active.control.cancel();
    } else if queue
        .jobs
        .iter()
        .any(|job| job.id == id && job.status == Status::Queued)
    {
        queue.status(id, Status::Cancelled)?;
    }
    cx.refresh_windows();
    Ok(())
}

fn retry(id: u64, cx: &mut App) -> Result<()> {
    let queue = cx.global_mut::<Queue>();
    queue.update(|jobs| {
        let index = jobs
            .iter()
            .position(|job| job.id == id)
            .context("Export job disappeared")?;
        let job = &jobs[index];
        ensure!(job.status.retryable(), "This export cannot be retried");
        ensure!(!job.destination.try_exists()?, "Destination already exists");
        ensure!(
            !jobs.iter().any(|other| other.id != id
                && other.destination == job.destination
                && matches!(other.status, Status::Running | Status::Queued)),
            "An export already has this destination"
        );
        jobs[index].status = Status::Queued;
        Ok(())
    })?;
    start(cx);
    cx.refresh_windows();
    Ok(())
}

struct Panel {
    focus: FocusHandle,
    error: Option<String>,
}

pub fn open(cx: &mut App) {
    if let Some(window) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<Panel>())
    {
        let _ = window.update(cx, |_, window, _| {
            #[cfg(target_os = "macos")]
            crate::mac_menu::restore_window(window);
            window.activate_window();
        });
    } else {
        let bounds = Bounds::centered(None, theme::window_size(cx, 565., 480.), cx);
        if let Err(error) = cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(360.), px(300.))),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Snapctl Export Queue");
                theme::observe_window(window, cx);
                cx.new(|cx| {
                    let focus = cx.focus_handle();
                    window.focus(&focus, cx);
                    cx.spawn(async |panel, cx| {
                        loop {
                            cx.background_executor()
                                .timer(Duration::from_millis(180))
                                .await;
                            if panel
                                .update(cx, |_, cx| {
                                    if cx.global::<Queue>().active.is_some() {
                                        cx.notify();
                                    }
                                })
                                .is_err()
                            {
                                break;
                            }
                        }
                    })
                    .detach();
                    Panel { focus, error: None }
                })
            },
        ) {
            eprintln!("Open export queue. {error:#}");
        }
    }
    cx.activate(true);
}

fn action(
    id: impl Into<gpui::ElementId>,
    label: &'static str,
    cx: &Context<Panel>,
    invoke: impl Fn(&mut App) -> Result<()> + Clone + 'static,
) -> Stateful<Div> {
    let palette = Palette::current(cx);
    let click = invoke.clone();
    div()
        .id(id)
        .role(Role::Button)
        .aria_label(label)
        .focusable()
        .tab_stop(true)
        .cursor_pointer()
        .bg(palette.elevated)
        .p_2()
        .rounded_md()
        .border_1()
        .border_color(palette.border)
        .hover(|style| style.bg(palette.control_hover))
        .focus(|style| style.border_color(palette.focus))
        .child(label)
        .on_click(cx.listener(move |panel, _, _, cx| {
            panel.error = click(cx).err().map(|error| error.to_string());
            cx.notify();
        }))
        .on_key_down(cx.listener(move |panel, event: &KeyDownEvent, _, cx| {
            if matches!(event.keystroke.key.as_str(), "enter" | "space") && !event.is_held {
                panel.error = invoke(cx).err().map(|error| error.to_string());
                cx.stop_propagation();
                cx.notify();
            }
        }))
}

impl Render for Panel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let palette = Palette::for_window(window, cx);
        let queue = cx.global::<Queue>();
        div()
            .id("queued-exports")
            .track_focus(&self.focus)
            .size_full()
            .flex()
            .flex_col()
            .overflow_y_scroll()
            .p_4()
            .gap_3()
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
            .when(queue.recording, |view| {
                view.child("Exports are paused while capturing video.")
            })
            .when_some(
                self.error.as_ref().or(queue.error.as_ref()).cloned(),
                |view, error| view.child(error),
            )
            .when(queue.jobs.is_empty(), |view| {
                view.child("No exports queued.")
            })
            .children(queue.jobs.iter().rev().map(|job| {
                let id = job.id;
                let status = match &job.status {
                    Status::Queued => "Queued".into(),
                    Status::Running if queue.recording => "Paused while recording".into(),
                    Status::Running => {
                        let fraction = queue
                            .active
                            .as_ref()
                            .map_or(0.0, |active| active.control.position() / job.duration);
                        format!("Exporting · {:.0}%", fraction.clamp(0., 0.99) * 100.)
                    }
                    Status::Completed => "Completed".into(),
                    Status::Cancelled => "Cancelled".into(),
                    Status::Failed(reason) => reason.clone(),
                    Status::Interrupted => "Interrupted. Retry to start again.".into(),
                };
                let title = job
                    .destination
                    .file_name()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .into_owned();
                div()
                    .flex()
                    .justify_between()
                    .items_center()
                    .gap_2()
                    .p_2()
                    .rounded_md()
                    .bg(palette.elevated)
                    .child(
                        div()
                            .min_w_0()
                            .flex_1()
                            .child(title)
                            .child(div().text_sm().text_color(palette.muted).child(status)),
                    )
                    .when(
                        matches!(job.status, Status::Queued | Status::Running),
                        |row| {
                            row.child(action(("cancel-job", id), "Cancel", cx, move |cx| {
                                cancel(id, cx)
                            }))
                        },
                    )
                    .when(job.status.retryable(), |row| {
                        row.child(action(("retry-job", id), "Retry", cx, move |cx| {
                            retry(id, cx)
                        }))
                    })
            }))
            .when(
                queue.jobs.iter().any(|job| job.status == Status::Completed),
                |view| {
                    view.child(action(
                        "clear-completed",
                        "Clear completed jobs",
                        cx,
                        |cx| {
                            cx.global_mut::<Queue>().update(|jobs| {
                                jobs.retain(|job| job.status != Status::Completed);
                                Ok(())
                            })
                        },
                    ))
                },
            )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_and_interrupted_jobs_can_be_recovered_without_touching_the_source() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let queue = directory.path().join("queue.json");
        let source = directory.path().join("master.mkv");
        std::fs::write(&source, b"original")?;
        let jobs = [
            Status::Running,
            Status::Failed("No encoder".into()),
            Status::Queued,
        ]
        .into_iter()
        .enumerate()
        .map(|(id, status)| Job {
            id: id as u64,
            source: source.clone(),
            destination: directory.path().join(format!("clip-{id}.mp4")),
            edits: Edits {
                start: 0.5,
                end: Some(1.5),
                ..Default::default()
            },
            output: Output::Video(Preset::Compatible),
            duration: 1.,
            status,
        })
        .collect::<Vec<_>>();
        store(&queue, &jobs)?;
        let jobs = load(&queue)?;
        assert!(jobs[0].status == Status::Interrupted && jobs[0].status.retryable());
        assert!(
            jobs[1].status == Status::Failed("No encoder".into()) && jobs[1].status.retryable()
        );
        assert!(jobs[2].status == Status::Queued);
        assert_eq!(jobs[1].edits.end, Some(1.5));
        assert_eq!(std::fs::read(&source)?, b"original");
        assert!(jobs.iter().all(|job| !job.destination.exists()));
        Ok(())
    }
}
