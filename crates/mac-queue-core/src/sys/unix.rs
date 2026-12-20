use std::{
    env,
    ffi::OsStr,
    fs::{self, File, OpenOptions},
    io,
    os::unix::{
        ffi::OsStrExt,
        fs::OpenOptionsExt,
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus},
    sync::Arc,
    thread,
};

use rustix::{
    fs::{Access, access},
    io::{Errno, FdFlags, fcntl_setfd},
    process::{
        Pid, Signal, kill_process, kill_process_group, test_kill_process, test_kill_process_group,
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

/// Makes sure that a command exists and that this user can run it. It looks in the same places as
/// the system: in `PATH`, or only at the given path if the name contains a "/".
pub fn can_run(program: &OsStr) -> io::Result<()> {
    if program.is_empty() {
        return Err(Errno::NOENT.into());
    }
    if program.as_bytes().contains(&b'/') {
        return can_run_file(Path::new(program));
    }
    let path = env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into());
    let mut result = Err(Errno::NOENT.into());
    // An empty entry is the current folder. The empty path joins to the plain name, which is right.
    for dir in env::split_paths(&path) {
        match can_run_file(&dir.join(program)) {
            Ok(()) => return Ok(()),
            // The file exists, so this error says more than "No such file".
            Err(error) if error.kind() == io::ErrorKind::PermissionDenied => result = Err(error),
            Err(_) => {}
        }
    }
    result
}

fn can_run_file(path: &Path) -> io::Result<()> {
    // A folder also has the permission to "run", but it is not a command.
    if !fs::metadata(path)?.is_file() {
        return Err(Errno::ACCESS.into());
    }
    Ok(access(path, Access::EXEC_OK)?)
}

/// Asks one process to stop. It is not an error if the process is already gone.
pub fn stop(pid: i32) -> io::Result<()> {
    match Pid::from_raw(pid).map(|pid| kill_process(pid, Signal::TERM)) {
        Some(Err(error)) if error != Errno::SRCH => Err(error.into()),
        _ => Ok(()),
    }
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
    Pid::from_raw(pid)
        .is_some_and(|pid| matches!(test_kill_process(pid), Ok(()) | Err(Errno::PERM)))
}

/// Makes a new file readable for its owner only.
pub fn only_for_owner(options: &mut OpenOptions) {
    options.mode(0o600);
}
