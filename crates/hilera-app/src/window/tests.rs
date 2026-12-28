//! These tests draw the real window with sample facts, but they do not show it. To get a picture,
//! set `HILERA_PICTURE` to the path of a PNG file that does not exist yet.

use std::{env, sync::Arc};

use gpui::{
    App, HeadlessAppContext, InputEvent, Modifiers, MouseButton, MouseDownEvent, MouseMoveEvent,
    MouseUpEvent, Point, TestAppContext, VisualTestContext, WindowHandle, point, px, size,
};
use hilera_core::{
    ComputerUse, End, Memory, Paths, Pressure, Used,
    dashboard::{Active, ComputerPoint, JobType, JobView, Outside, Snapshot, Step, Thread, Usage},
    now,
};

use super::*;
use crate::cancel::State;

mod page;

pub(super) fn job(id: usize, name: &str) -> JobView {
    JobView {
        id: format!("job-{id}"),
        pid: Some(100),
        name: name.into(),
        low: false,
        exclusive: false,
        job_type: JobType::of(name, ""),
        folder: "~/Development/sample".into(),
        command: "bash tools/check-before-push.sh --all --with-a-long-option=value".into(),
        full_folder: "/Users/sample/Development/sample".into(),
        shell_command: "bash tools/check-before-push.sh --all --with-a-long-option=value".into(),
        branch: Some("feature/sample".into()),
        thread: Some(Thread {
            title: "Sample thread".into(),
            app: "T3 Code",
        }),
        queued: now() - 60.0 * id as f64,
        started: None,
        ended: None,
        expected: Some(240.0),
    }
}

fn finished(id: usize, start: f64, seconds: f64, code: i64) -> JobView {
    let names = [
        "FER-1 unit tests",
        "FER-2 full check",
        "FER-3 art: knee",
        "FER-4 review of PR 5",
        "FER-5 check before push",
        "FER-6 build",
        "FER-7 measure the start",
        "FER-8 TestFlight build",
    ];
    let mut job = job(id, names[id % names.len()]);
    job.queued = start - 70.0;
    job.started = Some(start);
    job.ended = Some(End {
        time: start + seconds,
        code: Some(code),
        stopped: code == 143,
        // Older versions of the tool did not measure it.
        used: (id % 2 == 1).then_some(Used {
            cpu_time: 754.0,
            peak_memory: 6_400_000_000,
        }),
    });
    job
}

fn sample() -> Snapshot {
    let now = now();
    let mut active = job(0, "FER-255 check before push (about 8 min)");
    active.started = Some(now - 200.0);
    active.expected = Some(480.0);
    let mut short = job(5, "FER-12 lint tests");
    short.started = Some(now - 21.0);
    short.expected = Some(35.0);
    let mut waiting = vec![
        job(
            1,
            "FER-9 a name that is so long that it does not fit in one line of the window, so it has to continue on the second line",
        ),
        job(2, "FER-10 full check"),
        job(3, "lint"),
        job(4, "FER-11 art: front"),
    ];
    waiting[2].expected = None;
    waiting[3].low = true;
    waiting[1].exclusive = true;
    let finished = (0..300).map(|n| {
        let code = match n % 9 {
            3 => 1,
            5 => 143,
            _ => 0,
        };
        finished(n + 10, now - 420.0 - 400.0 * n as f64, 180.0, code)
    });
    let point = |n: i32| ComputerPoint {
        time: now - 5.0 * f64::from(n),
        used: ComputerUse {
            cores: 10,
            busy_cores: (6.0 + 5.0 * (f64::from(n) / 25.0).sin() + f64::from(n % 3)).min(10.0),
            memory: Memory {
                pressure: Pressure::High,
                available: 1_500_000_000,
            },
        },
    };
    // Some short jobs ran beside another job.
    let mut finished: Vec<_> = finished.collect();
    for n in [2.0, 7.0, 20.0] {
        finished.push(self::finished(
            400 + n as usize,
            now - 420.0 - 400.0 * n + 60.0,
            45.0,
            0,
        ));
    }
    Snapshot {
        active: vec![
            Active {
                job: active,
                is_beside: false,
                is_short: false,
                has_queue: true,
                usage: Some(Usage {
                    cpu: 431.0,
                    memory: 2_300_000_000,
                }),
                steps: [("lint", 190.0), ("build", 150.0), ("unit-tests", 40.0)]
                    .map(|(name, ago)| Step {
                        name: name.into(),
                        since: now - ago,
                    })
                    .into(),
            },
            Active {
                job: short,
                is_beside: true,
                is_short: true,
                has_queue: true,
                usage: None,
                steps: Vec::new(),
            },
        ],
        waiting,
        finished: Arc::new(finished),
        outside: vec![Outside {
            pid: 4242,
            command: "cargo test".into(),
            cores: Some(7.9),
            folder: "~/Development/other".into(),
            thread: None,
        }],
        // The computer slept for some minutes.
        computer: (0..300)
            .rev()
            .filter(|n| !(120..160).contains(n))
            .map(point)
            .collect(),
        log_error: Some("Permission denied".into()),
    }
}

