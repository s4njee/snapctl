//! Typed diagnostics for the last recording in the current process.
#[cfg(target_os = "macos")]
use std::process::Command;
use std::{fmt::Write, sync::Mutex};

#[derive(Clone, Copy)]
pub(crate) enum ResultKind {
    Starting,
    Complete,
    Cancelled,
    SourceEnded,
    #[cfg(target_os = "linux")]
    Storage,
    #[cfg(target_os = "linux")]
    Privacy,
    #[cfg(target_os = "linux")]
    Encoder,
    Unavailable,
}

impl ResultKind {
    fn label(self) -> &'static str {
        match self {
            Self::Starting => "Preparing or recording",
            Self::Complete => "Completed",
            Self::Cancelled => "Cancelled",
            Self::SourceEnded => "Source closed or permission ended",
            #[cfg(target_os = "linux")]
            Self::Storage => "Stopped for storage safety",
            #[cfg(target_os = "linux")]
            Self::Privacy => "Stopped after the privacy mask became invalid",
            #[cfg(target_os = "linux")]
            Self::Encoder => "Video encoder failed",
            Self::Unavailable => "Capture or device was unavailable",
        }
    }
}

#[derive(Clone, Default)]
struct Recording {
    backend: &'static str,
    adapter: Option<String>,
    encoder: Option<String>,
    format: Option<String>,
    target: Option<(u32, u32, u32)>,
    transfer: Option<&'static str>,
    frames: Option<u64>,
    drops: Option<u64>,
    copies: Option<u64>,
    result: Option<ResultKind>,
}

static LAST: Mutex<Recording> = Mutex::new(Recording {
    backend: "",
    adapter: None,
    encoder: None,
    format: None,
    target: None,
    transfer: None,
    frames: None,
    drops: None,
    copies: None,
    result: None,
});

pub(crate) fn begin(backend: &'static str) {
    *LAST.lock().unwrap() = Recording {
        backend,
        result: Some(ResultKind::Starting),
        ..Default::default()
    };
}

pub(crate) fn codec(adapter: Option<&str>, encoder: &str, width: u32, height: u32, fps: u32) {
    let mut last = LAST.lock().unwrap();
    last.adapter = adapter.and_then(safe_label);
    last.encoder = safe_label(encoder);
    last.target = Some((width, height, fps));
}

pub(crate) fn format(pixel_format: &str) {
    LAST.lock().unwrap().format = safe_label(pixel_format);
}

#[cfg(target_os = "linux")]
pub(crate) fn transfer(path: &'static str) {
    LAST.lock().unwrap().transfer = Some(path);
}

pub(crate) fn counts(frames: u64, drops: u64, copies: u64) {
    let mut last = LAST.lock().unwrap();
    last.frames = Some(frames);
    last.drops = Some(drops);
    last.copies = Some(copies);
}

pub(crate) fn finish(kind: ResultKind) {
    let mut last = LAST.lock().unwrap();
    if matches!(last.result, Some(ResultKind::Starting)) {
        last.result = Some(kind);
    }
}

fn safe_label(text: &str) -> Option<String> {
    let text = text.trim();
    (text.len() <= 100
        && !text.is_empty()
        && text
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || " ()-_.+".contains(ch))
        && !text.contains("//")
        && !text.starts_with('/')
        && !text.contains("/home/")
        && !text.contains("/Users/"))
    .then(|| text.to_owned())
}

fn platform() -> String {
    #[cfg(target_os = "linux")]
    if let Ok(data) = std::fs::read_to_string("/etc/os-release")
        && let Some(name) = data
            .lines()
            .find_map(|line| line.strip_prefix("PRETTY_NAME="))
            .and_then(|name| safe_label(name.trim_matches('"')))
    {
        return name;
    }
    #[cfg(target_os = "macos")]
    if let Ok(version) = Command::new("/usr/bin/sw_vers")
        .arg("-productVersion")
        .output()
        && let Some(version) = safe_label(&String::from_utf8_lossy(&version.stdout))
    {
        return format!("macOS {version}");
    }
    std::env::consts::OS.into()
}

pub fn report() -> String {
    render(&LAST.lock().unwrap().clone(), &platform())
}

fn render(last: &Recording, platform: &str) -> String {
    let mut report = format!(
        "Snapctl {}\nPlatform: {platform} ({})\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
    );
    if let Some(result) = last.result {
        let _ = writeln!(
            report,
            "Capture backend: {}\nResult: {}",
            last.backend,
            result.label()
        );
    } else {
        report.push_str("No recording in this session.\n");
    }
    for (key, value) in [
        ("Graphics adapter", last.adapter.as_deref()),
        ("Video encoder", last.encoder.as_deref()),
        ("Source pixel format", last.format.as_deref()),
        ("Frame transport", last.transfer),
    ] {
        if let Some(value) = value {
            let _ = writeln!(report, "{key}: {value}");
        }
    }
    if let Some((width, height, fps)) = last.target {
        let _ = writeln!(report, "Video target: {width} × {height} at {fps} fps");
    }
    for (key, count) in [
        ("Encoded frames", last.frames),
        ("Dropped frames", last.drops),
        ("Explicit app copies", last.copies),
    ] {
        if let Some(count) = count {
            let _ = writeln!(report, "{key}: {count}");
        }
    }
    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn report_omits_raw_labels_with_a_file_path_or_line_break() {
        let last = Recording {
            backend: "ScreenCaptureKit",
            adapter: safe_label("Apple M1 Max"),
            encoder: safe_label("/Users/owner/Private/secret.mov"),
            format: safe_label("NV12\nTitle: confidential"),
            frames: Some(88),
            result: Some(ResultKind::Complete),
            ..Default::default()
        };
        let report = render(&last, "macOS");
        assert!(report.contains("Apple M1 Max"));
        assert!(report.contains("Encoded frames: 88"));
        assert!(!report.contains("secret") && !report.contains("confidential"));
    }
}
