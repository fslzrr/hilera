//! These tests start the real binary. Each test has its own queue folder.
#![cfg(unix)]

use std::{
    fs::{self, File},
    os::unix::fs::{PermissionsExt, symlink},
    path::PathBuf,
    process::{Child, Command, Output, Stdio},
    thread::{available_parallelism, sleep},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rustix::process::{Pid, Signal, kill_process, kill_process_group, test_kill_process};
use serde_json::Value;
use tempfile::TempDir;

struct Queue(TempDir);

impl Queue {
    fn new() -> Self {
        Self(tempfile::tempdir().unwrap())
    }

    fn path(&self, name: &str) -> PathBuf {
        self.0.path().join(name)
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_hilera"));
        command
            .args(args)
            .current_dir(self.0.path())
            .env("HILERA_DIR", self.0.path())
            .env_remove("HILERA_LOG")
            // The tests themselves can run as a job of the real queue.
            .env_remove("HILERA_HELD")
            .env_remove("HILERA_CORES")
            .env_remove("CARGO_BUILD_JOBS")
            // The other tests use the computer too, so a measurement has no fixed result.
            .env("HILERA_BESIDE", "always")
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        command
    }

    fn run(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    fn start(&self, args: &[&str]) -> Child {
        self.command(args).spawn().unwrap()
    }

    /// Starts a job and waits until the status shows it as waiting.
    fn start_waiting(&self, args: &[&str], name: &str) -> Child {
        let child = self.start(args);
        until("the job waits", || {
            let status = self.status();
            status
                .lines()
                .any(|line| line.starts_with("waiting") && line.ends_with(name))
        });
        child
    }

    /// Starts a job that runs until the file "go" exists.
    fn start_blocker(&self) -> Child {
        let child = self.start(&[
            "blocker",
            "sh",
            "-c",
            "touch running; until [ -e go ]; do sleep 0.05; done",
        ]);
        self.until_file("running");
        child
    }

    /// Starts a job that writes the file `<name>-runs` and then runs until the file `<name>-go`
    /// exists. The name has no spaces.
    fn start_named(&self, options: &[&str], name: &str) -> Child {
        let script = "touch $0-runs; until [ -e $0-go ]; do sleep 0.05; done; touch $0-done";
        self.start(&[options, &[name, "sh", "-c", script, name]].concat())
    }

    /// The same as `start_named`, but the job runs in its own folder with this name. The files are
    /// there too.
    fn start_in_folder(&self, options: &[&str], name: &str) -> Child {
        fs::create_dir_all(self.path(name)).unwrap();
        let script = "echo $HILERA_CORES > cores; touch runs; until [ -e go ]; do sleep 0.05; done";
        let args = [options, &[name, "sh", "-c", script]].concat();
        let mut command = self.command(&args);
        command.current_dir(self.path(name)).spawn().unwrap()
    }

    /// Ends a job of `start_in_folder` and returns its number of cores.
    fn finish_in_folder(&self, name: &str, job: Child) -> usize {
        self.until_file(&format!("{name}/runs"));
        fs::write(self.path(name).join("go"), "").unwrap();
        assert_eq!(code(job), Some(0), "{name}");
        let cores = fs::read_to_string(self.path(name).join("cores")).unwrap();
        cores.trim().parse().unwrap()
    }

    fn runs(&self, name: &str) -> bool {
        self.path(&format!("{name}-runs")).exists()
    }

    /// Ends a job of `start_named`.
    fn finish(&self, name: &str, job: Child) {
        fs::write(self.path(&format!("{name}-go")), "").unwrap();
        assert_eq!(code(job), Some(0), "{name}");
    }

    /// Writes a file and locks it, as an old version of the tool or a killed job does.
    fn locked(&self, name: &str, text: &str) -> File {
        fs::write(self.path(name), text).unwrap();
        let file = File::open(self.path(name)).unwrap();
        file.lock().unwrap();
        file
    }

    fn until_file(&self, name: &str) {
        until(name, || self.path(name).exists());
    }

    /// Reads a process number that a job wrote.
    fn pid(&self, name: &str) -> Pid {
        let read = || fs::read_to_string(self.path(name)).unwrap_or_default();
        until(name, || read().ends_with('\n'));
        Pid::from_raw(read().trim().parse().unwrap()).unwrap()
    }

    fn status(&self) -> String {
        String::from_utf8(self.run(&["status"]).stdout).unwrap()
    }

    fn events(&self) -> Vec<Value> {
        fs::read_to_string(self.path("events.jsonl"))
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect()
    }
}

fn until(what: &str, mut done: impl FnMut() -> bool) {
    let began = Instant::now();
    while !done() {
        assert!(began.elapsed() < Duration::from_secs(20), "timeout: {what}");
        sleep(Duration::from_millis(20));
    }
}

fn now() -> f64 {
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    now.as_secs_f64()
}

/// A waiting job looks at least every 0.5 seconds if it can start. After this time, it had its chance.
fn some_polls() {
    sleep(Duration::from_millis(1500));
}

fn is_gone(pid: Pid) -> bool {
    test_kill_process(pid).is_err()
}

/// A process that ended keeps its number until the system collects it.
fn until_gone(pid: Pid) {
    until("the process is gone", || is_gone(pid));
}

fn send(child: &Child, signal: Signal) {
    kill_process(Pid::from_child(child), signal).unwrap();
}

fn code(mut child: Child) -> Option<i32> {
    child.wait().unwrap().code()
}

/// Waits for the end of a job that got a stop signal. If the stop had no effect, the message shows
/// how far it came: to the queue ("stopped" is 1), or also to the job.
///
/// A child process of the job keeps the output open, so this also waits for its end. The limit is
/// shorter than the "sleep 60" of the tests. It finds a child process that the stop did not end.
fn assert_stopped(queue: &Queue, job: Child) {
    let began = Instant::now();
    let out = job.wait_with_output().unwrap();
    let time = began.elapsed();
    let details = || {
        let events = queue.events();
        format!("ended {time:?} after the stop\n{}{events:#?}", stderr(&out))
    };
    assert_eq!(out.status.code(), Some(143), "{}", details());
    assert!(time < Duration::from_secs(30), "{}", details());
}

fn stderr(out: &Output) -> String {
    String::from_utf8_lossy(&out.stderr).into_owned()
}

#[test]
fn jobs_run_in_order_and_low_jobs_run_last() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    // Each job fails if another job runs at the same time.
    let script = "mkdir busy || exit 9; echo $0 >> order; sleep 0.1; rmdir busy";
    let jobs = [
        queue.start_waiting(&["--low", "low 1", "sh", "-c", script, "low1"], "low 1"),
        queue.start_waiting(&["normal 1", "sh", "-c", script, "normal1"], "normal 1"),
        queue.start_waiting(&["--low", "low 2", "sh", "-c", script, "low2"], "low 2"),
        queue.start_waiting(&["normal 2", "sh", "-c", script, "normal2"], "normal 2"),
    ];
    assert_eq!(
        queue.status(),
        "active: blocker (0 min)\nwaiting 1: normal 1\nwaiting 2: normal 2\n\
         waiting 3: low 1\nwaiting 4: low 2\n"
    );
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
    for job in jobs {
        assert_eq!(code(job), Some(0));
    }
    assert_eq!(
        fs::read_to_string(queue.path("order")).unwrap(),
        "normal1\nnormal2\nlow1\nlow2\n"
    );
    assert_eq!(queue.status(), "active: nothing\n");
}

#[test]
fn the_next_job_starts_immediately_after_the_end_of_a_job() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let jobs: Vec<_> = (0..15).map(|_| queue.start(&["next", "true"])).collect();
    until("all jobs wait", || {
        queue.status().matches("waiting").count() == jobs.len()
    });
    fs::write(queue.path("go"), "").unwrap();
    for job in jobs.into_iter().chain([blocker]) {
        assert_eq!(code(job), Some(0));
    }
    let events = queue.events();
    let times = |kind: &str| -> Vec<f64> {
        let events = events.iter().filter(|event| event["event"] == kind);
        events.map(|event| event["t"].as_f64().unwrap()).collect()
    };
    let (starts, ends) = (times("started"), times("ended"));
    let mut gaps: Vec<_> = starts[1..].iter().zip(&ends).map(|(s, e)| s - e).collect();
    gaps.sort_by(f64::total_cmp);
    assert_eq!(gaps.len(), 15);
    assert!(gaps[0] >= 0.0, "two jobs ran at the same time: {gaps:?}");
    // Other tests can slow down some of the jobs, so only the median counts.
    assert!(gaps[7] < 0.15, "{gaps:?}");
}

