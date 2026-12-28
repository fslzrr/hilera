//! The pictures for the website (FER-305): several agent threads that share one computer. All
//! names are invented. To get the pictures, set `HILERA_PAGE_PICTURES` to an empty folder and
//! run `cargo test -p hilera-app page`. With `HILERA_PAGE_DARK=1`, they are dark.

use std::path::Path;

use super::*;

/// A folder, a branch and a thread.
type Agent = (&'static str, &'static str, &'static str, &'static str);

const CHECKOUT: Agent = (
    "~/code/orchard-checkout",
    "fix/checkout-race",
    "Fix the race in checkout",
    "Claude Code",
);
const SEARCH: Agent = (
    "~/code/orchard-search",
    "feat/search-filters",
    "Add filters to the search",
    "T3 Code",
);
const EXPORT: Agent = (
    "~/code/orchard-export",
    "perf/csv-export",
    "Make the CSV export faster",
    "Claude Code",
);
const LOGIN: Agent = (
    "~/code/orchard-login",
    "feat/passkeys",
    "Add passkeys to the login",
    "T3 Code",
);
const DOCS: Agent = (
    "~/code/orchard-docs",
    "docs/api-examples",
    "Write the API examples",
    "Claude Code",
);

fn work(id: usize, name: &str, command: &str, agent: Agent, expected: f64) -> JobView {
    let (folder, branch, title, app) = agent;
    JobView {
        job_type: JobType::of(name, command),
        folder: folder.into(),
        full_folder: folder.replace('~', "/Users/sam"),
        command: command.into(),
        shell_command: command.into(),
        branch: Some(branch.into()),
        thread: Some(Thread {
            title: title.into(),
            app,
        }),
        expected: Some(expected),
        ..job(id, name)
    }
}

fn scene() -> Snapshot {
    let now = now();
    let mut main = work(
        1,
        "check before push",
        "./scripts/check.sh --all",
        CHECKOUT,
        460.0,
    );
    main.started = Some(now - 252.0);
    main.queued = now - 390.0;
    let mut beside = work(
        2,
        "unit tests of the search",
        "cargo test -p search",
        SEARCH,
        75.0,
    );
    beside.started = Some(now - 48.0);
    beside.queued = now - 51.0;
    let mut waiting = vec![
        work(
            3,
            "integration tests",
            "cargo test --test export",
            EXPORT,
            170.0,
        ),
        work(4, "release build", "cargo build --release", LOGIN, 215.0),
        work(5, "full check", "./scripts/check.sh --all", SEARCH, 460.0),
        work(6, "render the examples", "npm run render", DOCS, 95.0),
    ];
    for (job, ago) in waiting.iter_mut().zip([205.0, 160.0, 74.0, 31.0]) {
        job.queued = now - ago;
    }
    waiting[3].low = true;

    let kinds = [
        (
            "unit tests of the search",
            "cargo test -p search",
            SEARCH,
            74.0,
        ),
        ("release build", "cargo build --release", LOGIN, 212.0),
        (
            "check before push",
            "./scripts/check.sh --all",
            EXPORT,
            455.0,
        ),
        ("lint", "cargo clippy --workspace", CHECKOUT, 41.0),
        (
            "integration tests",
            "cargo test --test export",
            EXPORT,
            168.0,
        ),
        ("full check", "./scripts/check.sh --all", LOGIN, 470.0),
        ("render the examples", "npm run render", DOCS, 93.0),
        (
            "unit tests of the login",
            "cargo test -p login",
            LOGIN,
            66.0,
        ),
    ];
    let mut finished = Vec::new();
    // The jobs go back in time from the start of the active job.
    let mut end = main.started.unwrap() - 0.1;
    for n in 0..230_usize {
        let (name, command, agent, usual) = kinds[(n * 5 + n / 8) % kinds.len()];
        let seconds = usual * (0.9 + 0.05 * (n * 7 % 5) as f64);
        let mut job = work(n + 100, name, command, agent, usual);
        job.expected = None;
        job.branch = None;
        job.started = Some(end - seconds);
        job.queued = end - seconds - (n * 53 % 190) as f64;
        let failed = n % 13 == 4;
        job.ended = Some(End {
            time: end,
            code: Some(i64::from(failed)),
            stopped: false,
            used: Some(Used {
                cpu_time: seconds * 5.3,
                peak_memory: 1_700_000_000 + 90_000_000 * (n as u64 % 17),
            }),
        });
        finished.push(job);
        // Another short job ran beside a long one.
        if usual > 200.0 && n % 3 != 1 {
            let mut short = work(n + 600, "lint", "cargo clippy --workspace", DOCS, 41.0);
            short.branch = None;
            short.expected = None;
            short.started = Some(end - seconds * 0.6);
            short.queued = end - seconds * 0.6 - 4.0;
            short.ended = Some(End {
                time: end - seconds * 0.6 + 43.0,
                code: Some(0),
                stopped: false,
                used: None,
            });
            finished.push(short);
        }
        let pause = match n % 9 {
            2 => 300.0,
            6 => 700.0,
            8 => 1500.0,
            _ => 0.2,
        };
        end -= seconds + pause;
    }
    finished.sort_by(|a, b| b.ended.unwrap().time.total_cmp(&a.ended.unwrap().time));
    let runs: Vec<_> = finished
        .iter()
        .map(|job| (job.started.unwrap(), job.ended.unwrap().time))
        .chain([(now - 252.0, now + 1.0), (now - 48.0, now + 1.0)])
        .collect();
    let computer = (0..360)
        .rev()
        .map(|n| {
            let time = now - 5.0 * f64::from(n);
            let jobs = runs
                .iter()
                .filter(|(a, b)| (*a..*b).contains(&time))
                .count();
            let step = f64::from(n);
            let wave =
                (step * 0.31).sin() * 0.4 + (step * 0.83).sin() * 0.3 + (step * 2.1).sin() * 0.3;
            let busy = [0.9, 6.3, 8.1][jobs.min(2)] + wave * [0.3, 1.0, 0.7][jobs.min(2)];
            ComputerPoint {
                time,
                used: ComputerUse {
                    cores: 10,
                    busy_cores: busy,
                    memory: Memory {
                        pressure: Pressure::Normal,
                        available: 9_400_000_000,
                    },
                },
            }
        })
        .collect();
    let usage = |cpu, memory| Some(Usage { cpu, memory });
    Snapshot {
        active: vec![
            Active {
                job: main,
                is_beside: false,
                is_short: false,
                has_queue: true,
                usage: usage(612.0, 3_100_000_000),
                steps: [("lint", 252.0), ("build", 214.0), ("tests", 96.0)]
                    .map(|(name, ago)| Step {
                        name: name.into(),
                        since: now - ago,
                    })
                    .into(),
            },
            Active {
                job: beside,
                is_beside: true,
                is_short: false,
                has_queue: true,
                usage: usage(204.0, 900_000_000),
                steps: Vec::new(),
            },
        ],
        waiting,
        finished: Arc::new(finished),
        outside: Vec::new(),
        computer,
        log_error: None,
    }
}

