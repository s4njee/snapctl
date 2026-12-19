use gpui::{Context, Window, div, prelude::*, px, rgb};

pub struct CaptureBar;

impl Render for CaptureBar {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
            .size_full()
            .flex()
            .flex_col()
            .justify_center()
            .gap_3()
            .p_5()
            .bg(rgb(0x101214))
            .text_color(rgb(0xe8eaed))
            .font_family("IBM Plex Sans")
            .text_size(px(14.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap_2()
                    .child(div().size(px(12.)).rounded_full().bg(rgb(0xe5484d)))
                    .child("Snapctl"),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child("Screenshot   /   Record")
                    .child(
                        div()
                            .id("hide")
                            .cursor_pointer()
                            .rounded(px(3.))
                            .px_3()
                            .py_2()
                            .bg(rgb(0x1a1e22))
                            .hover(|s| s.bg(rgb(0x26292e)))
                            .on_click(|_, window, _| window.minimize_window())
                            .child("Hide"),
                    ),
            )
    }
}