#[test]
fn a_low_job_that_waited_20_minutes_runs_before_a_normal_job() {
    let queue = Queue::new();
    // The ticket of a low job that waits for 21 minutes. This test is its process.
    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap();
    let time = now.as_secs_f64() - 21.0 * 60.0;
    let ticket = queue.path(&format!("1-{time:017.6}-{}", std::process::id()));
    fs::write(&ticket, "old low\n").unwrap();
    let lock = File::open(&ticket).unwrap();
    lock.lock().unwrap();

    let job = queue.start_waiting(&["normal", "true"], "normal");
    assert_eq!(
        queue.status(),
        "active: nothing\nwaiting 1: old low\nwaiting 2: normal\n"
    );
    // The queue is free, but the normal job does not take its place.
    sleep(Duration::from_secs(1));
    assert_eq!(queue.events().len(), 1, "the normal job did not start");

    lock.unlock().unwrap();
    let out = job.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(stderr(&out).contains("Active: nothing. Waiting before it: 1\n"));
}

#[test]
fn exit_codes_and_messages() {
    let queue = Queue::new();
    let out = queue.run(&["a job", "sh", "-c", "echo out; exit 7"]);
    assert_eq!(out.status.code(), Some(7));
    assert_eq!(out.stdout, b"out\n");
    // The times can be higher on a slow computer.
    let times = |text: String| text.replace(|c: char| c.is_ascii_digit(), "");
    assert_eq!(
        times(stderr(&out)),
        "hilera: \"a job\" starts after  s\nhilera: \"a job\" ends after  s\n"
    );

    let out = queue.run(&["a job", "sh", "-c", "kill -KILL $$"]);
    assert_eq!(out.status.code(), Some(128 + 9));

    for args in [
        &[][..],
        &["a job"],
        &["--low", "a job"],
        &["--short", "--exclusive", "a job"],
        &["cancel"],
        &["cancel", "a", "job"],
    ] {
        let out = queue.run(args);
        assert_eq!(out.status.code(), Some(2));
        assert!(stderr(&out).starts_with("Use: hilera"));
    }
}

#[test]
fn the_version_is_the_version_of_the_release() {
    let out = Queue::new().run(&["--version"]);
    assert_eq!(out.status.code(), Some(0));
    let text = format!("hilera {}\n", env!("CARGO_PKG_VERSION"));
    assert_eq!(stdout(&out), text);
}

#[test]
fn a_command_that_cannot_run_fails_without_a_wait() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    fs::write(queue.path("plain"), "").unwrap();
    fs::create_dir(queue.path("folder")).unwrap();
    for (program, reason) in [
        ("no-such-command", "No such file or directory"),
        ("./no-such-command", "No such file or directory"),
        ("", "No such file or directory"),
        ("./plain", "Permission denied"),
        ("./folder", "Permission denied"),
        // This one is in PATH, but nobody can run it.
        ("plain", "Permission denied"),
    ] {
        // The blocker still runs, so a wait would never end.
        let out = queue
            .command(&["a job", program])
            .env("PATH", format!("/usr/bin:{}", queue.0.path().display()))
            .output()
            .unwrap();
        assert_eq!(out.status.code(), Some(127), "{program}");
        assert_eq!(
            stderr(&out),
            format!("hilera: cannot run {program}: {reason}\n")
        );
    }
    assert_eq!(queue.events().len(), 2, "only the blocker has events");
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
}