fn start_cancels(cx: &mut App) {
    // No queue can exist here, so a cancel always fails.
    let dir = std::path::PathBuf::from("/dev/null/queue");
    let log = dir.join("events.jsonl");
    Cancels::start(Paths { dir, log }, cx);
}

fn open(snapshot: Snapshot) -> (HeadlessAppContext, WindowHandle<MainWindow>) {
    open_with(snapshot, size(px(1180.), px(860.)))
}

fn open_with(
    snapshot: Snapshot,
    size: gpui::Size<gpui::Pixels>,
) -> (HeadlessAppContext, WindowHandle<MainWindow>) {
    // The platform of GPUI has a text system too, but on macOS it works only on the main thread.
    #[cfg(target_os = "macos")]
    let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
    #[cfg(not(target_os = "macos"))]
    let text_system = Arc::new(gpui::NoopTextSystem::new());
    let has_picture = ["HILERA_PICTURE", "HILERA_PAGE_PICTURES"]
        .iter()
        .any(|name| env::var_os(name).is_some());
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), move || {
        // A computer without a graphics card can run the tests too.
        if has_picture {
            gpui_platform::current_headless_renderer()
        } else {
            Ok(None)
        }
    });
    cx.update(|cx| {
        load_fonts(cx);
        Live::set(snapshot, cx);
        start_cancels(cx);
    });
    let window = cx
        .open_window(size, |window, cx| cx.new(|cx| MainWindow::new(window, cx)))
        .unwrap();
    cx.run_until_parked();
    (cx, window)
}

#[test]
fn the_window_draws_all_facts_and_the_details() {
    let (mut cx, window) = open(sample());
    #[cfg(target_os = "macos")]
    cx.update(|cx| {
        use crate::command::{Command, State};
        Command::set(State::Installed, cx);
    });
    cx.update(|cx| {
        use crate::update::{Owner, State, tests::release};
        let error = "the download failed: Could not resolve host: github.com";
        let state = State::Failed(release("9.10.0"), error.into());
        let app = Owner::App("/no/folder/Hilera.app".into());
        Updates::set(state, app, "/no/folder/updates-off".into(), cx);
    });
    for id in ["job-0", "job-2", "job-11"] {
        let toggle = |cx: &mut gpui::App| window.update(cx, |this, _, cx| this.toggle(id, cx));
        cx.update(toggle).unwrap();
    }
    cx.run_until_parked();
    let sample = sample();
    let states = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let cancels = Cancels::global(cx).read(cx);
            let active = cancels.state(&sample.active[0].job).cloned();
            (active, cancels.state(&sample.waiting[2]).cloned())
        })
    };
    cx.update(|cx| {
        Cancels::global(cx).update(cx, |cancels, cx| {
            cancels.request(&sample.active[0].job, cx);
            cancels.request(&sample.waiting[2], cx);
        })
    });
    while states(&mut cx).1 == Some(State::Stops) {
        cx.run_until_parked();
        std::thread::sleep(Duration::from_millis(10));
    }
    let (active, waiting) = states(&mut cx);
    assert_eq!(active, Some(State::Asks));
    assert!(matches!(waiting, Some(State::Failed(_))), "{waiting:?}");
    cx.run_until_parked();
    if let Some(path) = env::var_os("HILERA_PICTURE") {
        cx.capture_screenshot(window.into())
            .unwrap()
            .save(path)
            .unwrap();
    }
}

