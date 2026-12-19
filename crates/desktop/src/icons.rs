use gpui::{Pixels, Rgba, Styled, Svg, svg};

pub const DISPLAY: &str =
    r#"<rect x="2" y="3" width="20" height="14" rx="2"/><path d="M12 17v4M8 21h8"/>"#;
pub const WINDOW: &str =
    r#"<rect x="2" y="4" width="20" height="16" rx="2"/><path d="M2 9h20M6 6.5h.1M9 6.5h.1"/>"#;
pub const REGION: &str = r#"<path d="M3 9V4h5M16 4h5v5M21 15v5h-5M8 20H3v-5M9 12h6M12 9v6"/>"#;
pub const CAMERA: &str = r#"<path d="M3 7h4l2-3h6l2 3h4a1 1 0 0 1 1 1v11a1 1 0 0 1-1 1H3a1 1 0 0 1-1-1V8a1 1 0 0 1 1-1Z"/><circle cx="12" cy="13" r="4"/>"#;
pub const VIDEO: &str =
    r#"<rect x="2" y="5" width="14" height="14" rx="2"/><path d="m16 10 6-4v12l-6-4Z"/>"#;
#[cfg(target_os = "linux")]
pub const APPEARANCE: &str = r#"<circle cx="12" cy="12" r="9"/><path d="M12 3v18"/>"#;
pub const READY: &str = r#"<path d="m5 12 4 4L19 6"/>"#;
pub const RECORDING: &str = r#"<circle cx="12" cy="12" r="9"/><circle cx="12" cy="12" r="4"/>"#;
#[cfg(target_os = "linux")]
pub const PAUSED: &str = r#"<path d="M9 5v14m6-14v14"/>"#;
pub const ERROR: &str = r#"<path d="M12 3 2 20h20L12 3Zm0 6v4m0 3h.01"/>"#;
pub const CLOCK: &str = r#"<circle cx="12" cy="12" r="9"/><path d="M12 7v5l3 2"/>"#;

pub fn icon(path: &str, color: Rgba, dimension: Pixels) -> Svg {
    let data = format!(
        r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" width="24" height="24" fill="none" stroke="white" stroke-width="1.8" stroke-linejoin="round" stroke-linecap="round">{path}</svg>"#
    );
    svg()
        .data(data.as_bytes())
        .size(dimension)
        .text_color(color)
}