#[test]
fn cancel_removes_a_waiting_job() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let job = queue.start_waiting(&["a job", "touch", "ran"], "a job");
    let other = queue.start_waiting(&["other", "true"], "other");
    let out = queue.run(&["cancel", "a job"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(
        stderr(&out),
        "hilera: cancels \"a job\" (waiting)\nhilera: \"a job\" is canceled\n"
    );
    assert_eq!(
        queue.status(),
        "active: blocker (0 min)\nwaiting 1: other\n"
    );
    assert_eq!(code(job), Some(143));
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
    assert_eq!(code(other), Some(0));
    assert!(!queue.path("ran").exists());
}

#[test]
fn cancel_stops_the_active_job_and_waits_for_its_child_processes() {
    let queue = Queue::new();
    let script = "(trap 'sleep 1; touch cleaned; exit' TERM; echo > ready; \
                  while :; do sleep 0.1; done) & wait";
    let job = queue.start(&["a job", "sh", "-c", script]);
    queue.until_file("ready");
    let out = queue.run(&["cancel", "a job"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(queue.path("cleaned").exists());
    assert_eq!(queue.status(), "active: nothing\n");
    let end = queue.events().pop().unwrap();
    assert_eq!((&end["code"], &end["stopped"]), (&143.into(), &1.into()));
    assert_eq!(code(job), Some(143));
}

#[test]
fn cancel_stops_a_child_process_with_its_own_group() {
    let queue = Queue::new();
    let child = "setpgrp; $SIG{TERM} = sub { sleep 1; open F, '>cleaned'; exit }; \
                 open F, '>child'; print F \"$$\\n\"; close F; sleep 1 while 1";
    let job = queue.start(&["a job", "sh", "-c", "perl -e \"$0\" & wait", child]);
    let child = queue.pid("child");
    let out = queue.run(&["cancel", "a job"]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert!(queue.path("cleaned").exists());
    until_gone(child);
    assert_eq!(code(job), Some(143));
}

#[test]
fn a_stop_tells_once_that_it_cannot_search_for_child_processes() {
    let queue = Queue::new();
    let ps = queue.path("ps");
    let script = "trap '/bin/sleep 1; exit 3' TERM; echo $$ > child; \
                  while :; do /bin/sleep 0.1; done";
    for (reason, fake) in [
        ("No such file or directory", None),
        ("exit status: 1", Some("exit 1")),
        // The end by force must also reach a child process of "ps".
        (
            "no answer after 5 s",
            Some("/bin/sleep 60 & echo $! > hung; wait"),
        ),
    ] {
        if let Some(fake) = fake {
            fs::write(&ps, format!("#!/bin/sh\n{fake}\n")).unwrap();
            fs::set_permissions(&ps, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let _ = fs::remove_file(queue.path("child"));
        let job = queue
            .command(&["a job", "/bin/sh", "-c", script])
            .env("PATH", queue.0.path())
            .spawn()
            .unwrap();
        queue.pid("child");
        let began = Instant::now();
        send(&job, Signal::TERM);
        let out = job.wait_with_output().unwrap();
        assert!(began.elapsed() < Duration::from_secs(40), "{reason}");
        assert_eq!(out.status.code(), Some(3), "{}", stderr(&out));
        let message = format!("hilera: cannot run ps: {reason}. Child processes");
        assert_eq!(
            stderr(&out).matches(&message).count(),
            1,
            "{}",
            stderr(&out)
        );
    }
    until_gone(queue.pid("hung"));
}

#[test]
fn cancel_stops_suspended_processes() {
    let queue = Queue::new();
    let began = Instant::now();
    let active = queue.start(&["active", "sh", "-c", "echo $$ > child; exec sleep 60"]);
    let child = queue.pid("child");
    let waiting = queue.start_waiting(&["waiting", "true"], "waiting");
    kill_process(child, Signal::STOP).unwrap();
    for (name, job) in [("waiting", waiting), ("active", active)] {
        send(&job, Signal::STOP);
        let mut cancel = queue.start(&["cancel", name]);
        until("the cancel ends", || cancel.try_wait().unwrap().is_some());
        assert_eq!(code(job), Some(143), "{name}");
    }
    assert!(began.elapsed() < Duration::from_secs(30));
}

#[test]
fn cancel_needs_a_process_number_if_two_jobs_have_the_same_name() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let first = queue.start_waiting(&["same", "true"], "same");
    let second = queue.start(&["same", "true"]);
    until("both jobs wait", || queue.status().contains("waiting 2"));

    let out = queue.run(&["cancel", "same"]);
    assert_eq!(out.status.code(), Some(1));
    for job in [&first, &second] {
        let line = format!("hilera: {} \"same\" (waiting)\n", job.id());
        assert!(stderr(&out).contains(&line), "{}", stderr(&out));
    }

    let out = queue.run(&["cancel", &second.id().to_string()]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    assert_eq!(code(second), Some(143));
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
    assert_eq!(code(first), Some(0));
}

#[test]
fn cancel_never_stops_a_process_that_is_not_a_queue() {
    let queue = Queue::new();
    let out = queue.run(&["cancel", "a job"]);
    assert_eq!(out.status.code(), Some(1));
    assert_eq!(
        stderr(&out),
        "hilera: cannot cancel \"a job\": no such job\n"
    );

    // Files of a killed queue, whose process number now belongs to this test process.
    let pid = std::process::id();
    fs::write(queue.path("active"), format!("{pid}\t1000000000.0\tkilled")).unwrap();
    fs::write(
        queue.path(&format!("0-1000000000.000000-{pid}")),
        "killed\n",
    )
    .unwrap();
    for which in ["killed", &pid.to_string()] {
        assert_eq!(queue.run(&["cancel", which]).status.code(), Some(1));
    }
}

#[test]
fn cancel_at_the_start_of_a_job_waits_for_its_end() {
    for step in 0..40 {
        let queue = Queue::new();
        let job = queue.start(&["a job", "sleep", "30"]);
        until("the ticket", || queue.path("events.jsonl").exists());
        sleep(Duration::from_micros(step * 250));
        let out = queue.run(&["cancel", "a job"]);
        assert_eq!(out.status.code(), Some(0), "step {step}: {}", stderr(&out));
        let end = queue.events().pop().unwrap();
        assert_eq!(end["event"], "ended", "step {step}");
        assert_eq!(code(job), Some(143), "step {step}");
    }
}

#[test]
fn a_script_without_a_first_line_runs_in_the_shell() {
    let queue = Queue::new();
    let script = queue.path("script");
    fs::write(&script, "exit 5\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    let out = queue.run(&["a job", script.to_str().unwrap()]);
    assert_eq!(out.status.code(), Some(5), "{}", stderr(&out));
}

#[test]
fn a_caller_that_ignores_chld_gets_the_exit_code() {
    let queue = Queue::new();
    let queue_command = queue.command(&["a job", "sh", "-c", "exit 3"]);
    let mut command = Command::new("perl");
    command
        .args(["-e", "$SIG{CHLD} = 'IGNORE'; exec @ARGV"])
        .arg(queue_command.get_program())
        .args(queue_command.get_args());
    for (name, value) in queue_command.get_envs() {
        match value {
            Some(value) => command.env(name, value),
            None => command.env_remove(name),
        };
    }
    assert_eq!(command.output().unwrap().status.code(), Some(3));
}

#[test]
fn events_have_the_format_of_the_perl_tool() {
    let queue = Queue::new();
    let out = queue
        .command(&["--low", "a job", "sh", "-c", "exit 3"])
        .env("T3CODE_THREAD_ID", "t1")
        .env("CLAUDE_CODE_SESSION_ID", "s1")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(3));

    let mut events = queue.events();
    let cwd = queue.0.path().canonicalize().unwrap();
    let id = events[0]["id"].as_str().unwrap().to_string();
    let pid = events[0]["pid"].as_u64().unwrap();
    assert!(
        id.starts_with("1-") && id.ends_with(&format!("-{pid}")),
        "{id}"
    );
    let end = events[2].as_object_mut().unwrap();
    assert!(end.remove("cpu_time").unwrap().as_f64().is_some());
    let memory = end.remove("peak_memory").unwrap();
    assert!(memory.as_u64() > Some(100_000), "{memory}");
    for event in &mut events {
        let time = event.as_object_mut().unwrap().remove("t").unwrap();
        assert!(time.as_f64().unwrap() > 1.7e9);
    }
    assert_eq!(
        events,
        [
            serde_json::json!({
                "event": "queued", "id": id, "pid": pid, "name": "a job", "low": 1, "cwd": cwd,
                "command": ["sh", "-c", "exit 3"], "thread": "t1", "session": "s1",
            }),
            serde_json::json!({"event": "started", "id": id}),
            serde_json::json!({"event": "ended", "id": id, "code": 3, "stopped": 0}),
        ]
    );
}

#[test]
fn a_problem_with_the_log_does_not_stop_a_job() {
    let queue = Queue::new();
    let out = queue
        .command(&["a job", "sh", "-c", "exit 4"])
        .env("HILERA_LOG", "/no/such/folder/log")
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(4));
}

#[test]
fn the_end_of_a_job_has_the_time_of_all_its_processes() {
    let queue = Queue::new();
    // Each process ends before or between two measurements. The first one has another parent
    // process, which waits for it. The loop counts its own time and the time of the system for it,
    // as the queue does. On a busy computer, the second part can be large.
    let work = "perl -e 'while ((times)[0] + (times)[1] < 0.3) {}'";
    let script = format!("({work}; :); {work} & {work}; wait");
    let out = queue.run(&["a job", "sh", "-c", &script]);
    assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    let end = queue.events().pop().unwrap();
    let time = end["cpu_time"].as_f64().unwrap();
    assert!((0.85..5.0).contains(&time), "{end}");
    assert!(end["peak_memory"].as_u64() > Some(500_000), "{end}");
}

#[test]
fn a_job_keeps_the_time_that_no_parent_got() {
    let work = "perl -e 'while ((times)[0] < 0.6) {} open F, q(>done); sleep 1'";
    // On macOS, a process loses the time of its child processes if it starts another program.
    let exec = format!("{work}; exec sleep 0.1");
    // The shell ends before its child process.
    let late = "perl -e '$SIG{TERM} = sub { sleep 1; exit }; while ((times)[0] < 0.6) {} \
                sleep 1; open F, q(>done); sleep 60'; true";
    for (script, stops) in [(exec.as_str(), false), (late, true)] {
        let queue = Queue::new();
        let job = queue.start(&["a job", "sh", "-c", script]);
        queue.until_file("done");
        if stops {
            send(&job, Signal::TERM);
            assert_stopped(&queue, job);
        } else {
            assert_eq!(code(job), Some(0));
        }
        let end = queue.events().pop().unwrap();
        assert!(end["cpu_time"].as_f64() > Some(0.55), "{script}: {end}");
    }
}

#[test]
fn the_end_of_a_job_moves_old_events_to_another_file() {
    let queue = Queue::new();
    let old = "{\"event\":\"queued\",\"id\":\"0-1.000000-1\",\"t\":1}\n\
               {\"event\":\"ended\",\"id\":\"0-1.000000-1\",\"t\":2}\n";
    fs::write(queue.path("events.jsonl"), old).unwrap();
    assert_eq!(queue.run(&["a job", "true"]).status.code(), Some(0));
    let kinds: Vec<_> = queue.events().iter().map(|e| e["event"].clone()).collect();
    assert_eq!(kinds, ["queued", "started", "ended"]);
    let moved = fs::read_to_string(queue.path("events.1.jsonl")).unwrap();
    assert!(moved.starts_with(old));
}

#[test]
fn a_nested_call_does_not_wait() {
    let queue = Queue::new();
    let inner = env!("CARGO_BIN_EXE_hilera");
    let out = queue.run(&["outer", inner, "--low", "inner", "sh", "-c", "exit 6"]);
    assert_eq!(out.status.code(), Some(6));
    assert!(!stderr(&out).contains("inner"), "{}", stderr(&out));
    assert_eq!(queue.events().len(), 3, "only the outer job has events");

    let out = queue.run(&["outer", inner, "inner", "no-such-command"]);
    assert_eq!(out.status.code(), Some(127));
}

#[test]
fn a_stop_ends_the_job_with_its_child_processes() {
    for signal in [Signal::TERM, Signal::INT, Signal::HUP] {
        let queue = Queue::new();
        // "sleep" can end before the shell gets the signal. "wait $!" then gives the exit code of
        // "sleep", which is also 143. A plain "wait" gives 0.
        let script = "sleep 60 & echo $! > child; wait $!";
        let job = queue.start(&["a job", "sh", "-c", script]);
        let child = queue.pid("child");
        send(&job, signal);
        // The job gets TERM for each stop signal.
        assert_stopped(&queue, job);
        until_gone(child);
        assert_eq!(queue.status(), "active: nothing\n");
        let end = queue.events().pop().unwrap();
        assert_eq!((&end["code"], &end["stopped"]), (&143.into(), &1.into()));
    }
}

#[test]
fn a_stop_waits_for_a_slow_child_process() {
    let queue = Queue::new();
    let script = "(trap 'sleep 1; touch cleaned; exit' TERM; echo > ready; \
                  while :; do sleep 0.1; done) & wait";
    let job = queue.start(&["a job", "sh", "-c", script]);
    queue.until_file("ready");
    send(&job, Signal::TERM);
    assert_eq!(code(job), Some(143));
    assert!(queue.path("cleaned").exists());
}

#[test]
fn a_stop_removes_a_waiting_job() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let job = queue.start_waiting(&["a job", "touch", "ran"], "a job");
    send(&job, Signal::TERM);
    assert_eq!(code(job), Some(143));
    assert_eq!(queue.status(), "active: blocker (0 min)\n");
    let end = queue.events().pop().unwrap();
    assert_eq!(
        (&end["event"], &end["stopped"]),
        (&"ended".into(), &1.into())
    );

    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
    assert!(!queue.path("ran").exists());
}

#[test]
fn a_stop_at_the_start_of_a_job_does_not_get_lost() {
    // The stop comes at a different moment around the start each time.
    for step in 0..40 {
        let queue = Queue::new();
        let began = Instant::now();
        let job = queue.start(&["a job", "sleep", "30"]);
        until("the ticket or the start", || {
            queue.path("events.jsonl").exists()
        });
        sleep(Duration::from_micros(step * 250));
        send(&job, Signal::TERM);
        assert_eq!(code(job), Some(143), "step {step}");
        assert!(began.elapsed() < Duration::from_secs(15), "step {step}");
    }
}

#[test]
fn a_killed_waiting_job_does_not_block_the_queue() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let mut job = queue.start_waiting(&["killed", "true"], "killed");
    job.kill().unwrap();
    job.wait().unwrap();
    assert_eq!(queue.status(), "active: blocker (0 min)\n");
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
}

#[test]
fn a_ticket_with_the_number_of_another_process_does_not_block_the_queue() {
    let queue = Queue::new();
    // This test process is alive, but it is not a queue.
    let ticket = format!("0-1000000000.000000-{}", std::process::id());
    fs::write(queue.path(&ticket), "old\n").unwrap();
    assert_eq!(queue.status(), "active: nothing\n");
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
    assert!(queue.path(&ticket).exists(), "it can be a Perl ticket");
}

#[test]
fn after_a_killed_queue_the_next_job_waits_for_the_old_command() {
    let queue = Queue::new();
    let mut killed = queue.start(&[
        "killed",
        "sh",
        "-c",
        "echo $$ > command; until [ -e go ]; do sleep 0.05; done; touch finished",
    ]);
    let command = queue.pid("command");
    killed.kill().unwrap();
    killed.wait().unwrap();

    let next = queue.start_waiting(&["next", "test", "-e", "finished"], "next");
    sleep(Duration::from_secs(1));
    assert_eq!(queue.status(), "active: killed (0 min)\nwaiting 1: next\n");
    assert!(!is_gone(command));
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(next), Some(0), "the old command ended first");
    assert_eq!(queue.status(), "active: nothing\n");
}

#[test]
fn a_background_process_of_a_finished_job_does_not_block_the_queue() {
    let queue = Queue::new();
    let script = "sleep 60 > /dev/null 2>&1 & echo $! > child";
    assert_eq!(
        queue.run(&["a job", "sh", "-c", script]).status.code(),
        Some(0)
    );
    let child = queue.pid("child");
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
    assert!(
        !is_gone(child),
        "the process still runs, as with the Perl tool"
    );
    kill_process(child, Signal::KILL).unwrap();
}

#[test]
fn a_terminal_stop_reaches_the_job() {
    use std::os::unix::process::CommandExt;
    // Control-C goes to the group of the queue. The job has its own group.
    let queue = Queue::new();
    let job = queue
        .command(&["a job", "sh", "-c", "echo $$ > child; exec sleep 60"])
        .process_group(0)
        .spawn()
        .unwrap();
    let child = queue.pid("child");
    kill_process_group(Pid::from_child(&job), Signal::INT).unwrap();
    assert_stopped(&queue, job);
    until_gone(child);
}

#[test]
fn a_stop_that_cannot_reach_the_command_shows_a_message() {
    use std::io::{BufRead, BufReader};
    // The command moves to the group of its child process, so its first group is gone.
    let script = "my $child = fork; if (!$child) { sleep 60; exit } \
                  setpgrp($child, $child); setpgrp(0, $child); \
                  open F, '>ready'; print F \"$child\\n\"; close F; \
                  for (1 .. 400) { last if -e 'go'; select(undef, undef, undef, 0.05) } \
                  kill 'KILL', $child; waitpid($child, 0); exit 0";
    let queue = Queue::new();
    let mut job = queue.start(&["a job", "perl", "-e", script]);
    queue.pid("ready");
    let mut lines = BufReader::new(job.stderr.take().unwrap())
        .lines()
        .map(Result::unwrap);
    send(&job, Signal::TERM);
    let is_message = |line: &String| line.starts_with("hilera: cannot stop the command: ");
    let mut seen = Vec::new();
    while !seen.last().is_some_and(is_message) {
        let Some(line) = lines.next() else {
            panic!("no message: {seen:#?}{:#?}", queue.events());
        };
        seen.push(line);
    }
    // macOS can keep an empty group for a moment. It then gives the second reason.
    let reasons = ["No such process", "Operation not permitted"];
    let message = seen.last().unwrap();
    assert!(reasons.iter().any(|r| message.contains(r)), "{seen:#?}");
    fs::write(queue.path("go"), "").unwrap();
    assert!(!lines.any(|line| is_message(&line)), "only once");
    assert_eq!(code(job), Some(0));
}

#[test]
fn the_program_works_through_a_link() {
    // As on the Mac: a link in another folder starts the program in the main folder.
    let queue = Queue::new();
    let link = queue.path("link");
    symlink(env!("CARGO_BIN_EXE_hilera"), &link).unwrap();
    let run = |args: &[&str]| {
        let mut command = Command::new(&link);
        command
            .args(args)
            .env("HILERA_DIR", queue.0.path())
            .env_remove("HILERA_LOG")
            .env_remove("HILERA_HELD");
        stderr(&command.output().unwrap())
    };
    let text = run(&["a job", "true"]);
    assert!(text.starts_with("hilera: \"a job\" starts"), "{text}");
    assert!(run(&[]).starts_with("Use: hilera "));
}

#[test]
fn the_default_folder_is_made_in_the_home_folder() {
    let queue = Queue::new();
    let out = queue
        .command(&["a job", "true"])
        .env_remove("HILERA_DIR")
        .env_remove("XDG_STATE_HOME")
        .env("HOME", queue.0.path())
        .output()
        .unwrap();
    assert!(out.status.success(), "{}", stderr(&out));
    let data = if cfg!(target_os = "macos") {
        "Library/Application Support/hilera"
    } else {
        ".local/state/hilera"
    };
    assert!(queue.path(data).join("queue/lock").exists());
    assert!(queue.path(data).join("events.jsonl").exists());
}

#[cfg(target_os = "macos")]
#[test]
fn the_macos_app_always_starts_the_installed_program() {
    let queue = Queue::new();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../macos/make-app.sh");
    let folder = queue.path("My Applications");
    let contents = folder.join("Hilera.app/Contents");
    let make = |program: &str| {
        let mut command = Command::new(script);
        let command = command.arg(program).arg(&folder);
        command.current_dir(queue.0.path()).output().unwrap()
    };
    assert_eq!(make("hilera").status.code(), Some(1), "no such program");
    assert!(!folder.exists());

    // The second run finds the app of the first run.
    for name in ["old", "hilera"] {
        fs::copy(env!("CARGO_BIN_EXE_hilera"), queue.path(name)).unwrap();
        let out = make(name);
        assert!(out.status.success(), "{}", stderr(&out));
        let target = fs::canonicalize(contents.join("MacOS/Hilera")).unwrap();
        assert_eq!(target, fs::canonicalize(queue.path(name)).unwrap());
    }
    for file in ["Info.plist", "Resources/Hilera.icns"] {
        assert!(contents.join(file).is_file(), "{file}");
    }
    let mut plutil = Command::new("plutil");
    let lint = plutil.arg("-lint").arg(contents.join("Info.plist"));
    assert!(lint.output().unwrap().status.success());
    let info = fs::read_to_string(contents.join("Info.plist")).unwrap();
    let version = format!("<string>{}</string>", env!("CARGO_PKG_VERSION"));
    assert_eq!(info.matches(&version).count(), 2, "{info}");

    // As "Install" in the README: "mv" replaces the program.
    fs::write(queue.path("new"), "#!/bin/sh\necho new\n").unwrap();
    fs::set_permissions(queue.path("new"), fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(queue.path("new"), queue.path("hilera")).unwrap();
    let out = Command::new(contents.join("MacOS/Hilera")).output();
    assert_eq!(stdout(&out.unwrap()), "new\n");
}

#[cfg(target_os = "macos")]
#[test]
fn the_app_of_a_release_contains_the_program() {
    let queue = Queue::new();
    let script = concat!(env!("CARGO_MANIFEST_DIR"), "/../../macos/make-app.sh");
    let source = queue.path("hilera");
    fs::copy(env!("CARGO_BIN_EXE_hilera"), &source).unwrap();
    fs::write(queue.path("licenses"), "all licenses").unwrap();
    let contents = queue.path("Hilera.app/Contents");
    let program = contents.join("MacOS/Hilera");
    // The second run replaces a link, and it must not write through this link.
    for options in [&[][..], &["--copy", "licenses"]] {
        let mut command = Command::new(script);
        let command = command.current_dir(queue.0.path()).args(options);
        let command = command.arg(&source).arg(queue.0.path());
        let out = command.output().unwrap();
        assert!(out.status.success(), "{}", stderr(&out));
        let is_link = fs::symlink_metadata(&program).unwrap().is_symlink();
        assert_eq!(is_link, options.is_empty());
    }
    for file in ["LICENSE.txt", "Licenses.html"] {
        assert!(contents.join("Resources").join(file).is_file(), "{file}");
    }
    fs::remove_file(&source).unwrap();
    let out = Command::new(&program).arg("--version").output().unwrap();
    assert!(out.status.success());
}

#[cfg(target_os = "linux")]
#[test]
fn without_a_display_the_app_gives_an_error() {
    let queue = Queue::new();
    for args in [&["app"][..], &["dashboard"], &["app", "--background"]] {
        let mut command = queue.command(args);
        let out = command.env_remove("DISPLAY").env_remove("WAYLAND_DISPLAY");
        let out = out.output().unwrap();
        assert_eq!(out.status.code(), Some(1), "{args:?}");
        let text = "hilera: cannot open a window: there is no display\n";
        assert_eq!(stderr(&out), text, "{args:?}");
    }
}

#[test]
fn a_short_job_runs_beside_the_active_job() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let next = queue.start_waiting(&["next", "true"], "next");
    // The job that came first and is not short does not stop it.
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    let status = "active: long (0 min)\nactive: short (0 min)\nwaiting 1: next\n";
    assert_eq!(queue.status(), status);

    // There is only one place for short jobs.
    let second = queue.start_waiting(&["--low", "--short", "second", "true"], "second");
    some_polls();
    assert_eq!(queue.status(), format!("{status}waiting 2: second\n"));

    let out = queue.run(&["cancel", "short"]);
    let text = "hilera: cancels \"short\" (active)\nhilera: \"short\" is canceled\n";
    assert_eq!(stderr(&out), text);
    assert_eq!(code(short), Some(143));
    let out = second.wait_with_output().unwrap();
    assert_eq!(out.status.code(), Some(0));
    assert!(stderr(&out).contains("Active: long (0 min) and short (0 min). "));
    assert!(stderr(&out).contains(" s, beside the active job\n"));
    until("the short jobs are gone", || {
        queue.status() == "active: long (0 min)\nwaiting 1: next\n"
    });
    queue.finish("long", long);
    assert_eq!(code(next), Some(0));

    let events = queue.events();
    let count = |field: &str| events.iter().filter(|event| event[field] == 1).count();
    assert_eq!((count("short"), count("beside")), (2, 2));
    let left = fs::read_dir(queue.0.path()).unwrap();
    let left = left.map(|file| file.unwrap().file_name().into_string().unwrap());
    let is_of_job = |name: &String| name.starts_with("short-0") || name.ends_with("active");
    assert_eq!(left.filter(is_of_job).count(), 0);
}

#[test]
fn a_long_job_runs_beside_a_job_in_another_folder() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    // This job uses the files of the active job, but the next one can pass it.
    let mut same = queue.command(&["same", "true"]);
    let same = same.current_dir(queue.path("one")).spawn().unwrap();
    until("it waits", || queue.status().contains("waiting 1: same"));
    let two = queue.start_in_folder(&[], "two");
    queue.until_file("two/runs");
    let status = "active: one (0 min)\nactive: two (0 min)\nwaiting 1: same\n";
    assert_eq!(queue.status(), status);
    // Two jobs is the limit.
    let three = queue.start_in_folder(&["--low"], "three");
    some_polls();
    assert_eq!(queue.status(), format!("{status}waiting 2: three\n"));

    // The other job counts as the active job after the first one ends.
    assert_eq!(queue.finish_in_folder("one", one), main_cores());
    assert_eq!(code(same), Some(0));
    queue.until_file("three/runs");
    let status = "active: three (0 min)\nactive: two (0 min)\n";
    assert_eq!(queue.status(), status);
    let half = all_cores().div_ceil(2);
    assert_eq!(queue.finish_in_folder("two", two), half);
    assert_eq!(queue.finish_in_folder("three", three), half);
    let events = queue.events();
    let beside = events.iter().filter(|event| event["beside"] == 1).count();
    assert_eq!(beside, 3);
    let left = fs::read_dir(queue.0.path()).unwrap();
    let mut left = left.map(|file| file.unwrap().file_name().into_string().unwrap());
    assert!(!left.any(|name| name.contains("facts")));
}

#[test]
fn the_next_job_needs_room_beside_a_long_job_in_the_second_place() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    let two = queue.start_in_folder(&[], "two");
    queue.until_file("two/runs");
    queue.finish_in_folder("one", one);
    // The first job never starts beside another one, and the second one uses the same files.
    let mut never = queue.command(&["never", "true"]);
    let never = never.env("HILERA_BESIDE", "never").spawn().unwrap();
    let mut same = queue.command(&["same", "true"]);
    let same = same.current_dir(queue.path("two")).spawn().unwrap();
    until("both wait", || queue.status().contains("waiting 2: "));
    some_polls();
    assert!(queue.status().contains("waiting 2: "));
    queue.finish_in_folder("two", two);
    assert_eq!(code(never), Some(0));
    assert_eq!(code(same), Some(0));
}

