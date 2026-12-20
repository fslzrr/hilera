//! These tests draw the real window with sample facts, but they do not show it. To get a picture,
//! set `HILERA_PICTURE` to the path of a PNG file that does not exist yet.

use std::{env, sync::Arc};

use gpui::{
    HeadlessAppContext, InputEvent, Modifiers, MouseDownEvent, MouseUpEvent, TestAppContext,
    VisualTestContext, WindowHandle, px, size,
};
use hilera_core::{
    End, Paths,
    dashboard::{Active, JobType, JobView, LoadPoint, Outside, Snapshot, Step, Thread, Usage},
    now,
};

use super::*;
use crate::cancel::State;

pub(super) fn job(id: usize, name: &str) -> JobView {
    JobView {
        id: format!("job-{id}"),
        pid: Some(100),
        name: name.into(),
        low: false,
        job_type: JobType::of(name, ""),
        folder: "~/Development/sample".into(),
        command: "bash tools/check-before-push.sh --all --with-a-long-option=value".into(),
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
    });
    job
}

fn sample() -> Snapshot {
    let now = now();
    let mut active = job(0, "FER-255 check before push (about 8 min)");
    active.started = Some(now - 200.0);
    active.expected = Some(480.0);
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
    let finished = (0..300).map(|n| {
        let code = match n % 9 {
            3 => 1,
            5 => 143,
            _ => 0,
        };
        finished(n + 10, now - 420.0 - 400.0 * n as f64, 180.0, code)
    });
    let load = |n: i32| LoadPoint {
        time: now - 5.0 * f64::from(n),
        load: 9.0 + 7.0 * (f64::from(n) / 25.0).sin() + f64::from(n % 3),
    };
    Snapshot {
        active: Some(Active {
            job: active,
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
        }),
        waiting,
        finished: Arc::new(finished.collect()),
        outside: vec![Outside {
            pid: 4242,
            folder: "~/Development/other".into(),
            thread: None,
        }],
        // The computer slept for some minutes.
        loads: (0..300)
            .rev()
            .filter(|n| !(120..160).contains(n))
            .map(load)
            .collect(),
        cores: 10,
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
    // The platform of GPUI has a text system too, but on macOS it works only on the main thread.
    #[cfg(target_os = "macos")]
    let text_system = Arc::new(gpui_platform_apple::AppleTextSystem::new());
    #[cfg(not(target_os = "macos"))]
    let text_system = Arc::new(gpui::NoopTextSystem::new());
    let has_picture = env::var_os("HILERA_PICTURE").is_some();
    let mut cx = HeadlessAppContext::with_platform(text_system, Arc::new(()), move || {
        // A computer without a graphics card can run the tests too.
        if has_picture {
            gpui_platform::current_headless_renderer()
        } else {
            Ok(None)
        }
    });
    cx.update(|cx| {
        Live::set(snapshot, cx);
        start_cancels(cx);
    });
    let window = cx
        .open_window(size(px(1180.), px(860.)), |window, cx| {
            cx.new(|cx| MainWindow::new(window, cx))
        })
        .unwrap();
    cx.run_until_parked();
    (cx, window)
}

#[test]
fn the_window_draws_all_facts_and_the_details() {
    let (mut cx, window) = open(sample());
    for id in ["job-0", "job-2", "job-11"] {
        let toggle = |cx: &mut gpui::App| window.update(cx, |this, _, cx| this.toggle(id, cx));
        cx.update(toggle).unwrap();
    }
    cx.run_until_parked();
    let sample = sample();
    let states = |cx: &mut HeadlessAppContext| {
        cx.update(|cx| {
            let cancels = Cancels::global(cx).read(cx);
            let active = cancels.state(&sample.active.as_ref().unwrap().job).cloned();
            (active, cancels.state(&sample.waiting[2]).cloned())
        })
    };
    cx.update(|cx| {
        Cancels::global(cx).update(cx, |cancels, cx| {
            cancels.request(&sample.active.as_ref().unwrap().job, cx);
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
    let job = sample().active.unwrap().job;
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
    // The first tab stop is the active job. Its details have the button.
    for key in ["tab", "enter", "tab"] {
        assert_eq!(press(&mut cx, key), None);
    }
    assert_eq!(press(&mut cx, "enter"), Some(State::Asks));
    // The button is gone, so the focus starts again at the window.
    for key in ["tab", "tab"] {
        press(&mut cx, key);
    }
    assert_eq!(press(&mut cx, "enter"), None, "Keep Job");
    for key in ["tab", "tab", "enter", "tab", "tab", "tab"] {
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
    snapshot.active = None;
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
