#[cfg(target_os = "linux")]
mod appearance;
#[cfg(target_os = "linux")]
mod audio_settings;
mod bar;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod diagnostics_window;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod export_queue;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod export_window;
#[cfg(target_os = "linux")]
mod history;
mod icons;
#[cfg(target_os = "macos")]
mod mac_menu;
#[cfg(target_os = "macos")]
mod mac_settings;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod markup;
#[cfg(target_os = "linux")]
mod recents;
#[cfg(target_os = "linux")]
mod recording_options;
#[cfg(target_os = "linux")]
mod recovery_window;
#[cfg(target_os = "linux")]
mod region_selector;
#[cfg(target_os = "linux")]
mod screenshot;
#[cfg(target_os = "linux")]
mod screenshot_options;
#[cfg(target_os = "linux")]
mod screenshot_preview;
#[cfg(target_os = "linux")]
mod shortcuts;
mod theme;
#[cfg(target_os = "linux")]
mod tray;
#[cfg(target_os = "linux")]
mod x11_picker;

use bar::CaptureBar;
use gpui::{App, Bounds, QuitMode, WindowBounds, WindowOptions, prelude::*, px, size};
use std::time::Duration;

fn show(cx: &mut App) {
    if let Some(bar) = cx
        .windows()
        .into_iter()
        .find_map(|window| window.downcast::<CaptureBar>())
    {
        bar.update(cx, |_, window, _| {
            #[cfg(target_os = "macos")]
            mac_menu::restore_window(window);
            window.activate_window();
        })
        .unwrap();
    } else {
        let dimensions = theme::window_size(cx, 560., 244.);
        let bounds = Bounds::centered(None, dimensions, cx);
        cx.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_min_size: Some(size(px(560.), px(244.))),
                app_id: Some("io.github.s4njee.snapctl".into()),
                ..Default::default()
            },
            |window, cx| {
                window.set_window_title("Snapctl");
                theme::observe_window(window, cx);
                cx.new(|cx| CaptureBar::new(window, cx))
            },
        )
        .expect("open capture bar");
    }
    cx.activate(true);
}

fn main() {
    #[cfg(target_os = "linux")]
    snapctl_capture::x11::initialize();
    let argument = std::env::args().nth(1);
    let smoke = argument.as_deref() == Some("--smoke-test");
    let app = gpui_platform::application();
    app.on_reopen(show);
    app.run(move |cx| {
        theme::install(cx);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        export_queue::install(
            cx,
            !smoke && argument.as_deref() != Some("--menu-smoke-test"),
        );
        #[cfg(target_os = "macos")]
        cx.set_global(mac_settings::Settings::load());
        #[cfg(target_os = "linux")]
        {
            cx.set_global(audio_settings::AudioSettings::load());
            cx.set_global(screenshot::Settings::load());
            cx.set_global(recording_options::Settings::load());
            cx.set_global(screenshot::ImageClipboard::default());
        }
        cx.set_quit_mode(if smoke {
            QuitMode::Explicit
        } else {
            QuitMode::LastWindowClosed
        });
        show(cx);
        #[cfg(target_os = "linux")]
        if !smoke {
            recovery_window::check_at_start(cx);
            shortcuts::install(cx);
            tray::install(cx, argument.as_deref() == Some("--autostart"));
        }
        #[cfg(target_os = "macos")]
        if argument.as_deref() == Some("--menu-smoke-test") {
            mac_menu::install(cx);
            let bar = cx.windows()[0];
            let _ = bar.update(cx, |_, window, _| window.remove_window());
            mac_menu::smoke_open(cx);
            cx.spawn(async |cx| {
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                cx.update(|cx| {
                    assert_eq!(cx.windows().len(), 1);
                    println!("Snapctl status menu reopened the capture bar");
                    let bar = cx.windows()[0];
                    bar.update(cx, |_, window, _| window.minimize_window())
                        .unwrap();
                });
                cx.background_executor()
                    .timer(Duration::from_millis(600))
                    .await;
                cx.update(|cx| mac_menu::smoke_open(cx));
                cx.background_executor()
                    .timer(Duration::from_millis(650))
                    .await;
                cx.update(|cx| {
                    let bar = cx.windows()[0];
                    bar.update(cx, |_, window, _| {
                        assert!(!mac_menu::window_is_minimized(window))
                    })
                    .unwrap();
                    mac_menu::smoke_settings(cx);
                });
                cx.background_executor()
                    .timer(Duration::from_millis(500))
                    .await;
                cx.update(|cx| {
                    assert_eq!(cx.windows().len(), 2);
                    println!(
                        "Snapctl status menu restored the capture bar and opened recording settings"
                    );
                    cx.quit();
                });
            })
            .detach();
        } else if !smoke {
            mac_menu::install(cx);
        }
        if smoke {
            cx.spawn(async move |cx| {
                for step in 0..5 {
                    cx.background_executor()
                        .timer(Duration::from_millis(650))
                        .await;
                    cx.update(|cx| match step {
                        0 => cx.windows()[0]
                            .update(cx, |_, window, _| window.remove_window())
                            .unwrap(),
                        1 => {
                            assert!(cx.windows().is_empty());
                            show(cx);
                            show(cx);
                        }
                        2 | 3 => cx.windows()[0]
                            .update(cx, |_, window, cx| {
                                bar::smoke_controls(step == 3, window, cx);
                            })
                            .unwrap(),
                        _ => {
                            assert_eq!(cx.windows().len(), 1);
                            println!("Snapctl lifecycle passed (pid {})", std::process::id());
                            cx.quit();
                        }
                    });
                }
            })
            .detach();
        }
    });
}