#[test]
fn a_long_job_does_not_pass_an_exclusive_job() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    let alone = queue.start_in_folder(&["--exclusive"], "alone");
    until("it waits", || queue.status().contains("waiting 1: alone"));
    let two = queue.start_in_folder(&[], "two");
    some_polls();
    assert!(!queue.path("two/runs").exists());
    queue.finish_in_folder("one", one);
    assert_eq!(queue.finish_in_folder("alone", alone), all_cores());
    assert_eq!(queue.finish_in_folder("two", two), main_cores());
}

#[test]
fn many_long_jobs_in_different_folders_run_two_at_a_time() {
    let queue = Queue::new();
    fs::create_dir(queue.path("run")).unwrap();
    let script = r#"
        mkdir ../run/$0-$$ || exit 9
        for _ in 1 2 3; do
            count=$(ls ../run | wc -l)
            [ $count -le 2 ] || exit 8
            [ $count -eq 1 ] || ! ls ../run | grep -q alone || exit 7
            sleep 0.1
        done
        rmdir ../run/$0-$$"#;
    let jobs: Vec<_> = (0..16)
        .map(|n| {
            let (kind, option) =
                [("alone", "--exclusive"), ("long", "--low")][usize::from(n % 5 != 0)];
            let folder = queue.path(&format!("folder-{n}"));
            fs::create_dir(&folder).unwrap();
            let mut command = queue.command(&[option, kind, "sh", "-c", script, kind]);
            command.current_dir(folder).spawn().unwrap()
        })
        .collect();
    for job in jobs {
        let out = job.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    assert_eq!(queue.status(), "active: nothing\n");
    assert!(queue.events().iter().any(|event| event["beside"] == 1));
}

#[test]
fn a_job_without_a_measurement_passes_a_job_that_must_measure() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    fs::create_dir(queue.path("auto")).unwrap();
    let mut auto = queue.command(&["auto", "true"]);
    let auto = auto
        .current_dir(queue.path("auto"))
        .env("HILERA_BESIDE", "auto")
        .spawn()
        .unwrap();
    until("it waits", || queue.status().contains("waiting 1: auto"));
    let two = queue.start_in_folder(&[], "two");
    queue.until_file("two/runs");
    let status = "active: one (0 min)\nactive: two (0 min)\nwaiting 1: auto\n";
    assert_eq!(queue.status(), status);
    queue.finish_in_folder("two", two);
    queue.finish_in_folder("one", one);
    assert_eq!(code(auto), Some(0));
}