#[cfg(target_os = "macos")]
#[test]
fn the_window_shows_the_new_command_until_the_user_closes_the_message() {
    use crate::command::{Command, State};
    let mut cx = TestAppContext::single();
    cx.update(|cx| {
        Live::set(Snapshot::default(), cx);
        start_cancels(cx);
        Command::set(State::Installed, cx);
    });
    let (_, cx) = cx.add_window_view(MainWindow::new);
    cx.run_until_parked();
    let place = cx.debug_bounds("Close").unwrap().center();
    cx.simulate_click(place, Modifiers::none());
    cx.run_until_parked();
    assert!(cx.debug_bounds("Close").is_none());
}

#[test]
fn the_window_shows_the_update_and_its_errors() {
    use crate::update::{Owner, State, Updates, tests::release};
    let mut cx = TestAppContext::single();
    let dir = tempfile::tempdir().unwrap();
    let off = dir.path().join("updates-off");
    let app = Owner::App("/no/folder/Hilera.app".into());
    cx.update(|cx| {
        Live::set(Snapshot::default(), cx);
        start_cancels(cx);
        Updates::set(State::Current, app, off.clone(), cx);
    });
    let (_, cx) = cx.add_window_view(MainWindow::new);
    // The smallest window.
    cx.simulate_resize(crate::MIN_SIZE);
    let show = |cx: &mut VisualTestContext, state| {
        cx.update(|_, cx| {
            let updates = Updates::global(cx).unwrap();
            updates.update(cx, |updates, cx| {
                updates.state = state;
                cx.notify();
            });
        });
        cx.run_until_parked();
        ["update", "update-by-hand"].map(|button| cx.debug_bounds(button).is_some())
    };
    let new = release("99.10.20");
    assert_eq!(show(cx, State::Current), [false, false]);
    assert_eq!(show(cx, State::Downloads(new.clone(), 40)), [false, false]);
    assert_eq!(show(cx, State::Installs(new.clone())), [false, false]);
    assert_eq!(
        show(cx, State::Failed(new.clone(), "no".into())),
        [true, true]
    );
    let click = |cx: &mut VisualTestContext, button| {
        let place = cx.debug_bounds(button).expect(button);
        assert!(place.right() < crate::MIN_SIZE.width);
        cx.simulate_click(place.center(), Modifiers::default());
        cx.run_until_parked();
    };
    click(cx, "update-close");
    assert!(cx.debug_bounds("update-by-hand").is_none());
    assert!(cx.debug_bounds("update").is_some(), "the button stays");
    click(cx, "update-switch");
    assert!(off.exists());
    assert!(cx.debug_bounds("update").is_none());
}

#[test]
fn the_window_draws_an_empty_queue() {
    open(Snapshot::default());
}

#[test]
fn keys_work_in_a_new_window() {
    let (mut cx, window) = open(sample());
    cx.update(crate::set_commands);
    let window = gpui::AnyWindowHandle::from(window);
    let mut press = |key: &'static str| {
        let key = gpui::Keystroke::parse(key).unwrap();
        cx.update(|cx| {
            window.update(cx, |_, window, cx| {
                window.draw(cx).clear(cx);
                window.dispatch_keystroke(key, cx);
                window.focused(cx)
            })
        })
    };
    let first = press("tab").unwrap();
    let second = press("tab").unwrap();
    assert!(first.is_some() && second.is_some());
    assert_ne!(first, second, "the tab key goes to the next job");
    let close = if cfg!(target_os = "macos") {
        "cmd-w"
    } else {
        "ctrl-w"
    };
    let _ = press(close);
    cx.run_until_parked();
    assert!(cx.update(|cx| cx.windows().is_empty()));
}

