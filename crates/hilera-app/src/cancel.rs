//! Cancels jobs. A job can need two minutes to end, so each cancel has its own thread. It continues
//! when the window closes.

use std::{collections::HashMap, io, thread, time::Duration};

use futures::channel::oneshot;
use gpui::{App, Context, Entity, Global, prelude::*};
use hilera_core::{
    Paths, Queue,
    dashboard::{JobView, Snapshot},
    reason,
};

use crate::live::Live;

/// How long a canceled job keeps its state. The window needs a moment to see that the job ended.
const SETTLE: Duration = Duration::from_secs(1);

/// The jobs that the user cancels now.
pub struct Cancels {
    paths: Paths,
    states: HashMap<Key, State>,
}

/// The process number and the name. The id of a job can change when the job starts, if the log does
/// not have that job.
type Key = (i32, String);

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// The job is active, so the app asks the user first.
    Asks,
    /// The job got the stop signal, or it gets it now.
    Stops,
    Failed(String),
}

enum Answer {
    IsActive,
    Ended,
}

struct Shared(Entity<Cancels>);
impl Global for Shared {}

impl Cancels {
    /// Call it one time, after the start of `Live`.
    pub fn start(paths: Paths, cx: &mut App) {
        let this = cx.new(|cx| {
            cx.observe(&Live::global(cx), |this: &mut Self, live, cx| {
                if let Some(snapshot) = &live.read(cx).snapshot {
                    this.forget_ended(snapshot);
                    cx.notify();
                }
            })
            .detach();
            Self {
                paths,
                states: HashMap::new(),
            }
        });
        cx.set_global(Shared(this));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }

    /// `None` if nobody cancels this job.
    pub fn state(&self, job: &JobView) -> Option<&State> {
        self.states.get(&key(job)?)
    }

    /// Stops a waiting job. If the job is active, also if it started just now, this only asks.
    pub fn request(&mut self, job: &JobView, cx: &mut Context<Self>) {
        if job.started.is_some() {
            self.set(job, State::Asks, cx);
        } else {
            self.stop(job, false, cx);
        }
    }

    /// Stops the job. The user knows that it can be active.
    pub fn confirm(&mut self, job: &JobView, cx: &mut Context<Self>) {
        self.stop(job, true, cx);
    }

    /// The user wants to keep the job, or read the error.
    pub fn dismiss(&mut self, job: &JobView, cx: &mut Context<Self>) {
        if self.state(job) != Some(&State::Stops) {
            self.remove(job, cx);
        }
    }

    fn stop(&mut self, job: &JobView, also_active: bool, cx: &mut Context<Self>) {
        // A second stop can cut off the clean-up of the job.
        if self.state(job) == Some(&State::Stops) {
            return;
        }
        self.set(job, State::Stops, cx);
        let (sender, answer) = oneshot::channel();
        let (paths, job) = (self.paths.clone(), job.clone());
        let target = job.clone();
        thread::spawn(move || {
            let _ = sender.send(cancel(paths, &target, also_active));
        });
        cx.spawn(async move |this, cx| {
            let answer = answer
                .await
                .unwrap_or_else(|_| Err(io::Error::other("the app has an error")));
            if matches!(answer, Ok(Answer::Ended)) {
                cx.background_executor().timer(SETTLE).await;
            }
            let _ = this.update(cx, |this, cx| {
                // The job is gone from the queue.
                if this.state(&job) != Some(&State::Stops) {
                    return;
                }
                match answer {
                    Ok(Answer::Ended) => this.remove(&job, cx),
                    Ok(Answer::IsActive) => this.set(&job, State::Asks, cx),
                    Err(error) => this.set(&job, State::Failed(reason(&error)), cx),
                }
            });
        })
        .detach();
    }

    fn set(&mut self, job: &JobView, state: State, cx: &mut Context<Self>) {
        if let Some(key) = key(job) {
            self.states.insert(key, state);
            cx.notify();
        }
    }