#[test]
fn a_long_job_does_not_start_beside_a_new_job() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    fs::create_dir(queue.path("two")).unwrap();
    let mut two = queue.command(&["two", "touch", "runs"]);
    let two = two
        .current_dir(queue.path("two"))
        .env("HILERA_BESIDE", "auto")
        .spawn()
        .unwrap();
    // The other tests can use all cores, so the job does not always start before the end of "one".
    let began = Instant::now();
    while !queue.path("two/runs").exists() && began.elapsed() < Duration::from_secs(16) {
        sleep(Duration::from_millis(50));
    }
    queue.finish_in_folder("one", one);
    assert_eq!(code(two), Some(0));
    let events = queue.events();
    let starts: Vec<_> = events
        .iter()
        .filter(|event| event["event"] == "started")
        .collect();
    let wait = starts[1]["t"].as_f64().unwrap() - starts[0]["t"].as_f64().unwrap();
    assert!(wait >= 10.0, "the active job was new: {wait} s");
}

#[test]
fn an_old_file_of_the_second_place_does_not_stop_a_job() {
    let queue = Queue::new();
    let one = queue.start_in_folder(&[], "one");
    queue.until_file("one/runs");
    for name in ["beside-active", "beside-active-facts"] {
        fs::write(queue.path(name), "old").unwrap();
        fs::set_permissions(queue.path(name), fs::Permissions::from_mode(0o400)).unwrap();
    }
    let two = queue.start_in_folder(&[], "two");
    queue.finish_in_folder("two", two);
    queue.finish_in_folder("one", one);
}