#[test]
fn the_keyboard_can_cancel_the_active_job() {
    let (mut cx, window) = open(sample());
    let job = sample().active.remove(0).job;
    let window = gpui::AnyWindowHandle::from(window);
    let press = |cx: &mut HeadlessAppContext, key: &'static str| {
        let keystroke = gpui::Keystroke::parse(key).unwrap();
        let down = gpui::KeyDownEvent {
            keystroke: keystroke.clone(),
            is_held: false,
            prefer_character_input: false,
        };
        let up = gpui::KeyUpEvent { keystroke };
        for event in [down.to_platform_input(), up.to_platform_input()] {
            let send = |cx: &mut App| {
                window.update(cx, |_, window, cx| {
                    window.draw(cx).clear(cx);
                    window.dispatch_event(event, cx);
                })
            };
            cx.update(send).unwrap();
            cx.run_until_parked();
        }
        cx.update(|cx| Cancels::global(cx).read(cx).state(&job).cloned())
    };
    // The first tab stop is the active job. Its details have three copy buttons and then this one.
    for key in ["tab", "enter", "tab", "tab", "tab", "tab"] {
        assert_eq!(press(&mut cx, key), None);
    }
    assert_eq!(press(&mut cx, "enter"), Some(State::Asks));
    // The button is gone, so the focus starts again at the window.
    for key in ["tab"; 5] {
        press(&mut cx, key);
    }
    assert_eq!(press(&mut cx, "enter"), None, "Keep Job");
    let tabs = ["tab"; 5];
    for key in tabs.into_iter().chain(["enter"]).chain(["tab"; 6]) {
        press(&mut cx, key);
    }
    let state = press(&mut cx, "enter");
    assert!(
        matches!(state, Some(State::Stops | State::Failed(_))),
        "Stop Job: {state:?}"
    );
}

#[test]
fn a_click_never_cancels_a_job_that_moved_under_the_mouse() {
    let mut cx = TestAppContext::single();
    let mut snapshot = sample();
    snapshot.active.clear();
    snapshot.waiting = vec![job(2, "two"), job(3, "three")];
    let (two, three) = (job(2, "two"), job(3, "three"));
    cx.update(|cx| {
        Live::set(snapshot.clone(), cx);
        start_cancels(cx);
    });
    let (view, cx) = cx.add_window_view(MainWindow::new);
    view.update(cx, |this, cx| {
        this.toggle(&two.id, cx);
        this.toggle(&three.id, cx);
    });
    cx.run_until_parked();
    let settled = Duration::from_secs(1);
    cx.executor().advance_clock(settled);

    let was_canceled = |cx: &mut VisualTestContext, job: &JobView| {
        cx.update(|_, cx| Cancels::global(cx).read(cx).state(job).is_some())
    };
    let first = cx.debug_bounds("cancel-job-2").unwrap().center();
    cx.simulate_click(first, Modifiers::default());
    assert!(was_canceled(cx, &two));

    let show = |cx: &mut VisualTestContext, snapshot: &Snapshot| {
        cx.update(|_, cx| {
            Live::global(cx).update(cx, |live, cx| {
                live.snapshot = Some(snapshot.clone());
                cx.notify();
            })
        });
        cx.run_until_parked();
    };
    // The first job ends at once, so the second one moves up.
    snapshot.waiting.remove(0);
    show(cx, &snapshot);
    let second = cx.debug_bounds("cancel-job-3").unwrap();
    assert!(second.contains(&first), "it is under the mouse now");
    // The third click comes more than 0.7 seconds after the move.
    for _ in 0..4 {
        cx.executor().advance_clock(Duration::from_millis(420));
        cx.simulate_click(first, Modifiers::default());
        assert!(!was_canceled(cx, &three));
    }

    let press = |cx: &mut VisualTestContext, click_count| {
        cx.simulate_event(MouseDownEvent {
            position: first,
            click_count,
            ..Default::default()
        })
    };
    let release = |cx: &mut VisualTestContext, click_count| {
        cx.simulate_event(MouseUpEvent {
            position: first,
            click_count,
            ..Default::default()
        });
        was_canceled(cx, &three)
    };
    cx.executor().advance_clock(Duration::from_millis(600));
    press(cx, 1);
    cx.executor().advance_clock(settled);
    assert!(!release(cx, 1), "the press was too early");

    cx.executor().advance_clock(settled);
    press(cx, 2);
    assert!(!release(cx, 2), "the end of a slow double click");

    // Other jobs come and go, but the button stays at its place.
    for id in 4..10 {
        cx.executor().advance_clock(Duration::from_millis(200));
        snapshot.waiting.truncate(1);
        snapshot.waiting.push(job(id, "another"));
        show(cx, &snapshot);
    }
    press(cx, 1);
    assert!(release(cx, 1), "a busy queue does not block the button");
}

