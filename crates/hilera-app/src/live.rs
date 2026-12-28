//! The facts of the queue, always up to date. A thread finds them, so that a slow disk or a slow
//! "lsof" never stops the window.

use std::{
    fs,
    os::unix::fs::MetadataExt,
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, Sender},
    },
    thread,
    time::{Duration, Instant, SystemTime},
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

/// How often the thread measures the computer and looks for heavy work outside the queue.
const MEASURE: Duration = Duration::from_secs(5);
/// The same while the window is closed and the queue is empty. It must stay below the time that is a
/// gap in the chart of the CPU use.
const MEASURE_IDLE: Duration = Duration::from_secs(15);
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

/// Tells the thread if the window is open.
struct WindowState {
    is_open: Arc<AtomicBool>,
    changed: Sender<()>,
}
impl Global for WindowState {}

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
        let (changed, changes) = mpsc::channel();
        let is_open = Arc::new(AtomicBool::new(false));
        cx.set_global(WindowState {
            is_open: is_open.clone(),
            changed: changed.clone(),
        });
        let watch = Watch::new(paths.clone(), changed);
        thread::spawn(move || collect(paths, watch, &changes, &is_open, &updates));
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

    /// Call this when the window opens or closes. When it opens, the thread measures at once if the
    /// last measurement is old.
    pub fn set_window_open(is_open: bool, cx: &App) {
        // Some tests have no thread.
        if let Some(state) = cx.try_global::<WindowState>() {
            state.is_open.store(is_open, Ordering::Relaxed);
            let _ = state.changed.send(());
        }
    }

    /// Gives the state of the window that the thread would see.
    #[cfg(test)]
    pub fn window_state(cx: &mut App) -> Arc<AtomicBool> {
        let is_open = Arc::new(AtomicBool::new(false));
        cx.set_global(WindowState {
            is_open: is_open.clone(),
            changed: mpsc::channel().0,
        });
        is_open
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

/// Sends the facts each time that they change, until nobody receives them. `changes` has a message
/// for each change that `watch` sees, and for each change of `is_open`, the state of the window.
fn collect(
    paths: Paths,
    mut watch: Watch,
    changes: &Receiver<()>,
    is_open: &AtomicBool,
    updates: &UnboundedSender<Update>,
) {
    let mut dashboard = Dashboard::new(paths);
    let mut measured: Option<Instant> = None;
    loop {
        // If the system cannot watch the files, the changes come with the next measurement.
        if measured.is_none_or(|at| at.elapsed() >= MEASURE) {
            watch.renew();
        }
        let jobs = dashboard.update_jobs();
        // This comes after the update, because a new job needs a measurement soon.
        let is_idle = !is_open.load(Ordering::Relaxed)
            && watch.is_complete()
            && dashboard.snapshot().active.is_empty()
            && dashboard.snapshot().waiting.is_empty();
        let pause = if is_idle { MEASURE_IDLE } else { MEASURE };
        let must_measure = measured.is_none_or(|at| at.elapsed() >= pause);
        let has_failed = jobs.is_err();
        let update = match jobs {
            Ok(true) => Some(Ok(dashboard.snapshot().clone())),
            Ok(false) => None,
            Err(error) => Some(Err(reason(&error))),
        };
        if update.is_some_and(|update| updates.unbounded_send(update).is_err()) {
            return;
        }
        if must_measure {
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
        let rest = measured.map_or(pause, |at| pause.saturating_sub(at.elapsed()));
        wait(changes, rest);
    }
}

/// Waits for a change of the files or of the window, but not longer than `limit`.
fn wait(changes: &Receiver<()>, limit: Duration) {
    if changes.recv_timeout(limit).is_ok() {
        thread::sleep(SETTLE);
        while changes.try_recv().is_ok() {}
    }
}

/// Sends a message for each change in the folder of the queue and in the folder of the log.
struct Watch {
    paths: Paths,
    changed: Sender<()>,
    watcher: Option<RecommendedWatcher>,
    /// The folders that `watcher` watches.
    folders: [Option<Folder>; 2],
}

/// The numbers of a folder and the time when it was made. If somebody deletes a folder and makes it
/// again, the new one can have the same numbers.
type Folder = (u64, u64, Option<SystemTime>);

impl Watch {
    fn new(paths: Paths, changed: Sender<()>) -> Self {
        Self {
            paths,
            changed,
            watcher: None,
            folders: [None; 2],
        }
    }

    /// Tells if this sees each change of the files.
    fn is_complete(&self) -> bool {
        // Somebody can delete a folder and make it again since the last call of `renew`.
        self.watcher.is_some()
            && self.folders.iter().all(Option::is_some)
            && self.folders == self.places().map(folder)
    }

    /// The folder of the queue and the folder of the log.
    fn places(&self) -> [&Path; 2] {
        let log = self.paths.log.parent().unwrap_or(Path::new("."));
        [self.paths.dir.as_path(), log]
    }

    /// Starts to watch the folders. It does nothing if it watches them already. After somebody
    /// deleted a folder, the system does not watch the new folder with the same name.
    fn renew(&mut self) {
        let paths = self.places().map(Path::to_path_buf);
        let mut folders = paths.each_ref().map(|path| folder(path));
        if self.watcher.is_some() && self.folders == folders {
            return;
        }
        let changed = self.changed.clone();
        let watcher = notify::recommended_watcher(move |event: notify::Result<notify::Event>| {
            // On Linux, a read is an event too. This app reads the files, so it must ignore these.
            if !event.is_ok_and(|event| matches!(event.kind, EventKind::Access(_))) {
                let _ = changed.send(());
            }
        });
        self.watcher = watcher.ok();
        let Some(watcher) = &mut self.watcher else {
            return;
        };
        // One of the folders can be missing. The other one is still useful.
        for (n, path) in paths.iter().enumerate() {
            let is_second_name = n == 1 && paths[0] == paths[1];
            if !is_second_name && watcher.watch(path, RecursiveMode::NonRecursive).is_err() {
                // The next call tries it again if the folder exists.
                folders[n] = None;
            }
        }
        self.folders = folders;
    }
}

fn folder(path: &Path) -> Option<Folder> {
    let data = fs::metadata(path).ok()?;
    Some((data.dev(), data.ino(), data.created().ok()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc::TryRecvError;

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
        let mut watch = Watch::new(paths.clone(), changed);
        watch.renew();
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

        assert!(watch.is_complete());
        fs::remove_dir_all(&paths.dir).unwrap();
        fs::create_dir(&paths.dir).unwrap();
        assert!(!watch.is_complete(), "it does not watch the new folder");
        fs::remove_dir(&paths.dir).unwrap();
        watch.renew();
        quiet();
        fs::write(&paths.log, "b").unwrap();
        changes
            .recv_timeout(limit)
            .expect("the log changed while the queue folder was missing");
        fs::create_dir(&paths.dir).unwrap();
        watch.renew();
        quiet();
        fs::write(paths.dir.join("active"), "b").unwrap();
        changes.recv_timeout(limit).expect("the new folder changed");
    }

    #[test]
    fn the_thread_sends_the_facts_and_each_change() {
        let dir = tempfile::tempdir().unwrap();
        let paths = Paths {
            dir: dir.path().into(),
            log: dir.path().join("events.jsonl"),
        };
        let log = paths.log.clone();
        let queue = paths.dir.clone();
        let (updates, mut received) = unbounded();
        let (changed, changes) = mpsc::channel();
        let is_open = Arc::new(AtomicBool::new(true));
        let watch = Watch::new(paths.clone(), changed.clone());
        let is_open_too = is_open.clone();
        let thread = thread::spawn(move || collect(paths, watch, &changes, &is_open_too, &updates));
        let mut next = || {
            futures::executor::block_on(received.next())
                .unwrap()
                .unwrap()
        };
        assert_eq!(next().computer.len(), 0);
        assert_eq!(next().computer.len(), 1);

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
            snapshot.computer.len(),
            1,
            "it came before the next measurement"
        );

        // With a closed window and an empty queue, the next measurement comes later.
        assert_eq!(next().computer.len(), 2);
        is_open.store(false, Ordering::Relaxed);
        changed.send(()).unwrap();
        let closed = Instant::now();
        while closed.elapsed() < MEASURE + Duration::from_secs(2) {
            // A late event of the files can send the same facts again.
            if let Ok(update) = received.try_recv() {
                assert_eq!(update.unwrap().computer.len(), 2);
            }
            thread::sleep(Duration::from_millis(100));
        }
        // When the window opens, it does not wait for the rest of this time.
        is_open.store(true, Ordering::Relaxed);
        changed.send(()).unwrap();
        let opened = Instant::now();
        while futures::executor::block_on(received.next())
            .unwrap()
            .unwrap()
            .computer
            .len()
            < 3
        {}
        assert!(opened.elapsed() < MEASURE, "{:?}", opened.elapsed());

        // A job also ends the longer time of a closed window. As in the queue, the ticket has a lock.
        is_open.store(false, Ordering::Relaxed);
        let ticket = queue.join(format!("0-{now:017.6}-{}", std::process::id()));
        let ticket = fs::File::create(ticket).unwrap();
        ticket.lock().unwrap();
        changed.send(()).unwrap();
        let came = Instant::now();
        let measured = std::iter::repeat_with(|| {
            futures::executor::block_on(received.next())
                .unwrap()
                .unwrap()
        })
        .find(|snapshot| snapshot.computer.len() == 4)
        .unwrap();
        assert_eq!(measured.waiting.len(), 1);
        let time = came.elapsed();
        assert!(time < MEASURE + Duration::from_secs(5), "{time:?}");

        drop(received);
        // The next measurement sees that nobody receives the facts.
        thread.join().unwrap();
    }
}