#[test]
fn a_job_is_short_after_two_short_runs() {
    let queue = Queue::new();
    let lint = ["lint", "sh", "-c", "echo lint"];
    assert_eq!(queue.run(&lint).status.code(), Some(0));
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let waits = queue.start_waiting(&lint, "lint");
    some_polls();
    assert!(
        queue.status().contains("waiting 1: lint"),
        "one run is not enough"
    );
    queue.finish("long", long);
    assert_eq!(code(waits), Some(0));

    let other = queue.start_named(&[], "other");
    queue.until_file("other-runs");
    assert_eq!(queue.run(&lint).status.code(), Some(0), "it does not wait");

    // An exclusive job waits also if it is short, and so does a job without this feature.
    let alone = queue.start_waiting(&[&["--exclusive"], &lint[..]].concat(), "lint");
    let never = queue.command(&lint).env("HILERA_BESIDE", "never").spawn();
    until("both wait", || queue.status().contains("waiting 2: lint"));
    some_polls();
    assert!(queue.status().contains("waiting 2: lint"));
    queue.finish("other", other);
    assert_eq!(code(alone), Some(0));
    assert_eq!(code(never.unwrap()), Some(0));
}

#[test]
fn a_job_that_was_long_is_not_short() {
    let queue = Queue::new();
    let id = "0-1.000000-1";
    let folder = queue.0.path().canonicalize().unwrap();
    let time = now() - 1000.0;
    let events = [
        serde_json::json!({"event": "queued", "id": id, "t": time, "name": "a job", "cwd": folder,
                           "command": ["true"]}),
        serde_json::json!({"event": "started", "id": id, "t": time}),
        serde_json::json!({"event": "ended", "id": id, "t": time + 125.0, "code": 0}),
    ];
    let log = events.map(|event| format!("{event}\n")).concat();
    fs::write(queue.path("events.jsonl"), log).unwrap();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let job = queue.start_waiting(&["--short", "a job", "true"], "a job");
    some_polls();
    assert!(queue.status().contains("waiting 1: a job"));
    queue.finish("long", long);
    let out = job.wait_with_output().unwrap();
    let text = "ignores --short, because the last run of this job took 125 s\n";
    assert!(stderr(&out).contains(text), "{}", stderr(&out));
}

#[test]
fn an_exclusive_job_runs_alone() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    let alone = queue.start_named(&["--exclusive", "--short"], "alone");
    until("it waits", || queue.status().contains("waiting 1: alone"));
    queue.finish("long", long);
    some_polls();
    // The first place is free, but the short job still runs.
    assert_eq!(queue.status(), "active: short (0 min)\nwaiting 1: alone\n");
    let late = queue.start_named(&["--short"], "late");
    some_polls();
    assert!(
        !queue.runs("late"),
        "no job starts before the exclusive one"
    );
    queue.finish("short", short);
    queue.until_file("alone-runs");
    some_polls();
    assert!(!queue.runs("late"));
    assert_eq!(queue.status(), "active: alone (0 min)\nwaiting 1: late\n");
    // A process of an older version uses only this lock.
    let lock = File::open(queue.path("lock")).unwrap();
    assert!(lock.try_lock().is_err());
    queue.finish("alone", alone);
    queue.until_file("late-runs");
    queue.finish("late", late);
}

#[test]
fn a_waiting_exclusive_job_can_be_canceled() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    let alone = queue.start_waiting(&["--exclusive", "alone", "true"], "alone");
    queue.finish("long", long);
    some_polls();
    // It holds the lock of the first place now.
    assert_eq!(queue.run(&["cancel", "alone"]).status.code(), Some(0));
    assert_eq!(code(alone), Some(143));
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
    queue.finish("short", short);
}

#[test]
fn a_short_job_does_not_hold_up_the_next_job() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let next = queue.start_named(&[], "next");
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    queue.finish("long", long);
    queue.until_file("next-runs");
    let status = "active: next (0 min)\nactive: short (0 min)\n";
    assert_eq!(queue.status(), status);
    queue.finish("next", next);
    queue.finish("short", short);
}

