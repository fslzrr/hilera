//! The facts of the queue, always up to date. A thread finds them, so that a slow disk or a slow
//! "ps" never stops the window.

use std::{
    path::Path,
    sync::mpsc::{self, Receiver, RecvTimeoutError, Sender},
    thread,
    time::{Duration, Instant},
};

use futures::{
    StreamExt,
    channel::mpsc::{UnboundedSender, unbounded},
};
use gpui::{App, Entity, Global, prelude::*};
use hilera_core::{
    Paths,
    dashboard::{Dashboard, Snapshot},
    reason,
};
use notify::{EventKind, RecommendedWatcher, RecursiveMode, Watcher};

/// How often the thread measures the load and looks for builds outside the queue.
const MEASURE: Duration = Duration::from_secs(5);
/// The start or the end of a job changes more than one file. The thread waits for all of them.
const SETTLE: Duration = Duration::from_millis(50);

/// The facts of the queue as a GPUI model. It exists also when no window is open.
pub struct Live {
    /// `None` until the first facts come.
    pub snapshot: Option<Snapshot>,
    /// Why the queue cannot be read now.
    pub error: Option<String>,
}

struct Shared(Entity<Live>);
impl Global for Shared {}

type Update = Result<Snapshot, String>;

impl Live {
    /// Starts the thread. Call it one time.
    pub fn start(paths: Paths, cx: &mut App) {
        let live = cx.new(|_| Self {
            snapshot: None,
            error: None,
        });
        cx.set_global(Shared(live.clone()));
        let (updates, mut received) = unbounded();
        thread::spawn(move || collect(paths, &updates));
        cx.spawn(async move |cx| {
            while let Some(update) = received.next().await {
                live.update(cx, |live, cx| {
                    match update {
                        Ok(snapshot) => {
                            live.snapshot = Some(snapshot);
                            live.error = None;
                        }
                        Err(error) => live.error = Some(error),
                    }
                    cx.notify();
                });
            }
        })
        .detach();
    }

    /// Uses these facts and starts no thread.
    #[cfg(test)]
    pub fn set(snapshot: Snapshot, cx: &mut App) {
        let live = cx.new(|_| Self {
            snapshot: Some(snapshot),
            error: None,
        });
        cx.set_global(Shared(live));
    }

    pub fn global(cx: &App) -> Entity<Self> {
        cx.global::<Shared>().0.clone()
    }
}

/// Sends the facts each time that they change, until nobody receives them.
fn collect(paths: Paths, updates: &UnboundedSender<Update>) {
    let (changed, changes) = mpsc::channel();
    let mut dashboard = Dashboard::new(paths.clone());
    // If the system cannot watch the files, the changes come with the next measurement.
    let _watcher = watch(&paths, changed.clone());
    let mut measured: Option<Instant> = None;
    loop {
        let jobs = dashboard.update_jobs();
        let has_failed = jobs.is_err();
        let update = match jobs {
            Ok(true) => Some(Ok(dashboard.snapshot().clone())),
            Ok(false) => None,
            Err(error) => Some(Err(reason(&error))),
        };
        if update.is_some_and(|update| updates.unbounded_send(update).is_err()) {
            return;
        }
        if measured.is_none_or(|at| at.elapsed() >= MEASURE) {
            measured = Some(Instant::now());
            dashboard.measure();
            let is_lost = !has_failed
                && updates
                    .unbounded_send(Ok(dashboard.snapshot().clone()))
                    .is_err();
            if is_lost {
                return;
            }
        }
        let rest = measured.map_or(MEASURE, |at| MEASURE.saturating_sub(at.elapsed()));
        wait(&changes, rest);
    }
}

/// Waits for a change of the files, but not longer than `limit`.
fn wait(changes: &Receiver<()>, limit: Duration) {
    match changes.recv_timeout(limit) {
        Ok(()) => {
            thread::sleep(SETTLE);
            while changes.try_recv().is_ok() {}
        }
        Err(RecvTimeoutError::Timeout) => {}
        Err(RecvTimeoutError::Disconnected) => thread::sleep(limit),
    }
}

/// Sends a message for each change in the folder of the queue and in the folder of the log.
fn watch(paths: &Paths, changed: Sender<()>) -> notify::Result<RecommendedWatcher> {
    let mut watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
        // On Linux, a read is an event too. This app reads the files, so it must ignore these.
        if !event.is_ok_and(|event| matches!(event.kind, EventKind::Access(_))) {
            let _ = changed.send(());
        }
    })?;
    let log = paths.log.parent().unwrap_or(Path::new("."));
    // One of the folders can be missing. The other one is still useful.
    let queue = watcher.watch(&paths.dir, RecursiveMode::NonRecursive);
    if log != paths.dir {
        let _ = watcher.watch(log, RecursiveMode::NonRecursive);
    }
    queue.map(|()| watcher)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs, sync::mpsc::TryRecvError};

    #[test]
    fn a_change_of_the_queue_or_the_log_comes_at_once() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path().canonicalize().unwrap();
        let paths = Paths {
            dir: dir.join("queue"),
            log: dir.join("events.jsonl"),
        };
        fs::create_dir(&paths.dir).unwrap();
        let (changed, changes) = mpsc::channel();
        let _watcher = watch(&paths, changed).unwrap();
        let limit = Duration::from_secs(20);
        let quiet = || {
            while changes.recv_timeout(Duration::from_millis(500)).is_ok() {}
        };
        quiet();
        fs::write(paths.dir.join("active"), "a").unwrap();
        changes.recv_timeout(limit).expect("the queue changed");
        quiet();
        fs::write(&paths.log, "a").unwrap();
        changes.recv_timeout(limit).expect("the log changed");
        quiet();
        fs::read(&paths.log).unwrap();
        fs::read_dir(&paths.dir).unwrap().count();
        thread::sleep(Duration::from_millis(500));
        assert_eq!(changes.try_recv(), Err(TryRecvError::Empty), "only a read");
    }

    #[test]
    fn the_thread_sends_the_facts_and_each_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        };
        let log = paths.log.clone();
        let (updates, mut received) = unbounded();
        let thread = thread::spawn(move || collect(paths, &updates));
        let mut next = || {
            futures::executor::block_on(received.next())
                .unwrap()
                .unwrap()
        };
        assert_eq!(next().loads.len(), 0);
        assert_eq!(next().loads.len(), 1);

        // No process has this number, so this job was killed.
        let now = hilera_core::now();
        let pid = i32::MAX;
        let event = format!(
            "{{\"event\": \"queued\", \"id\": \"1\", \"t\": {now}, \"pid\": {pid}, \"name\": \"a job\"}}\n"
        );
        fs::write(log, event).unwrap();
        let snapshot = next();
        assert_eq!(snapshot.finished[0].name, "a job");
        assert_eq!(
            snapshot.loads.len(),
            1,
            "it came before the next measurement"
        );

        drop(received);
        // The next measurement sees that nobody receives the facts.
        thread.join().unwrap();
    }
}
