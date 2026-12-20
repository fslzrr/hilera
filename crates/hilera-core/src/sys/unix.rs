use std::{
    collections::BTreeSet,
    env,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    os::unix::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::{CommandExt, ExitStatusExt},
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

use crate::{reason, say};
use rustix::{
    fs::{Access, access},
    io::{Errno, FdFlags, fcntl_setfd},
    process::{
        Pid, Signal, geteuid, getpgrp, kill_process, kill_process_group, test_kill_process,
        test_kill_process_group,
    },
};
use signal_hook::{
    consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM},
    flag,
    iterator::Signals,
};

/// How long a search for child processes waits for "ps".
const PS_LIMIT: Duration = Duration::from_secs(5);

/// Calls `action` for each stop signal, on its own thread. From this call on, a stop signal does
/// not end this process.
pub fn on_stop(mut action: impl FnMut() + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || signals.forever().for_each(|_| action()));
    Ok(())
}

/// The process groups of a job. Groups that are gone can be missing. The first one is the group of
/// the command, until it is gone.
#[derive(Debug)]
pub struct Group {
    ids: Vec<Pid>,
    /// The user knows that the search for child processes failed.
    told: bool,
}

impl Group {
    /// Adds the child processes that moved to a process group of their own. It finds a process only
    /// while its parent runs. After that, the system does not tell whose child it was.
    pub fn find_children(&mut self) {
        if !self.is_alive() {
            return;
        }
        let table = match process_table() {
            Ok(table) => table,
            Err(error) => {
                // The stop still reaches the groups that are known.
                if !self.told {
                    say!(
                        "cannot run ps: {}. Child processes in other process groups can continue to run",
                        reason(&error)
                    );
                    self.told = true;
                }
                return;
            }
        };
        let known: Vec<_> = self.ids.iter().map(|group| group.as_raw_pid()).collect();
        let own = getpgrp().as_raw_pid();
        for group in groups_below(&table, &known) {
            // A stop must never reach the group of this process.
            if group > 1
                && group != own
                && let Some(group) = Pid::from_raw(group)
                && !self.ids.contains(&group)
            {
                self.ids.push(group);
            }
        }
    }

    /// Asks each process of the job to stop.
    pub fn stop(&self) {
        self.send(Signal::TERM);
        // A suspended process handles the stop only after it continues.
        self.send(Signal::CONT);
    }

    /// Ends each process of the job. A process cannot refuse this.
    pub fn kill(&self) {
        self.send(Signal::KILL);
    }

    /// Tells if a process of the job still runs. This forgets the groups that are gone, because the
    /// system can give their numbers to other processes.
    pub fn is_alive(&mut self) -> bool {
        self.ids
            .retain(|group| test_kill_process_group(*group).is_ok());
        !self.ids.is_empty()
    }

    fn send(&self, signal: Signal) {
        for group in &self.ids {
            let _ = kill_process_group(*group, signal);
        }
    }
}

/// The numbers of each process, its parent and its group, one process per line.
fn process_table() -> io::Result<String> {
    let mut ps = Command::new("ps")
        .args(["-A", "-o", "pid=", "-o", "ppid=", "-o", "pgid="])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // A second Control-C must not end the search.
        .process_group(0)
        .spawn()?;
    let group = Pid::from_child(&ps);
    let mut stdout = ps.stdout.take().expect("stdout is a pipe");
    let (sender, result) = mpsc::channel();
    thread::spawn(move || {
        let mut table = Vec::new();
        let read = stdout.read_to_end(&mut table);
        let _ = sender.send(read.map(|_| table));
    });
    // The stop of the job waits for this search, so a "ps" that hangs must not block it.
    let Ok(table) = result.recv_timeout(PS_LIMIT) else {
        let _ = kill_process_group(group, Signal::KILL);
        thread::spawn(move || ps.wait());
        let text = format!("no answer after {} s", PS_LIMIT.as_secs());
        return Err(io::Error::new(io::ErrorKind::TimedOut, text));
    };
    // The output is complete, so "ps" is at its end.
    let status = ps.wait()?;
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    Ok(String::from_utf8_lossy(&table?).into_owned())
}

/// The process groups of all child processes of the groups in `known`, also of the children of their
/// children. Each line of `table` has the numbers of a process, its parent and its group.
fn groups_below(table: &str, known: &[i32]) -> BTreeSet<i32> {
    let rows: Vec<[i32; 3]> = table
        .lines()
        .filter_map(|line| {
            let numbers: Option<Vec<i32>> =
                line.split_whitespace().map(|n| n.parse().ok()).collect();
            numbers?.try_into().ok()
        })
        .collect();
    let mut groups = BTreeSet::new();
    let mut open: Vec<i32> = rows
        .iter()
        .filter(|row| known.contains(&row[2]))
        .map(|row| row[0])
        .collect();
    let mut seen: BTreeSet<i32> = open.iter().copied().collect();
    while let Some(parent) = open.pop() {
        for [pid, _, group] in rows.iter().filter(|row| row[1] == parent) {
            if seen.insert(*pid) {
                groups.insert(*group);
                open.push(*pid);
            }
        }
    }
    groups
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
    let group = Group {
        ids: vec![Pid::from_child(&child)],
        told: false,
    };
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
    let Some(pid) = Pid::from_raw(pid) else {
        return Ok(());
    };
    // A suspended process, for example after Control-Z, handles the stop only after it continues.
    for signal in [Signal::TERM, Signal::CONT] {
        match kill_process(pid, signal) {
            Err(error) if error != Errno::SRCH => return Err(error.into()),
            _ => {}
        }
    }
    Ok(())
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

    #[test]
    fn groups_below_follows_children_of_children() {
        let table = "    1     0     1\n   10     1    10\n   11    10    10\n\
                        12    11    12\n   13    12    12\n   20     1    20\n";
        assert_eq!(groups_below(table, &[10]), BTreeSet::from([12]));
        // The process 10 is gone, but its group still has the process 11.
        let rest = table.split_once("\n   11").unwrap().1;
        let rest = format!("   11{}", rest.replace("    10    10", "     1    10"));
        assert_eq!(groups_below(&rest, &[10]), BTreeSet::from([12]));
        assert_eq!(groups_below(table, &[20]), BTreeSet::new());
        assert_eq!(groups_below("no table", &[10]), BTreeSet::new());
    }
}