#[test]
fn a_short_job_that_runs_too_long_gets_no_new_job_beside_it() {
    let queue = Queue::new();
    let text = |since: f64| format!("{}\t{since:.6}\tslow", std::process::id());
    let lock = queue.locked("beside-lock", "");
    let active = queue.locked("beside-active", &text(now() - 125.0));
    let next = queue.start_waiting(&["next", "true"], "next");
    some_polls();
    assert_eq!(queue.status(), "active: slow (2 min)\nwaiting 1: next\n");
    lock.unlock().unwrap();
    assert_eq!(code(next), Some(0));

    lock.lock().unwrap();
    active.unlock().unwrap();
    let mut active = queue.locked("beside-active", &text(now() - 60.0));
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));

    // The wait has a limit.
    active.unlock().unwrap();
    active = queue.locked("beside-active", &text(now() - 1201.0));
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
    drop(active);
}

#[test]
fn a_job_that_waits_with_the_lock_keeps_the_order_and_shows_no_old_job() {
    let queue = Queue::new();
    // The file of a killed job whose command is over.
    fs::write(queue.path("active"), "1\t1000000000.0\tkilled").unwrap();
    let lock = queue.locked("beside-lock", "");
    let text = format!("{}\t{:.6}\tslow", std::process::id(), now() - 125.0);
    let _active = queue.locked("beside-active", &text);
    let script = "echo $0 >> order";
    let args = ["--low", "--exclusive", "low", "sh", "-c", script, "low"];
    let low = queue.start_waiting(&args, "low");
    some_polls();
    assert_eq!(queue.status(), "active: slow (2 min)\nwaiting 1: low\n");
    // The low job is exclusive, so it keeps the lock. But it must give it to the normal job.
    let normal = queue.start_waiting(&["normal", "sh", "-c", script, "normal"], "normal");
    some_polls();
    lock.unlock().unwrap();
    assert_eq!(code(normal), Some(0));
    assert_eq!(code(low), Some(0));
    let order = fs::read_to_string(queue.path("order")).unwrap();
    assert_eq!(order, "normal\nlow\n");
}

#[test]
fn without_the_second_lock_only_an_exclusive_job_fails() {
    let queue = Queue::new();
    // Nobody can write to a folder as a file. This also works for root.
    fs::create_dir(queue.path("beside-lock")).unwrap();
    assert_eq!(queue.run(&["a job", "true"]).status.code(), Some(0));
    for (option, exit) in [("--short", 0), ("--exclusive", 1)] {
        let out = queue.run(&[option, "a job", "true"]);
        assert_eq!(out.status.code(), Some(exit));
        let text = stderr(&out);
        assert!(
            text.contains("cannot write to ") && text.contains("beside-lock: "),
            "{text}"
        );
    }
}

#[test]
fn short_jobs_start_in_the_order_of_the_queue() {
    let queue = Queue::new();
    let blocker = queue.start_blocker();
    let first = queue.start_named(&["--short"], "first");
    queue.until_file("first-runs");
    let script = "echo $0 >> order";
    let mut jobs = Vec::new();
    for (options, name) in [
        (&["--short", "--low"][..], "low"),
        (&["--short"], "one"),
        (&["--short"], "two"),
        (&["--short"], "three"),
    ] {
        let args = [options, &[name, "sh", "-c", script, name]].concat();
        jobs.push(queue.start_waiting(&args, name));
    }
    queue.finish("first", first);
    for job in jobs {
        assert_eq!(code(job), Some(0));
    }
    let order = fs::read_to_string(queue.path("order")).unwrap();
    assert_eq!(order, "one\ntwo\nthree\nlow\n");
    fs::write(queue.path("go"), "").unwrap();
    assert_eq!(code(blocker), Some(0));
}

#[test]
fn many_jobs_at_the_same_time_keep_the_rules() {
    let queue = Queue::new();
    fs::create_dir(queue.path("run")).unwrap();
    // $0 is the kind of the job. A job fails if it sees a job that must not run beside it.
    let script = r#"
        mkdir run/$0-$$ || exit 9
        look() {
            count=$(ls run | wc -l)
            [ $count -le 2 ] || exit 8
            [ $0 != alone ] || [ $count -eq 1 ] || exit 7
            [ $0 != normal ] || [ $(ls run | grep -c normal) -eq 1 ] || exit 6
            [ $0 = alone ] || ! ls run | grep -q alone || exit 5
        }
        look; sleep 0.1; look; sleep 0.1; look
        rmdir run/$0-$$"#;
    let kinds = [
        ("normal", ""),
        ("short", "--short"),
        ("alone", "--exclusive"),
        ("short", "--short"),
    ];
    let jobs: Vec<_> = (0..24)
        .map(|n| {
            let (kind, option) = kinds[n % kinds.len()];
            let args = [option, kind, "sh", "-c", script, kind];
            queue.start(&args[usize::from(option.is_empty())..])
        })
        .collect();
    for job in jobs {
        let out = job.wait_with_output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
    }
    assert_eq!(queue.status(), "active: nothing\n");
    let events = queue.events();
    let beside = events.iter().filter(|event| event["beside"] == 1).count();
    assert!(beside > 0, "some jobs ran beside another one");
}

#[test]
fn after_a_killed_short_job_its_command_keeps_the_second_place() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let mut killed = queue.start_named(&["--short"], "killed");
    queue.until_file("killed-runs");
    killed.kill().unwrap();
    killed.wait().unwrap();
    let short = queue.start_named(&["--short"], "short");
    some_polls();
    let status = "active: long (0 min)\nactive: killed (0 min)\nwaiting 1: short\n";
    assert_eq!(queue.status(), status);
    let alone = queue.start_waiting(
        &["--exclusive", "alone", "test", "-e", "killed-done"],
        "alone",
    );
    queue.finish("long", long);
    // The first place is free, so the short job gets it.
    queue.until_file("short-runs");
    queue.finish("short", short);
    some_polls();
    assert_eq!(queue.status(), "active: killed (0 min)\nwaiting 1: alone\n");
    fs::write(queue.path("killed-go"), "").unwrap();
    assert_eq!(code(alone), Some(0), "the old command ended first");
    assert_eq!(queue.status(), "active: nothing\n");
}

#[test]
fn after_a_killed_long_job_its_command_keeps_the_first_place() {
    let queue = Queue::new();
    let mut killed = queue.start_named(&[], "killed");
    queue.until_file("killed-runs");
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    killed.kill().unwrap();
    killed.wait().unwrap();
    // The short job must not keep the lock of the first place.
    let next = queue.start_waiting(&["next", "test", "-e", "killed-done"], "next");
    some_polls();
    assert!(queue.status().contains("waiting 1: next"));
    fs::write(queue.path("killed-go"), "").unwrap();
    assert_eq!(code(next), Some(0), "the old command ended first");
    queue.finish("short", short);
}

#[test]
fn after_a_killed_exclusive_job_its_command_still_runs_alone() {
    let queue = Queue::new();
    let mut killed = queue.start_named(&["--exclusive"], "killed");
    queue.until_file("killed-runs");
    killed.kill().unwrap();
    killed.wait().unwrap();
    let short = queue.start_named(&["--short"], "short");
    let next = queue.start_named(&[], "next");
    some_polls();
    assert!(!queue.runs("short") && !queue.runs("next"));
    assert!(
        queue
            .status()
            .starts_with("active: killed (0 min)\nwaiting 1: ")
    );
    fs::write(queue.path("killed-go"), "").unwrap();
    queue.finish("short", short);
    queue.finish("next", next);
}

#[test]
fn a_killed_waiting_exclusive_job_does_not_block_the_queue() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    let mut alone = queue.start_waiting(&["--exclusive", "alone", "true"], "alone");
    queue.finish("long", long);
    some_polls();
    alone.kill().unwrap();
    alone.wait().unwrap();
    assert_eq!(queue.run(&["next", "true"]).status.code(), Some(0));
    queue.finish("short", short);
}