#[test]
fn the_window_draws_the_page_pictures() {
    let folder = env::var_os("HILERA_PAGE_PICTURES");
    let save = |cx: &mut HeadlessAppContext, window: WindowHandle<MainWindow>, name: &str| {
        cx.run_until_parked();
        if let Some(folder) = &folder {
            let picture = cx.capture_screenshot(window.into()).unwrap();
            picture.save(Path::new(folder).join(name)).unwrap();
        }
    };
    let tall = size(px(1180.), px(1040.));
    // The queue card of this window is readable on a phone.
    let (mut cx, window) = open_with(scene(), size(px(820.), px(1100.)));
    save(&mut cx, window, "narrow.png");
    cx.update(|cx| window.update(cx, |this, _, cx| this.toggle("job-1", cx)))
        .unwrap();
    save(&mut cx, window, "narrow-details.png");
    let (mut cx, window) = open_with(scene(), tall);
    save(&mut cx, window, "queue.png");
    cx.update(|cx| window.update(cx, |this, _, cx| this.toggle("job-1", cx)))
        .unwrap();
    save(&mut cx, window, "details.png");

    let mut snapshot = scene();
    snapshot.outside = vec![Outside {
        pid: 48213,
        command: "cargo build".into(),
        cores: Some(6.4),
        folder: DOCS.0.into(),
        thread: Some(Thread {
            title: DOCS.2.into(),
            app: DOCS.3,
        }),
    }];
    let (mut cx, window) = open_with(snapshot.clone(), size(px(480.), px(900.)));
    save(&mut cx, window, "narrow-outside.png");
    let (mut cx, window) = open_with(snapshot, tall);
    save(&mut cx, window, "outside.png");

    // The longest heading in the smallest window. The website does not need this picture.
    let mut snapshot = scene();
    let count = snapshot.computer.len();
    for point in &mut snapshot.computer[count - 60..] {
        point.used.busy_cores = 9.0;
        point.used.memory.pressure = Pressure::Critical;
    }
    for point in &mut snapshot.computer[count - 6..] {
        point.used.busy_cores = 2.0;
    }
    let (mut cx, window) = open_with(snapshot, crate::MIN_SIZE);
    save(&mut cx, window, "smallest.png");
    let (mut cx, window) = open_with(Snapshot::default(), crate::MIN_SIZE);
    save(&mut cx, window, "empty.png");
}
