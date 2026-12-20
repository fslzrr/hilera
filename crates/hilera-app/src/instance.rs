//! Each queue has one app at most. The files for this are in the folder of the queue:
//!
//! - `app-lock` is held while an app runs. It is the first thing that an app takes.
//! - `app` has the number of the app process, which holds a file lock on it. It appears when the
//!   window is open. Without a lock, the number is old, and it can belong to another process. Each
//!   time that the app shows its window again, it adds a line end. This is the answer to a second
//!   start.

use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::{self, Write},
    path::{Path, PathBuf},
    process, thread,
    time::{Duration, Instant},
};

use hilera_core::{reason, sys};

/// How long a second start waits until the app that runs shows its window. `hilera dashboard` waits
/// a little longer, so it can show the error.
const ANSWER: Duration = Duration::from_secs(55);

/// The right to be the app of a queue. It ends with the process or when this value is dropped.
pub struct Instance {
    dir: PathBuf,
    _lock: File,
    /// The locked file `app`.
    number: Option<File>,
}

impl Instance {
    /// Returns `None` if the app of this queue already runs and showed its window.
    pub fn claim(dir: &Path) -> Result<Option<Self>, String> {
        Self::claim_in(dir, ANSWER)
    }

    fn claim_in(dir: &Path, limit: Duration) -> Result<Option<Self>, String> {
        let path = dir.join("app-lock");
        let failed =
            |error: io::Error| format!("cannot open {}: {}", path.display(), reason(&error));
        let mut options = OpenOptions::new();
        let lock = match options.append(true).create(true).open(&path) {
            // The file can belong to root, after "sudo". A lock does not need to write.
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => File::open(&path),
            result => result,
        }
        .map_err(failed)?;
        let start = Instant::now();
        // The text of the file `app` when this process sent its message.
        let mut asked: Option<String> = None;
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
            if let Some(text) = running(dir) {
                match &asked {
                    None => {
                        wake(&text)?;
                        asked = Some(text);
                    }
                    Some(old) if *old != text => return Ok(None),
                    Some(_) => {}
                }
            }
            if start.elapsed() > limit {
                let process = asked.map(|text| format!(" (process {})", text.trim()));
                return Err(format!(
                    "the app already runs{}, but it does not show its window",
                    process.unwrap_or_default()
                ));
            }
            thread::sleep(Duration::from_millis(20));
        }
    }

    /// Tells other starts that the window is visible. From the first call on, `sys::on_wake` must
    /// be active.
    pub fn announce(&mut self) -> io::Result<()> {
        if let Some(file) = &mut self.number {
            return file.write_all(b"\n");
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

/// The text of the file `app`, if the app that wrote it still runs.
fn running(dir: &Path) -> Option<String> {
    let file = File::open(dir.join("app")).ok()?;
    if !matches!(file.try_lock_shared(), Err(TryLockError::WouldBlock)) {
        return None;
    }
    io::read_to_string(file).ok()
}

fn wake(text: &str) -> Result<(), String> {
    let pid = text.trim();
    let woken = match pid.parse() {
        Ok(pid) => sys::wake(pid),
        Err(_) => Err(io::Error::other("its number is wrong")),
    };
    woken.map_err(|error| {
        let reason = reason(&error);
        format!("the app already runs (process {pid}), but it cannot get a message: {reason}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn a_second_start_waits_until_the_first_app_shows_its_window() {
        let dir = tempfile::tempdir().unwrap();
        let dir = dir.path();
        // An old file with the number of another process. A message would end that process.
        fs::write(dir.join("app"), "1").unwrap();
        let (sender, woken) = mpsc::channel();
        sys::on_wake(move || sender.send(()).unwrap()).unwrap();
        let start = || {
            let dir = dir.to_path_buf();
            thread::spawn(move || Instance::claim(&dir).map(|instance| instance.is_some()))
        };
        let limit = Duration::from_secs(20);
        let moment = Duration::from_millis(200);

        let mut first = Instance::claim(dir).unwrap().expect("no app runs");
        let second = start();
        thread::sleep(moment);
        assert!(!second.is_finished(), "the window is not open");
        first.announce().unwrap();
        woken.recv_timeout(limit).unwrap();
        thread::sleep(moment);
        assert!(!second.is_finished(), "the app did not answer");
        first.announce().unwrap();
        assert_eq!(second.join().unwrap(), Ok(false));

        // The user needs the number to end an app that does not answer.
        let error = Instance::claim_in(dir, Duration::ZERO).err().unwrap();
        let number = format!("(process {})", process::id());
        assert!(error.contains(&number), "{error}");
        woken.recv_timeout(limit).unwrap();

        // An app that gets the message and then ends gives no answer.
        let third = start();
        woken.recv_timeout(limit).unwrap();
        drop(first);
        assert_eq!(third.join().unwrap(), Ok(true), "it is the new app");
    }

    #[test]
    fn an_app_that_does_not_answer_gives_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let _app = Instance::claim(dir.path()).unwrap();
        let error = Instance::claim_in(dir.path(), Duration::ZERO).err();
        let text = "the app already runs, but it does not show its window";
        assert_eq!(error.as_deref(), Some(text));
    }

    #[test]
    fn a_lock_file_that_cannot_be_written_still_works() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("app-lock");
        File::create(&path).unwrap();
        let mut permissions = path.metadata().unwrap().permissions();
        permissions.set_readonly(true);
        fs::set_permissions(&path, permissions).unwrap();
        assert!(Instance::claim(dir.path()).unwrap().is_some());
    }

    #[test]
    fn a_folder_that_cannot_be_used_gives_an_error() {
        let error = Instance::claim(Path::new("/no/folder")).err().unwrap();
        let text = "cannot open /no/folder/app-lock: No such file or directory";
        assert_eq!(error, text);
    }
}