#[test]
fn the_copy_buttons_copy_the_exact_values() {
    let mut cx = TestAppContext::single();
    let mut waiting = job(2, "two");
    // It needs more than one line in the window.
    let long = "--option=value ".repeat(40);
    waiting.command = format!("sh -c echo a\necho b ~/x {long}");
    waiting.shell_command = format!("sh -c 'echo a\necho b' /Users/sample/x {long}");
    let mut no_branch = job(3, "three");
    no_branch.branch = None;
    let mut ended = finished(4, now() - 100.0, 50.0, 0);
    ended.branch = None;
    // For example a job that the log does not know.
    let mut unknown = finished(5, now() - 200.0, 50.0, 0);
    unknown.branch = None;
    unknown.folder.clear();
    unknown.full_folder.clear();
    unknown.command.clear();
    unknown.shell_command.clear();
    let snapshot = Snapshot {
        waiting: vec![waiting.clone(), no_branch],
        finished: Arc::new(vec![ended, unknown]),
        ..Default::default()
    };
    cx.update(|cx| {
        Live::set(snapshot, cx);
        start_cancels(cx);
    });
    let (view, cx) = cx.add_window_view(MainWindow::new);
    cx.simulate_resize(size(px(1180.), px(860.)));
    let ids = ["job-2", "job-3", "job-4", "job-5"];
    view.update(cx, |this, cx| ids.map(|id| this.toggle(id, cx)));
    cx.run_until_parked();

    let copy = |cx: &mut VisualTestContext, button| {
        let place = cx.debug_bounds(button).expect(button).center();
        cx.simulate_click(place, Modifiers::default());
        cx.read_from_clipboard().unwrap().text().unwrap()
    };
    let button = cx.debug_bounds("copy-command-job-2").unwrap();
    assert!(button.right() < px(1180.), "a long command leaves room");
    let folder = "/Users/sample/Development/sample";
    assert_eq!(copy(cx, "copy-branch-job-2"), "feature/sample");
    assert_eq!(copy(cx, "copy-folder-job-2"), folder);
    assert_eq!(copy(cx, "copy-command-job-2"), waiting.shell_command);
    assert_eq!(copy(cx, "copy-folder-job-4"), folder, "a finished job");
    cx.run_until_parked();
    assert!(cx.debug_bounds("copied-folder-job-4").is_some());
    for button in [
        "copy-branch-job-3",
        "copy-branch-job-4",
        "copy-branch-job-5",
        "copy-folder-job-5",
        "copy-command-job-5",
    ] {
        assert_eq!(cx.debug_bounds(button), None, "{button} has no value");
    }
    let open = view.read_with(cx, |this, _| this.open.len());
    assert_eq!(open, ids.len(), "a copy closes no job");
}