#[test]
fn jobs_of_an_older_version_follow_the_same_rules() {
    // An older version knows only the tickets, "lock" and "active". This test takes its place.
    let queue = Queue::new();
    let pid = std::process::id();
    let lock = queue.locked("lock", "");
    let active = queue.locked("active", &format!("{pid}\t{:.6}\told", now()));
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    let next = queue.start_named(&[], "next");
    some_polls();
    assert!(!queue.runs("next"));
    let status = "active: old (0 min)\nactive: short (0 min)\nwaiting 1: next\n";
    assert_eq!(queue.status(), status);
    // It does not see the mark of a short job as a ticket.
    let files = fs::read_dir(queue.0.path()).unwrap();
    let names = files.map(|file| file.unwrap().file_name().into_string().unwrap());
    let tickets = names.filter(|name| name.starts_with("0-") || name.starts_with("1-"));
    assert_eq!(tickets.count(), 1);

    // The old job ends, and the next old job is before the new ones.
    fs::remove_file(queue.path("active")).unwrap();
    let ticket = format!("0-1000000000.000000-{pid}");
    let ticket_file = queue.locked(&ticket, "old 2\n");
    lock.unlock().unwrap();
    active.unlock().unwrap();
    some_polls();
    assert!(!queue.runs("next"));
    // A status can test the lock at this moment.
    until("the old job gets the lock", || lock.try_lock().is_ok());
    fs::remove_file(queue.path(&ticket)).unwrap();
    ticket_file.unlock().unwrap();
    some_polls();
    assert!(!queue.runs("next"));
    lock.unlock().unwrap();
    queue.until_file("next-runs");
    queue.finish("next", next);
    queue.finish("short", short);
}

#[test]
fn a_nested_exclusive_job_tells_that_it_is_not_alone() {
    let queue = Queue::new();
    let inner = env!("CARGO_BIN_EXE_hilera");
    let text = "hilera: \"inner\" is not exclusive, because it runs in a job without --exclusive\n";
    for (option, is_told) in [("--low", true), ("--exclusive", false)] {
        let out = queue.run(&[option, "outer", inner, "--exclusive", "inner", "true"]);
        assert_eq!(out.status.code(), Some(0));
        assert_eq!(stderr(&out).contains(text), is_told, "{}", stderr(&out));
    }
}

#[test]
fn a_short_job_waits_while_the_active_job_is_new() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let start = |value: &str| {
        let mut command = queue.command(&["--short", "a job", "true"]);
        command.env("HILERA_BESIDE", value).spawn().unwrap()
    };
    // The active job is new, so nobody knows yet how much it uses.
    let job = start("auto");
    until("it waits", || queue.status().contains("waiting 1: a job"));
    some_polls();
    assert!(queue.status().contains("waiting 1: a job"));
    queue.finish("long", long);
    assert_eq!(code(job), Some(0));
    let out = start("yes").wait_with_output().unwrap();
    assert!(stderr(&out).contains("ignores HILERA_BESIDE=yes"));
    assert_eq!(out.status.code(), Some(0));
}

/// Prints the numbers of cores that a job gets.
const PRINT_CORES: &str = "echo $HILERA_CORES ${CARGO_BUILD_JOBS-none}";

fn all_cores() -> usize {
    available_parallelism().unwrap().get()
}

/// The number for a job that is not exclusive and does not run beside another one.
fn main_cores() -> usize {
    all_cores() - all_cores() / 5
}

/// What `PRINT_CORES` prints for a job with this number of cores.
fn printed(cores: usize) -> String {
    if cores < all_cores() {
        format!("{cores} {cores}\n")
    } else {
        format!("{cores} none\n")
    }
}

/// What `PRINT_CORES` prints for a short job beside another one.
fn quarter() -> String {
    printed(all_cores().div_ceil(4))
}

fn stdout(out: &Output) -> String {
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn a_job_knows_how_many_cores_it_can_use() {
    let queue = Queue::new();
    let print = ["print", "sh", "-c", PRINT_CORES];
    for (options, cores) in [
        (&[][..], main_cores()),
        (&["--short"], main_cores()),
        (&["--low"], main_cores()),
        (&["--exclusive"], all_cores()),
    ] {
        let out = queue.run(&[options, &print].concat());
        assert_eq!(stdout(&out), printed(cores), "{options:?}");
    }

    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let out = queue.run(&[&["--short"], &print[..]].concat());
    assert_eq!(stdout(&out), quarter());

    // The next job in the main place gets its usual number, also while the short job still runs.
    let short = queue.start_named(&["--short"], "short");
    queue.until_file("short-runs");
    queue.finish("long", long);
    let out = queue.run(&print);
    assert_eq!(stdout(&out), printed(main_cores()));
    assert!(queue.status().contains("active: short"));
    queue.finish("short", short);
}

#[test]
fn the_cores_that_the_caller_set_stay() {
    let queue = Queue::new();
    let run = |name: &str, value: &str| {
        let mut command = queue.command(&["print", "sh", "-c", PRINT_CORES]);
        command.env(name, value).output().unwrap()
    };
    let out = run("CARGO_BUILD_JOBS", "77");
    assert_eq!(stdout(&out), format!("{} 77\n", main_cores()));
    assert_eq!(stdout(&run("HILERA_CORES", "077")), "77 77\n");
    assert_eq!(stdout(&run("HILERA_CORES", "")), printed(main_cores()));
    let out = run("HILERA_CORES", "0");
    assert_eq!(stdout(&out), printed(main_cores()));
    let text = "hilera: ignores HILERA_CORES=0. Use a number above 0\n";
    assert!(stderr(&out).starts_with(text), "{}", stderr(&out));

    // The user sees the message before the wait, and not only when the job starts.
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let mut command = queue.command(&["next", "true"]);
    let next = command.env("HILERA_CORES", "0").spawn().unwrap();
    until("it waits", || queue.status().contains("waiting 1: next"));
    some_polls();
    queue.finish("long", long);
    let out = next.wait_with_output().unwrap();
    let text = format!("{text}hilera: \"next\" waits. ");
    assert!(stderr(&out).starts_with(&text), "{}", stderr(&out));
}

#[test]
fn a_nested_job_keeps_the_cores_of_the_outer_job() {
    let queue = Queue::new();
    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let inner = env!("CARGO_BIN_EXE_hilera");
    let nested = [inner, "--exclusive", "inner", "sh", "-c", PRINT_CORES];
    let out = queue.run(&[&["--short", "outer"], &nested[..]].concat());
    assert_eq!(stdout(&out), quarter());
    queue.finish("long", long);
}

#[test]
fn cargo_uses_the_cores_of_the_job_without_a_change_of_the_command() {
    let queue = Queue::new();
    fs::create_dir(queue.path("src")).unwrap();
    fs::write(queue.path("src/lib.rs"), "").unwrap();
    let manifest = "[package]\nname = \"sample\"\nedition = \"2021\"\n[workspace]\n";
    fs::write(queue.path("Cargo.toml"), manifest).unwrap();
    // Cargo tells a build script its number of jobs.
    let script =
        r#"fn main() { std::fs::write("jobs", std::env::var("NUM_JOBS").unwrap()).unwrap() }"#;
    fs::write(queue.path("build.rs"), script).unwrap();
    let build = |option: &str, cores: Option<&str>| {
        let mut command = queue.command(&[option, "build", env!("CARGO"), "build"]);
        command.env("CARGO_TARGET_DIR", queue.path("target"));
        // The configuration file of the user can have a number of jobs too.
        command.env("CARGO_HOME", queue.path("cargo-home"));
        command.envs(cores.map(|cores| ("CARGO_BUILD_JOBS", cores)));
        let out = command.output().unwrap();
        assert_eq!(out.status.code(), Some(0), "{}", stderr(&out));
        let jobs = fs::read_to_string(queue.path("jobs")).unwrap();
        fs::remove_dir_all(queue.path("target")).unwrap();
        jobs
    };
    assert_eq!(build("--short", None), main_cores().to_string());
    // A job with all cores keeps the number of the project.
    fs::create_dir(queue.path(".cargo")).unwrap();
    fs::write(queue.path(".cargo/config.toml"), "[build]\njobs = 5\n").unwrap();
    assert_eq!(build("--exclusive", None), "5");
    fs::remove_dir_all(queue.path(".cargo")).unwrap();

    let long = queue.start_named(&[], "long");
    queue.until_file("long-runs");
    let quarter = all_cores().div_ceil(4).to_string();
    assert_eq!(build("--short", None), quarter);
    assert_eq!(build("--short", Some("7")), "7");
    queue.finish("long", long);
}
