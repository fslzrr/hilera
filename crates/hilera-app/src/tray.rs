//! The icon in the tray, which is the menu bar on macOS. Its menu shows the state of the queue,
//! opens the window and quits the app.
//!
//! Each system has its own `Icon`. It gets the lines of the menu, and it sends an `Event` for each
//! action of the user.

#[cfg_attr(target_os = "macos", path = "tray/macos.rs")]
#[cfg_attr(target_os = "linux", path = "tray/linux.rs")]
mod icon;

use std::time::Duration;

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedSender, unbounded},
};
use gpui::{App, Global};
use hilera_core::{dashboard::Snapshot, now};

use crate::{live::Live, quit, show_window};
use icon::Icon;

const OPEN: &str = "Open Window";
const QUIT: &str = "Quit Hilera";
/// The longest job name in the menu, in characters.
const MAX_NAME: usize = 60;
/// A panel that starts again needs some time. After that, the app opens its window.
const PANEL_RESTART: Duration = Duration::from_secs(10);

enum Event {
    Open,
    Quit,
    /// The desktop started or stopped to show the icon.
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    Visible(bool),
}

type Events = UnboundedSender<Event>;

pub struct Tray {
    icon: Icon,
    is_visible: bool,
    /// The lines that the menu shows.
    lines: Vec<String>,
}
impl Global for Tray {}

impl Tray {
    /// Shows the icon, and keeps its menu up to date. Call it after the start of `Live`.
    pub fn start(cx: &mut App) {
        let (events, mut received) = unbounded();
        let lines = lines(None, None, now());
        let icon = Icon::new(&lines, events);
        cx.set_global(Self {
            is_visible: icon.is_visible(),
            icon,
            lines,
        });
        cx.observe(&Live::global(cx), |_, cx| Self::update(cx))
            .detach();
        cx.spawn(async move |cx| {
            while let Some(event) = received.next().await {
                cx.update(|cx| match event {
                    Event::Open => show_window(cx),
                    Event::Quit => quit(cx),
                    Event::Visible(is_visible) => Self::set_visible(is_visible, cx),
                });
            }
        })
        .detach();
    }

    /// Tells if the user can reach the app without a window.
    pub fn is_visible(cx: &App) -> bool {
        cx.try_global::<Self>().is_some_and(|tray| tray.is_visible)
    }

    pub fn remove(cx: &mut App) {
        if cx.has_global::<Self>() {
            cx.remove_global::<Self>();
        }
    }

    /// `Live` changes every few seconds, so this also keeps the time left up to date.
    fn update(cx: &mut App) {
        let live = Live::global(cx);
        let live = live.read(cx);
        let lines = lines(live.snapshot.as_ref(), live.error.as_deref(), now());
        if cx
            .try_global::<Self>()
            .is_some_and(|tray| tray.lines != lines)
        {
            let tray = cx.global_mut::<Self>();
            tray.icon.show(&lines);
            tray.lines = lines;
        }
    }

    fn set_visible(is_visible: bool, cx: &mut App) {
        if !cx.has_global::<Self>() {
            return;
        }
        cx.global_mut::<Self>().is_visible = is_visible;
        if is_visible {
            return;
        }
        cx.spawn(async move |cx| {
            cx.background_executor().timer(PANEL_RESTART).await;
            cx.update(|cx| {
                // Nobody can see an app that has no icon and no window.
                if cx.has_global::<Self>() && !Self::is_visible(cx) && cx.windows().is_empty() {
                    show_window(cx);
                }
            });
        })
        .detach();
    }
}

/// The lines of the menu about the queue.
fn lines(snapshot: Option<&Snapshot>, error: Option<&str>, now: f64) -> Vec<String> {
    // Old facts can be wrong now. The window shows the full error.
    if error.is_some() {
        return vec!["Cannot read the queue".into()];
    }
    let Some(snapshot) = snapshot else {
        return vec!["Loading…".into()];
    };
    let mut lines = Vec::new();
    for active in &snapshot.active {
        lines.push(format!("Active: {}", short(&active.job.name)));
        lines.push(format!("Time: {}", active.job.time_left(now)));
    }
    if lines.is_empty() {
        lines.push("No active job".into());
    }
    lines.push(match snapshot.waiting.len() {
        0 => "No waiting jobs".into(),
        1 => "1 waiting job".into(),
        count => format!("{count} waiting jobs"),
    });
    lines
}

/// A name in one line that is not too long for a menu.
fn short(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if name.chars().count() <= MAX_NAME {
        return name;
    }
    let start: String = name.chars().take(MAX_NAME - 1).collect();
    format!("{}…", start.trim_end())
}

/// How much of a pixel the mark covers, from 0 to 1.
struct Pixel {
    posts: f32,
    lane: f32,
}

