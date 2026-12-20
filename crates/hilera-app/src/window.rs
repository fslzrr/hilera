//! The content of the main window.

use gpui::{Context, IntoElement, Render, Window, div, prelude::*, rgb};

use crate::{CloseWindow, live::Live};

pub struct MainWindow;

impl MainWindow {
    pub fn new(_: &mut Window, cx: &mut Context<Self>) -> Self {
        cx.observe(&Live::global(cx), |_, _, cx| cx.notify())
            .detach();
        Self
    }
}

impl Render for MainWindow {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let live = Live::global(cx);
        let live = live.read(cx);
        let text = match (&live.error, &live.snapshot) {
            (Some(error), _) => error.clone(),
            (None, None) => "Loading…".into(),
            (None, Some(snapshot)) => format!("{} waiting", snapshot.waiting.len()),
        };
        div()
            .id("main")
            .on_action(|_: &CloseWindow, window, _| window.remove_window())
            .size_full()
            .bg(rgb(0x0b0b0c))
            .text_color(rgb(0xf2f2f0))
            .child(text)
    }
}
