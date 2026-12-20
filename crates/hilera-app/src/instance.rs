//! Each queue has one app at most. The files for this are in the folder of the queue:
//!
//! - `app-lock` is held while an app runs. It is the first thing that an app takes.
//! - `app` has the number of the app process, which holds a file lock on it. It appears when the
//!   window is open. Without a lock, the number is old, and it can belong to another process.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use hilera_core::{reason, sys};

/// How long a second start waits for an app that does not have a window yet.
const START: Duration = Duration::from_secs(20);

/// The right to be the app of a queue. It ends with the process or when this value is dropped.
pub struct Instance {
    dir: PathBuf,
    _lock: File,
    /// The locked file `app`.
    number: Option<File>,
}

impl Instance {
    /// Returns `None` if the app of this queue already runs. That app then shows its window.
    pub fn claim(dir: &Path) -> Result<Option<Self>, String> {
        let failed =
            |error: io::Error| format!("cannot write to {}: {}", dir.display(), reason(&error));
        let lock = OpenOptions::new()
            .append(true)
            .create(true)
            .open(dir.join("app-lock"))
            .map_err(failed)?;
        let start = Instant::now();
        loop {
            match lock.try_lock() {
                Ok(()) => {
                    return Ok(Some(Self {
                        dir: dir.into(),
                        _lock: lock,
                        number: None,
                    }));
                }
                Err(TryLockError::WouldBlock) => {}
                Err(TryLockError::Error(error)) => return Err(failed(error)),
            }
            // The other app can be at its start or at its end. Then this tries again.
            if let Some(pid) = running(dir) {
                return match sys::wake(pid) {
                    Ok(()) => Ok(None),
                    Err(error) => Err(format!(
                        "the app already runs (process {pid}), but it cannot get a message: {}",
                        reason(&error)
                    )),
                };
            }
            if start.elapsed() > START {
                return Err("the app already runs, but it has no window yet. Try again".into());
            }
            thread::sleep(Duration::from_millis(50));
        }
    }

    /// Lets other starts find this app. From this call on, `sys::on_wake` must be active.
    pub fn announce(&mut self) -> io::Result<()> {
        if self.number.is_some() {
            return Ok(());
        }
        let pid = process::id();
        // The file gets its real name after the lock, so a locked file always has the right number.
        let draft = self.dir.join(format!("app-{pid}"));
        let mut file = File::create(&draft)?;
        file.lock()?;
        write!(file, "{pid}")?;
        fs::rename(draft, self.dir.join("app"))?;
        self.number = Some(file);
        Ok(())
    }
}

/// The process number of the app that has its window.
fn running(dir: &Path) -> Option<i32> {
    let file = File::open(dir.join("app")).ok()?;
    if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    io::read_to_string(file).ok()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_second_start_wakes_the_first_app() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // An old file with the number of another process. A message would end that process.
        fs::write(dir.join("app"), "1").unwrap();
        let (sender, woken) = mpsc::channel();
        sys::on_wake(move || sender.send(()).unwrap()).unwrap();

        let mut first = Instance::claim(dir).unwrap().expect("no app runs");
        assert_eq!(running(dir), None);
        let second = {
            let dir = dir.to_path_buf();
            thread::spawn(move || Instance::claim(&dir).map(|instance| instance.is_none()))
        };
        thread::sleep(Duration::from_millis(200));
        assert!(!second.is_finished(), "it waits for the window");
        first.announce().unwrap();
        assert_eq!(second.join().unwrap(), Ok(true));
        woken.recv_timeout(Duration::from_secs(20)).unwrap();

        drop(first);
        assert_eq!(running(dir), None);
        assert!(Instance::claim(dir).unwrap().is_some(), "the app is gone");
    }

    #[test]
    fn a_folder_that_cannot_be_used_gives_an_error() {
        let error = Instance::claim(Path::new("/no/folder")).err().unwrap();
        assert_eq!(
            error,
            "cannot write to /no/folder: No such file or directory"
        );
    }
}
