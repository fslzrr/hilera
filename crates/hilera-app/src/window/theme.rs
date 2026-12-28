//! The colors, the fonts and the icons. Corners are square.

use gpui::{App, Hsla, Svg, Window, WindowAppearance, prelude::*, px, rgb, rgba, svg};
use hilera_core::{dashboard::JobType, say};

/// The font of titles, times, paths and commands. It has the weights 500 and 700.
pub const MONO: &str = "Sometype Mono";
/// The font of all other text. It has the weights 400, 600 and 700.
pub const SANS: &str = "Instrument Sans";

/// The main color. It is not readable as text on a light ground.
const NEON: u32 = 0x3ce7ff;

/// Gives the fonts in the program to GPUI. Call it before the first window opens.
pub fn load_fonts(cx: &App) {
    macro_rules! font {
        ($name:literal) => {
            include_bytes!(concat!("../../fonts/", $name, ".ttf"))
                .as_slice()
                .into()
        };
    }
    let fonts = vec![
        font!("InstrumentSans-Regular"),
        font!("InstrumentSans-SemiBold"),
        font!("InstrumentSans-Bold"),
        font!("SometypeMono-Medium"),
        font!("SometypeMono-Bold"),
    ];
    if let Err(error) = cx.text_system().add_fonts(fonts) {
        // The window then uses a font of the system.
        say!("cannot load the fonts: {error:#}");
    }
}

#[derive(Clone, Copy)]
pub struct Theme {
    is_dark: bool,
    pub background: Hsla,
    pub surface: Hsla,
    pub ink: Hsla,
    pub soft: Hsla,
    pub line: Hsla,
    /// The color of the active job, for text, lines and shapes.
    pub signal: Hsla,
    /// The ground of the active job. It is transparent, so that a button on it can show the mouse
    /// with the same color.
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
        // The windows of a test are always light.
        #[cfg(test)]
        let is_dark = is_dark || std::env::var_os("HILERA_PAGE_DARK").is_some();
        Self::new(is_dark)
    }

    fn new(is_dark: bool) -> Self {
        let color = |light, dark| rgb(if is_dark { dark } else { light }).into();
        Self {
            is_dark,
            background: color(0xf6f6f7, 0x0e0f11),
            surface: color(0xffffff, 0x16181b),
            ink: color(0x1b1d20, 0xe6e7e9),
            soft: color(0x5d6268, 0x9a9ea5),
            line: color(0xdfe1e4, 0x2a2d32),
            signal: color(0x006a85, NEON),
            tint: rgba(NEON << 8 | if is_dark { 0x1c } else { 0x47 }).into(),
            warning: color(0x8f3d56, 0xf093a8),
            idle: color(0xb9bdc3, 0x4b5057),
            on_color: color(0xffffff, 0x0e0f11),
        }
    }

    pub fn job_type(&self, job_type: JobType) -> Hsla {
        let (light, dark) = match job_type {
            JobType::Release => (0x8a5f14, 0xd0a25e),
            JobType::Art => (0x8d4f7c, 0xc48bb5),
            JobType::Review => (0xa3512f, 0xe0957a),
            JobType::FullCheck => return self.ink,
            JobType::Check => (0x4a56b5, 0x93a0f0),
            JobType::Probe => (0x6d6430, 0xb8ad7a),
            JobType::Test => (0x44751f, 0x8fbf6a),
            JobType::Other => (0x6c7076, 0x8b8f96),
        };
        rgb(if self.is_dark { dark } else { light }).into()
    }
}

/// An SVG file with one path.
macro_rules! icon {
    ($path:literal) => {
        concat!(
            r#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="black" stroke-width="2.2" stroke-linecap="square" stroke-linejoin="miter"><path d=""#,
            $path,
            r#""/></svg>"#
        )
        .as_bytes()
    };
}

/// The icon of a job that failed.
pub const CROSS: &[u8] = icon!("M6 6l12 12M18 6L6 18");

/// The mark of an active job.
pub const TRIANGLE: &[u8] =
    br#"<svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24"><path d="M3 2l19 10L3 22z"/></svg>"#;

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

#[cfg(test)]
mod tests {
    use super::*;
    use gpui::Rgba;

    /// The contrast of WCAG 2, from 1 to 21.
    fn contrast(a: Hsla, b: Hsla) -> f32 {
        let light = |color: Hsla| {
            let color = Rgba::from(color);
            let part = |c: f32| match c {
                c if c <= 0.04045 => c / 12.92,
                c => ((c + 0.055) / 1.055).powf(2.4),
            };
            0.2126 * part(color.r) + 0.7152 * part(color.g) + 0.0722 * part(color.b) + 0.05
        };
        let (a, b) = (light(a), light(b));
        a.max(b) / a.min(b)
    }

    #[test]
    fn all_text_is_readable_on_its_ground() {
        for is_dark in [false, true] {
            let theme = Theme::new(is_dark);
            let active = theme.surface.blend(theme.tint);
            for ground in [theme.background, theme.surface, active] {
                for text in [theme.ink, theme.soft, theme.signal, theme.warning] {
                    let contrast = contrast(text, ground);
                    assert!(
                        contrast >= 4.5,
                        "{contrast} for {text} on {ground}, dark: {is_dark}"
                    );
                }
            }
            // A button on the active job, with the mouse over it.
            let hover = active.blend(theme.tint);
            assert!(contrast(theme.ink, hover) >= 4.5);
            for job_type in [
                JobType::Release,
                JobType::Art,
                JobType::Review,
                JobType::FullCheck,
                JobType::Check,
                JobType::Probe,
                JobType::Test,
                JobType::Other,
            ] {
                assert!(contrast(theme.on_color, theme.job_type(job_type)) >= 4.5);
            }
        }
    }
}
