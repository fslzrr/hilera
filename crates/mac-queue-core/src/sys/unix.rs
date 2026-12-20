use std::{
    fs::{File, Metadata, OpenOptions},
    io,
    os::unix::{
        fs::{MetadataExt, OpenOptionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    process::{Child, Command, ExitStatus},
    sync::Arc,
    thread,
};

use rustix::{
    io::{FdFlags, fcntl_setfd},
    process::{
        Pid, Signal, geteuid, kill_process_group, test_kill_process, test_kill_process_group,
    },
};
use signal_hook::{
    consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM},
    flag,
    iterator::Signals,
};

/// Calls `action` for each stop signal, on its own thread. From this call on, a stop signal does
/// not end this process.
pub fn on_stop(mut action: impl FnMut() + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || signals.forever().for_each(|_| action()));
    Ok(())
}

/// A job with all its child processes.
#[derive(Debug, Clone, Copy)]
pub struct Group(Pid);

impl Group {
    /// Asks each process of the job to stop.
    pub fn stop(self) {
        let _ = kill_process_group(self.0, Signal::TERM);
    }

    /// Ends each process of the job. A process cannot refuse this.
    pub fn kill(self) {
        let _ = kill_process_group(self.0, Signal::KILL);
    }

    pub fn is_alive(self) -> bool {
        test_kill_process_group(self.0).is_ok()
    }
}

/// Starts a command in its own group. The command and its child processes keep `lock` open, so the
/// lock stays until they all end or until this process unlocks it.
///
/// The group exists when this function returns. A stop after that reaches the whole job.
pub fn start(command: &mut Command, lock: &File) -> io::Result<(Child, Group)> {
    fcntl_setfd(lock, FdFlags::empty())?;
    // If the caller ignores CHLD, Linux throws the exit code of the command away. A handler
    // prevents that. The command itself gets the default again.
    flag::register(SIGCHLD, Arc::default())?;
    command.process_group(0);
    // SAFETY: the function does nothing. It makes the standard library use "execvp" in place of
    // "posix_spawnp". On Linux, only "execvp" runs a script without a "#!" line in the shell.
    unsafe { command.pre_exec(|| Ok(())) };
    let child = command.spawn()?;
    let group = Group(Pid::from_child(&child));
    Ok((child, group))
}

/// Runs the command in place of this process. It returns only if the command cannot start.
pub fn replace(command: &mut Command) -> io::Error {
    command.exec()
}

/// The exit code that a shell shows: 128 + signal if a signal ended the command.
pub fn exit_code(status: ExitStatus) -> u8 {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    code as u8
}

pub fn process_exists(pid: i32) -> bool {
    // PERM means that the process exists and belongs to another user.
    Pid::from_raw(pid).is_some_and(|pid| {
        matches!(
            test_kill_process(pid),
            Ok(()) | Err(rustix::io::Errno::PERM)
        )
    })
}

/// Makes a new file readable for its owner only.
pub fn only_for_owner(options: &mut OpenOptions) {
    options.mode(0o600);
}

/// The identity of a file. It stays the same if the file gets another name.
pub type FileId = (u64, u64);

pub fn file_id(metadata: &Metadata) -> FileId {
    (metadata.dev(), metadata.ino())
}

/// Tells if the file belongs to the user of this process.
pub fn is_own(metadata: &Metadata) -> bool {
    metadata.uid() == geteuid().as_raw()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::metadata;

    #[test]
    fn a_file_of_another_user_is_not_own() {
        let file = tempfile::NamedTempFile::new().unwrap();
        assert!(is_own(&file.as_file().metadata().unwrap()));
        // The main folder belongs to root.
        assert_eq!(is_own(&metadata("/").unwrap()), geteuid().is_root());
    }
}