    fn remove(&mut self, job: &JobView, cx: &mut Context<Self>) {
        if let Some(key) = key(job) {
            self.states.remove(&key);
            cx.notify();
        }
    }

    /// A later job can get the process number of a job that ended.
    fn forget_ended(&mut self, snapshot: &Snapshot) {
        let active = snapshot.active.iter().map(|active| &active.job);
        let live: Vec<_> = active.chain(&snapshot.waiting).filter_map(key).collect();
        self.states.retain(|key, _| live.contains(key));
    }
}

fn key(job: &JobView) -> Option<Key> {
    Some((job.pid?, job.name.trim_end_matches('\n').to_string()))
}

/// Stops exactly this job and waits until it ended. It does nothing if the job ended before. It
/// stops an active job only if `also_active` is true.
fn cancel(paths: Paths, job: &JobView, also_active: bool) -> io::Result<Answer> {
    let queue = Queue::open(paths);
    let Some(entry) = queue.find(job)? else {
        return Ok(Answer::Ended);
    };
    if also_active {
        queue.cancel(&entry)?;
    } else if !queue.cancel_waiting(&entry)? {
        return Ok(Answer::IsActive);
    }
    Ok(Answer::Ended)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use gpui::{HeadlessAppContext, NoopTextSystem};
    use hilera_core::dashboard::{Active, JobType};
    use std::{
        fs::{self, File},
        io::Write,
        os::unix::process::ExitStatusExt,
        process::{Child, Command},
        sync::Arc,
        time::Instant,
    };

    /// A queue with one job. A "sleep" takes the place of its `hilera` process.
    struct Sample {
        dir: tempfile::TempDir,
        process: Option<Child>,
        job: JobView,
    }

    impl Sample {
        fn new() -> Self {
            let process = Command::new("sleep").arg("60").spawn().unwrap();
            let pid = process.id() as i32;
            let job = JobView {
                id: format!("0-1.0-{pid}"),
                pid: Some(pid),
                name: "a job".into(),
                low: false,
                exclusive: false,
                job_type: JobType::Other,
                folder: String::new(),
                command: String::new(),
                full_folder: String::new(),
                shell_command: String::new(),
                branch: None,
                thread: None,
                queued: 1.0,
                started: None,
                ended: None,
                expected: None,
            };
            Self {
                dir: tempfile::tempdir().unwrap(),
                process: Some(process),
                job,
            }
        }

        fn app(&self) -> HeadlessAppContext {
            let mut cx = HeadlessAppContext::new(Arc::new(NoopTextSystem::new()));
            let paths = Paths {
                dir: self.dir.path().into(),
                log: self.dir.path().join("events.jsonl"),
            };
            cx.update(|cx| {
                Live::set(Snapshot::default(), cx);
                Cancels::start(paths, cx);
            });
            cx
        }

        fn lock(&self, name: &str, text: &str) -> File {
            let mut file = File::create(self.dir.path().join(name)).unwrap();
            file.lock().unwrap();
            file.write_all(text.as_bytes()).unwrap();
            file
        }

        /// Ends the job when its process ends. The result is the signal that ended it.
        fn end(&mut self, lock: File) -> thread::JoinHandle<Option<i32>> {
            let mut process = self.process.take().unwrap();
            thread::spawn(move || {
                let status = process.wait().unwrap();
                lock.unlock().unwrap();
                status.signal()
            })
        }
    }

    impl Drop for Sample {
        fn drop(&mut self) {
            if let Some(process) = &mut self.process {
                let _ = process.kill();
                let _ = process.wait();
            }
        }
    }

    type Action = fn(&mut Cancels, &JobView, &mut Context<Cancels>);

    fn act(cx: &mut HeadlessAppContext, job: &JobView, action: Action) {
        cx.update(|cx| Cancels::global(cx).update(cx, |this, cx| action(this, job, cx)));
    }

    fn state(cx: &mut HeadlessAppContext, job: &JobView) -> Option<State> {
        cx.update(|cx| Cancels::global(cx).read(cx).state(job).cloned())
    }

    /// The state of the job after the thread gave its answer.
    fn answer(cx: &mut HeadlessAppContext, job: &JobView) -> Option<State> {
        let began = Instant::now();
        loop {
            cx.advance_clock(SETTLE);
            cx.run_until_parked();
            let state = state(cx, job);
            if state != Some(State::Stops) {
                return state;
            }
            assert!(began.elapsed().as_secs() < 20, "no answer");
            thread::sleep(Duration::from_millis(10));
        }
    }

    #[test]
    fn a_waiting_job_stops_at_once() {
        let mut sample = Sample::new();
        let job = sample.job.clone();
        let mut cx = sample.app();
        let ticket = sample.lock(&job.id, "a job\n");
        act(&mut cx, &job, Cancels::request);
        // The job did not end yet, and the app continues.
        assert_eq!(state(&mut cx, &job), Some(State::Stops));
        let end = sample.end(ticket);
        assert_eq!(answer(&mut cx, &job), None);
        assert_eq!(end.join().unwrap(), Some(15));
    }

    #[test]
    fn a_job_that_started_in_the_meantime_stops_only_after_the_answer() {
        let mut sample = Sample::new();
        let job = sample.job.clone();
        let mut cx = sample.app();
        let pid = job.pid.unwrap();
        let active = sample.lock("active", &format!("{pid}\t5.0\ta job"));
        act(&mut cx, &job, Cancels::request);
        assert_eq!(answer(&mut cx, &job), Some(State::Asks));
        let process = sample.process.as_mut().unwrap();
        assert!(process.try_wait().unwrap().is_none(), "it still runs");
        act(&mut cx, &job, Cancels::dismiss);
        assert_eq!(state(&mut cx, &job), None);

        // The window knows now that the job runs.
        let mut job = job;
        job.started = Some(5.0);
        act(&mut cx, &job, Cancels::request);
        assert_eq!(state(&mut cx, &job), Some(State::Asks));
        act(&mut cx, &job, Cancels::confirm);
        let end = sample.end(active);
        assert_eq!(answer(&mut cx, &job), None);
        assert_eq!(end.join().unwrap(), Some(15));
    }

    #[test]
    fn a_later_job_with_the_same_name_and_number_does_not_stop() {
        let mut sample = Sample::new();
        let mut job = sample.job.clone();
        job.started = Some(5.0);
        let mut cx = sample.app();
        act(&mut cx, &job, Cancels::request);
        let pid = job.pid.unwrap();
        let _later = sample.lock("active", &format!("{pid}\t6.0\ta job"));
        act(&mut cx, &job, Cancels::confirm);
        assert_eq!(answer(&mut cx, &job), None);
        let process = sample.process.as_mut().unwrap();
        assert!(process.try_wait().unwrap().is_none(), "it still runs");
    }

    #[test]
    fn an_error_stays_until_the_job_ends() {
        let mut sample = Sample::new();
        let job = sample.job.clone();
        let mut cx = sample.app();
        let dir = sample.dir.path().to_path_buf();
        sample.dir = tempfile::tempdir().unwrap();
        fs::write(&dir, "this is not a folder").unwrap();
        act(&mut cx, &job, Cancels::request);
        let failed = answer(&mut cx, &job);
        assert!(
            matches!(&failed, Some(State::Failed(error)) if error.starts_with("cannot read")),
            "{failed:?}"
        );
        fs::remove_file(dir).unwrap();

        let mut show = |active| {
            let snapshot = Snapshot {
                active,
                ..Snapshot::default()
            };
            cx.update(|cx| {
                Live::global(cx).update(cx, |live, cx| {
                    live.snapshot = Some(snapshot);
                    cx.notify();
                });
            });
            cx.run_until_parked();
            state(&mut cx, &job)
        };
        let active = Active {
            job: job.clone(),
            is_beside: false,
            is_short: false,
            has_queue: true,
            usage: None,
            steps: Vec::new(),
        };
        assert_eq!(show(vec![active]), failed);
        assert_eq!(show(Vec::new()), None);
    }
}