#[test]
fn a_copy_button_shows_for_a_moment_that_it_copied() {
    let mut cx = TestAppContext::single();
    let snapshot = Snapshot {
        waiting: vec![job(2, "two")],
        ..Default::default()
    };
    cx.update(|cx| {
        Live::set(snapshot, cx);
        start_cancels(cx);
    });
    let (view, cx) = cx.add_window_view(MainWindow::new);
    view.update(cx, |this, cx| this.toggle("job-2", cx));
    cx.run_until_parked();

    let place = cx.debug_bounds("copy-folder-job-2").unwrap();
    let click = |cx: &mut VisualTestContext| {
        cx.simulate_click(place.center(), Modifiers::default());
        cx.run_until_parked();
    };
    let wait = |cx: &mut VisualTestContext, milliseconds| {
        let time = Duration::from_millis(milliseconds);
        cx.executor().advance_clock(time);
        cx.run_until_parked();
    };
    assert_eq!(cx.debug_bounds("copied-folder-job-2"), None);
    click(cx);
    let copied = cx.debug_bounds("copied-folder-job-2");
    assert_eq!(copied, Some(place), "the button keeps its place and size");
    assert_eq!(cx.debug_bounds("copied-command-job-2"), None);
    wait(cx, 1500);
    click(cx);
    wait(cx, 1500);
    let copied = cx.debug_bounds("copied-folder-job-2");
    assert!(copied.is_some(), "the second click starts the time again");
    wait(cx, 1000);
    assert_eq!(cx.debug_bounds("copied-folder-job-2"), None);
    assert!(cx.debug_bounds("copy-folder-job-2").is_some());
}

#[test]
fn the_list_of_finished_jobs_keeps_its_place() {
    let jobs = |ids: std::ops::Range<usize>| ids.map(|id| job(id, "a job")).collect::<Vec<_>>();
    let (mut cx, window) = open(Snapshot::default());
    let mut list = |finished: Vec<JobView>| {
        let change = |cx: &mut gpui::App| {
            window.update(cx, |this, _, _| {
                this.list(&finished);
                let place = this.history.logical_scroll_top().item_ix;
                (this.history.item_count(), place, this.history.clone())
            })
        };
        cx.update(change).unwrap()
    };
    let (count, _, state) = list(jobs(10..50));
    assert_eq!(count, 40);
    let offset_in_item = px(0.);
    state.scroll_to(gpui::ListOffset {
        item_ix: 20,
        offset_in_item,
    });
    // Two new jobs at the top, and one old job less at the end.
    let (count, place, _) = list(jobs(8..49));
    assert_eq!((count, place), (41, 22));
    // Nothing changed.
    let (count, place, _) = list(jobs(8..49));
    assert_eq!((count, place), (41, 22));
    let offset_in_item = px(0.);
    state.scroll_to(gpui::ListOffset {
        item_ix: 0,
        offset_in_item,
    });
    let (count, place, _) = list(jobs(7..49));
    assert_eq!((count, place), (42, 0), "a new job is visible at the top");
    assert_eq!(list(Vec::new()).0, 0);
}

/// A window on a desktop that does not draw a title bar.
fn open_with_title_bar(cx: &mut TestAppContext) -> &mut VisualTestContext {
    cx.update(|cx| {
        Live::set(sample(), cx);
        start_cancels(cx);
        crate::set_commands(cx);
    });
    let (_, cx) = cx.add_window_view(MainWindow::new);
    cx.simulate_resize(size(px(1180.), px(860.)));
    cx.run_until_parked();
    assert_eq!(cx.debug_bounds("title-bar"), None, "the desktop draws it");
    let window = cx.windows()[0];
    let tiling = gpui::Tiling::default();
    cx.simulate_window_decorations_change(window, gpui::Decorations::Client { tiling });
    cx.run_until_parked();
    cx
}

/// Sends one event. It returns true if the bar asked the desktop to move the window, to maximize it
/// or to open its menu, because the test window of GPUI panics then.
fn asks_desktop(cx: &mut VisualTestContext, event: impl InputEvent) -> bool {
    let send = std::panic::AssertUnwindSafe(|| cx.simulate_event(event));
    let Err(panic) = std::panic::catch_unwind(send) else {
        return false;
    };
    let reason = panic.downcast_ref::<&str>().copied();
    assert_eq!(reason, Some("not implemented"));
    true
}

fn press(position: Point<Pixels>, button: MouseButton, click_count: usize) -> MouseDownEvent {
    MouseDownEvent {
        position,
        button,
        click_count,
        ..Default::default()
    }
}