/// The picture of the icon, line by line: the "H" of the app icon with thinner lines. Two posts
/// stand beside a lane, which goes up at 45 degrees in the middle.
fn picture() -> impl Iterator<Item = Pixel> {
    /// Each pixel has this number of samples in each direction, for smooth 45-degree edges.
    const SAMPLES: usize = 4;
    let size = PICTURE_SIZE as f32;
    // The height of the 45-degree part of the lane. The lane itself is 5 pixels wide.
    let half = 5.0 * std::f32::consts::SQRT_2 / 2.0;
    let is_post = move |x: f32, y: f32| {
        (3.0..33.0).contains(&y) && ((3.0..8.0).contains(&x) || (28.0..33.0).contains(&x))
    };
    let is_lane = move |x: f32, y: f32| {
        let middle = size - x;
        let top = (middle - half).clamp(12.0, 19.0);
        let bottom = (middle + half).clamp(17.0, 24.0);
        (8.0..28.0).contains(&x) && (top..bottom).contains(&y)
    };
    let share = |x: usize, y: usize, is_on: &dyn Fn(f32, f32) -> bool| {
        let at = |pixel: usize, n: usize| pixel as f32 + (n as f32 + 0.5) / SAMPLES as f32;
        let samples =
            (0..SAMPLES * SAMPLES).filter(|n| is_on(at(x, n % SAMPLES), at(y, n / SAMPLES)));
        samples.count() as f32 / (SAMPLES * SAMPLES) as f32
    };
    (0..PICTURE_SIZE * PICTURE_SIZE).map(move |n| {
        let (x, y) = (n % PICTURE_SIZE, n / PICTURE_SIZE);
        Pixel {
            posts: share(x, y, &is_post),
            lane: share(x, y, &is_lane),
        }
    })
}

/// The width and the height of the picture. The menu bar shows it 18 points high, so each pixel of
/// the picture is one pixel of a Retina display.
const PICTURE_SIZE: usize = 36;

#[cfg(test)]
mod tests {
    use super::*;
    use hilera_core::dashboard::{Active, JobType, JobView};

    fn job(name: &str) -> JobView {
        JobView {
            id: name.into(),
            pid: None,
            name: name.into(),
            low: false,
            exclusive: false,
            job_type: JobType::Other,
            folder: String::new(),
            command: String::new(),
            full_folder: String::new(),
            shell_command: String::new(),
            branch: None,
            thread: None,
            queued: 0.0,
            started: Some(1000.0),
            ended: None,
            expected: Some(600.0),
        }
    }

    fn snapshot(active: impl IntoIterator<Item = JobView>, waiting: usize) -> Snapshot {
        let active = active.into_iter().enumerate().map(|(n, job)| Active {
            job,
            is_beside: n > 0,
            is_short: n > 0,
            has_queue: true,
            usage: None,
            steps: Vec::new(),
        });
        Snapshot {
            active: active.collect(),
            waiting: vec![job("b"); waiting],
            ..Snapshot::default()
        }
    }

    #[test]
    fn the_menu_shows_the_active_job_the_time_left_and_the_waiting_jobs() {
        let now = 1240.0;
        let show = |active, waiting| lines(Some(&snapshot(active, waiting)), None, now);
        assert_eq!(
            show(Some(job("FER-1 build & test")), 3),
            [
                "Active: FER-1 build & test",
                "Time: about 6 min left",
                "3 waiting jobs"
            ]
        );
        let mut late = job("a");
        late.expected = Some(60.0);
        assert_eq!(
            show(Some(late), 1)[1..],
            ["Time: longer than usual", "1 waiting job"]
        );
        let mut new = job("a");
        new.expected = None;
        assert_eq!(show(Some(new), 0)[1], "Time: usual time not known");
        assert_eq!(show(None, 0), ["No active job", "No waiting jobs"]);
        let mut short = job("lint");
        short.expected = Some(270.0);
        assert_eq!(
            lines(Some(&snapshot([job("build"), short], 0)), None, now),
            [
                "Active: build",
                "Time: about 6 min left",
                "Active: lint",
                "Time: about 30 s left",
                "No waiting jobs"
            ]
        );
    }

    #[test]
    fn the_menu_never_shows_old_facts_as_new() {
        assert_eq!(lines(None, None, 0.0), ["Loading…"]);
        let old = snapshot(Some(job("a")), 1);
        assert_eq!(
            lines(Some(&old), Some("no"), 0.0),
            ["Cannot read the queue"]
        );
    }

    #[test]
    fn the_picture_is_the_same_upside_down() {
        let pixels: Vec<_> = picture().map(|pixel| (pixel.posts, pixel.lane)).collect();
        assert_eq!(pixels.len(), PICTURE_SIZE * PICTURE_SIZE);
        assert!(pixels.iter().eq(pixels.iter().rev()));
        // Two posts with 5 x 30 pixels.
        assert_eq!(pixels.iter().map(|(post, _)| post).sum::<f32>(), 300.0);
        assert!(pixels.iter().all(|(post, lane)| post + lane <= 1.0));
    }

    #[test]
    fn a_long_name_gets_shorter() {
        assert_eq!(short("a\nb  c"), "a b c");
        assert_eq!(short(&"é".repeat(60)), "é".repeat(60));
        assert_eq!(short(&"é".repeat(61)), format!("{}…", "é".repeat(59)));
    }
}
