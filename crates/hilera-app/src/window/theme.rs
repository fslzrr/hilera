//! The colors and the icons.

use gpui::{Hsla, Svg, Window, WindowAppearance, prelude::*, px, rgb, rgba, svg};
use hilera_core::dashboard::JobType;

#[derive(Clone, Copy)]
pub struct Theme {
    is_dark: bool,
    pub background: Hsla,
    pub surface: Hsla,
    pub ink: Hsla,
    pub soft: Hsla,
    pub line: Hsla,
    /// The color of the active job.
    pub signal: Hsla,
    pub tint: Hsla,
    pub warning: Hsla,
    /// Jobs of the past.
    pub idle: Hsla,
    /// Icons on the color of a type.
    pub on_color: Hsla,
}

impl Theme {
    pub fn of(window: &Window) -> Self {
        let is_dark = matches!(
            window.appearance(),
            WindowAppearance::Dark | WindowAppearance::VibrantDark
        );
        Self::new(is_dark)
    }

    fn new(is_dark: bool) -> Self {
        let color = |light, dark| rgb(if is_dark { dark } else { light }).into();
        Self {
            is_dark,
            background: color(0xf5f5f3, 0x0b0b0c),
            surface: color(0xffffff, 0x18181a),
            ink: color(0x111111, 0xf2f2f0),
            soft: color(0x5e5e5e, 0xa8a8ac),
            line: color(0xdadad6, 0x2c2c2f),
            signal: color(0xc2410c, 0xff6a2b),
            tint: rgba(if is_dark { 0xff6a2b29 } else { 0xc2410c1a }).into(),
            warning: color(0x9a1450, 0xff9ec0),
            idle: color(0xcfcfcb, 0x48484c),
            on_color: color(0xffffff, 0x0b0b0c),
        }
    }

    pub fn job_type(&self, job_type: JobType) -> Hsla {
        let (light, dark) = match job_type {
            JobType::Release => (0x457f1b, 0x69a63a),
            JobType::Art => (0xb83c93, 0xd661b2),
            JobType::Review => (0x8a4fd0, 0xa67be8),
            JobType::FullCheck => return self.ink,
            JobType::Check => (0x2563c9, 0x4c8df0),
            JobType::Probe => (0x8f6b00, 0xb08a1a),
            JobType::Test => (0x008066, 0x1fa596),
            JobType::Other => (0x6b6b6b, 0x9a9a9e),
        };
        rgb(if self.is_dark { dark } else { light }).into()
    }
}

/// An SVG file with one path.
macro_rules! icon {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2.2" stroke-linecap="round" stroke-linejoin="round"><path d=""#,
            $path,
            r#""/></svg>"#
        )
        .as_bytes()
    };
}

/// The icon of a job that failed.
pub const CROSS: &[u8] = icon!("M6 6l12 12M18 6L6 18");

/// The icon of a type as an SVG file.
pub fn icon_data(job_type: JobType) -> &'static [u8] {
    match job_type {
        JobType::Release => icon!("M21 3L10 14M21 3l-6.5 18L10 14 3 9.5z"),
        JobType::Art => icon!("M4 4h16v16H4zM4 16l5-5 4 4 2.5-2.5L20 17M15.5 7.8v.4"),
        JobType::Review => icon!(
            "M2 12s3.600-6.500 10-6.500S22 12 22 12s-3.600 6.500-10 6.500S2 12 2 12zM12 9.300a2.700 2.700 0 1 0 0 5.400 2.700 2.700 0 0 0 0-5.400"
        ),
        JobType::FullCheck => icon!(
            "M12 2.500l8 3v6c0 5-3.400 8.400-8 10-4.600-1.600-8-5-8-10v-6zM8.500 12l2.600 2.600 4.600-5"
        ),
        JobType::Check => icon!("M4 12.5l5 5L20 6.5"),
        JobType::Probe => {
            icon!("M10.500 4a6.500 6.500 0 1 0 0 13 6.500 6.500 0 0 0 0-13M15.500 15.500L21 21")
        }
        JobType::Test => icon!(
            "M9 3h6M10 3v6L4.600 18.400A1.800 1.800 0 0 0 6.200 21h11.600a1.800 1.800 0 0 0 1.600-2.600L14 9V3M7.500 15h9"
        ),
        JobType::Other => icon!("M5 12h.01M12 12h.01M19 12h.01"),
    }
}

/// The icon of a type. The caller sets its color.
pub fn icon(job_type: JobType) -> Svg {
    svg().data(icon_data(job_type)).size(px(16.)).flex_none()
}