fn release(position: Point<Pixels>, click_count: usize) -> MouseUpEvent {
    MouseUpEvent {
        position,
        click_count,
        ..Default::default()
    }
}

fn motion(position: Point<Pixels>, pressed_button: Option<MouseButton>) -> MouseMoveEvent {
    MouseMoveEvent {
        position,
        pressed_button,
        ..Default::default()
    }
}

const LEFT: MouseButton = MouseButton::Left;

#[test]
fn the_window_draws_a_title_bar_only_if_the_desktop_does_not() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    let bar = cx.debug_bounds("title-bar").expect("the window draws it");
    assert_eq!(bar.origin, point(px(0.), px(0.)));
    assert_eq!(bar.size.width, px(1180.));
    let close = cx.debug_bounds("close-window").unwrap();
    assert!(bar.contains(&close.center()));

    cx.simulate_click(close.center(), Modifiers::default());
    cx.run_until_parked();
    assert!(cx.windows().is_empty(), "the button closes the window");
}

#[test]
fn the_keyboard_reaches_the_close_button_of_the_title_bar() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    cx.simulate_keystrokes("tab");
    let keystroke = gpui::Keystroke::parse("enter").unwrap();
    cx.simulate_event(gpui::KeyDownEvent {
        keystroke: keystroke.clone(),
        is_held: false,
        prefer_character_input: false,
    });
    cx.simulate_event(gpui::KeyUpEvent { keystroke });
    cx.run_until_parked();
    assert!(cx.windows().is_empty());
}

#[test]
fn a_drag_of_the_title_bar_moves_the_window() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    let bar = cx.debug_bounds("title-bar").unwrap();
    let start = point(px(200.), bar.bottom() - px(2.));
    let content = point(px(200.), bar.bottom() + px(20.));
    assert!(!asks_desktop(cx, press(start, LEFT, 1)));
    let near = start + point(px(0.), px(4.));
    assert!(!bar.contains(&near));
    assert!(!asks_desktop(cx, motion(near, Some(LEFT))), "too short");
    assert!(asks_desktop(cx, motion(content, Some(LEFT))));
}

#[test]
fn only_a_press_on_the_title_bar_starts_a_move() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    let title = point(px(200.), px(18.));
    let other = point(px(300.), px(18.));
    let close = cx.debug_bounds("close-window").unwrap().center();
    // After a release.
    cx.simulate_click(title, Modifiers::default());
    assert!(!asks_desktop(cx, motion(other, Some(LEFT))));
    // After a release that the desktop did not report.
    assert!(!asks_desktop(cx, press(title, LEFT, 1)));
    assert!(!asks_desktop(cx, motion(other, None)));
    assert!(!asks_desktop(cx, motion(title, Some(LEFT))));
    // From the close button.
    assert!(!asks_desktop(cx, press(close, LEFT, 1)));
    assert!(!asks_desktop(cx, motion(other, Some(LEFT))));
    assert!(!asks_desktop(cx, release(other, 1)));
    assert!(!asks_desktop(cx, press(close, MouseButton::Right, 1)));
    assert_eq!(cx.windows().len(), 1);
}

#[test]
fn a_double_click_on_the_title_bar_works_with_an_unsteady_hand() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    let title = point(px(200.), px(18.));
    let near = title + point(px(2.), px(1.));
    assert!(!asks_desktop(cx, press(title, LEFT, 1)));
    assert!(!asks_desktop(cx, motion(near, Some(LEFT))));
    assert!(!asks_desktop(cx, release(near, 1)));
    assert!(!asks_desktop(cx, press(near, LEFT, 2)));
    assert!(!asks_desktop(cx, motion(title, Some(LEFT))));
    assert!(asks_desktop(cx, release(title, 2)));
}

#[test]
fn a_right_click_on_the_title_bar_opens_the_menu_of_the_desktop() {
    let mut cx = TestAppContext::single();
    let cx = open_with_title_bar(&mut cx);
    let title = point(px(200.), px(18.));
    assert!(asks_desktop(cx, press(title, MouseButton::Right, 1)));
}
