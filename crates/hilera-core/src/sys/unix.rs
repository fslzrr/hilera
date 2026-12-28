mod computer;
mod tasks;

use std::{
    collections::BTreeSet,
    env,
    ffi::OsStr,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read, Write},
    os::{
        fd::BorrowedFd,
        unix::{
            ffi::OsStrExt,
            fs::{MetadataExt, OpenOptionsExt},
            process::{CommandExt, ExitStatusExt},
        },
    },
    path::Path,
    process::{Child, Command, ExitStatus, Stdio},
    sync::{Arc, mpsc},
    thread,
    time::Duration,
};

pub use computer::computer;
pub use tasks::{Task, TaskUse, arguments, largest_child, task_use, tasks};

use crate::{reason, say};
use rustix::{
    fs::{Access, access},
    io::{Errno, FdFlags, fcntl_setfd},
    process::{
        Pid, Signal, geteuid, getpgrp, kill_process, kill_process_group, setsid, test_kill_process,
        test_kill_process_group,
    },
    stdio::{dup2_stderr, dup2_stdout},
};
use signal_hook::{
    consts::{SIGCHLD, SIGHUP, SIGINT, SIGTERM, SIGUSR1},
    flag,
    iterator::Signals,
};

/// How long `output` waits for a command.
const OUTPUT_LIMIT: Duration = Duration::from_secs(5);

/// Calls `action` for each stop signal, on its own thread. From this call on, a stop signal does
/// not end this process.
pub fn on_stop(mut action: impl FnMut() + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGINT, SIGTERM, SIGHUP])?;
    thread::spawn(move || signals.forever().for_each(|_| action()));
    Ok(())
}

/// Calls `action` on its own thread each time that another process calls `wake` for this process.
pub fn on_wake(mut action: impl FnMut() + Send + 'static) -> io::Result<()> {
    let mut signals = Signals::new([SIGUSR1])?;
    thread::spawn(move || signals.forever().for_each(|_| action()));
    Ok(())
}

/// Sends a message to a process. A process that did not call `on_wake` ends. It is not an error if
/// the process is already gone.
pub fn wake(pid: i32) -> io::Result<()> {
    match Pid::from_raw(pid).map(|pid| kill_process(pid, Signal::USR1)) {
        Some(Err(error)) if error != Errno::SRCH => Err(error.into()),
        _ => Ok(()),
    }
}

/// Starts a command that continues to run after this process, its terminal and its caller end. It
/// returns when the command calls `is_ready` or ends. The error has the messages of the command.
pub fn start_in_background(command: &mut Command, limit: Duration) -> Result<(), String> {
    let failed = |error: io::Error| format!("cannot start the app: {}", reason(&error));
    // The caller can wait for the end of its own pipes, and the queue waits for the end of its
    // lock. So the command must not inherit any of these files.
    close_inherited_files_on_start();
    // As in `start`: without this, a caller that ignores CHLD hides the exit code.
    flag::register(SIGCHLD, Arc::default()).map_err(failed)?;
    command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: the function only makes system calls that are allowed here. It does not allocate.
    unsafe {
        command.pre_exec(|| {
            // Signals that the caller blocks would stay blocked as long as the command runs.
            let mut none = std::mem::zeroed();
            libc::sigemptyset(&mut none);
            libc::sigprocmask(libc::SIG_SETMASK, &none, std::ptr::null_mut());
            setsid()?;
            Ok(())
        })
    };
    let mut child = command.spawn().map_err(failed)?;
    let mut stdout = child.stdout.take().expect("stdout is a pipe");
    let (sender, answer) = mpsc::channel();
    thread::spawn(move || sender.send(stdout.read(&mut [0]).unwrap_or(0)));
    match answer.recv_timeout(limit) {
        Ok(0) => {}
        Ok(_) => return Ok(()),
        Err(_) => {
            let _ = child.kill();
            let _ = child.wait();
            let limit = limit.as_secs();
            return Err(format!("the app did not open a window in {limit} seconds"));
        }
    }
    // The command closed its output without an answer, so it is at its end.
    let output = child.wait_with_output().map_err(failed)?;
    if output.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&output.stderr);
    let text = text.trim().trim_start_matches("hilera: ");
    Err(match text {
        "" => format!("the app stopped at its start: {}", output.status),
        text => text.into(),
    })
}

/// Ends the wait of `start_in_background` in the parent process. From this call on, the output of
/// this process goes nowhere, because nobody reads it.
pub fn is_ready() -> io::Result<()> {
    let null = OpenOptions::new().write(true).open("/dev/null")?;
    dup2_stderr(&null)?;
    io::stdout().write_all(b"\n")?;
    io::stdout().flush()?;
    Ok(dup2_stdout(&null)?)
}

fn close_inherited_files_on_start() {
    let files = fs::read_dir("/dev/fd").into_iter().flatten().flatten();
    for file in files.filter_map(|file| file.file_name().to_str()?.parse().ok()) {
        if file > 2 {
            // SAFETY: this only changes a flag, and a file that is closed now gives an error.
            let file = unsafe { BorrowedFd::borrow_raw(file) };
            let _ = fcntl_setfd(file, FdFlags::CLOEXEC);
        }
    }
}

/// The process groups of a job. Groups that are gone can be missing. The first one is the group of
/// the command, until it is gone.
#[derive(Debug)]
pub struct Group {
    ids: Vec<Pid>,
    /// The group of the command.
    command: Pid,
    /// The last error of the system for the group of the command. It is also the reason why the
    /// group is missing in `ids`.
    lost: Option<Errno>,
    /// The command ended.
    ended: bool,
    /// `kill` was called.
    killed: bool,
    /// The user knows that the search for child processes failed.
    told: bool,
    system: System,
}

/// The answer of the system to a signal.
pub(crate) type Answer = Result<(), Errno>;

/// The parts of the system that a group uses. Tests replace them, for example to get errors.
#[derive(Debug, Clone, Copy)]
pub(crate) struct System {
    /// Sends a signal to a process group, or only tests the group with `None`.
    pub signal_group: fn(Pid, Option<Signal>) -> Answer,
    /// Tests if signals can reach one process.
    pub test_process: fn(Pid) -> Answer,
    pub process_table: fn() -> io::Result<String>,
}

impl System {
    pub const REAL: Self = Self {
        signal_group,
        test_process: test_kill_process,
        process_table,
    };
}

pub(crate) fn signal_group(group: Pid, signal: Option<Signal>) -> Answer {
    match signal {
        Some(signal) => kill_process_group(group, signal),
        None => test_kill_process_group(group),
    }
}

impl Group {
    /// Adds the child processes that moved to a process group of their own. It finds a process only
    /// while its parent runs. After that, the system does not tell whose child it was.
    pub fn find_children(&mut self) {
        if !self.is_alive() {
            return;
        }
        let table = match (self.system.process_table)() {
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
    pub fn stop(&mut self) {
        // "ps" can be slow, so groups can be gone since the last test. Their numbers can belong to
        // other processes soon.
        self.is_alive();
        self.send(Signal::TERM);
        // A suspended process handles the stop only after it continues.
        self.send(Signal::CONT);
    }

    /// Ends each process of the job. A process cannot refuse this, but the system can. The result
    /// is false if the system refused it for the command.
    pub fn kill(&mut self) -> bool {
        // As in `stop`.
        self.is_alive();
        self.killed = true;
        // This test comes first, because the command can change its user at any moment. If it
        // accepts signals only after the test, the only effect is one more attempt.
        let refused = self.command_refused();
        self.send(Signal::KILL) && !refused
    }

    /// Tells if a process of the job still runs. This forgets the groups that are gone, because the
    /// system can give their numbers to other processes.
    ///
    /// Until the command ends, this keeps its own group after `EPERM`. The group can belong to
    /// another user, for example because the command became root, and signals can reach it again
    /// later. On macOS, a group without a running process can also give `EPERM`.
    ///
    /// The system does not give the number of the group to another group before the command is
    /// reaped. `command_ended` comes soon after that, or a few seconds later if "ps" is slow.
    pub fn is_alive(&mut self) -> bool {
        let (command, ended, system) = (self.command, self.ended, self.system.signal_group);
        let mut lost = self.lost;
        self.ids.retain(|group| {
            let result = system(*group, None);
            if *group == command {
                lost = result.err();
            }
            match result {
                Ok(()) => true,
                Err(Errno::PERM) => *group == command && !ended,
                Err(_) => false,
            }
        });
        self.lost = lost;
        !self.ids.is_empty()
    }

    /// The error of the system if no stop can reach the command now: the system refuses the
    /// signals for its group, or its group is gone and no process of the job runs.
    ///
    /// After `kill`, it is also an error if the system refuses the signals only for the process of
    /// the command. Before that, the other processes of the group can still handle the stop, and
    /// the command can end after them. For example, "sudo -u" waits for a script of this user
    /// that can be in the same group.
    pub fn cannot_stop(&mut self) -> Option<io::Error> {
        let alive = self.is_alive();
        if self.killed && self.command_refused() {
            return Some(Errno::PERM.into());
        }
        let kept = self.ids.contains(&self.command);
        self.lost.filter(|_| kept || !alive).map(io::Error::from)
    }

    /// Tells if the system refuses signals for the process of the command. The answer for its group
    /// is not enough: the system accepts a signal for a group if it can reach one process of it. On
    /// Linux, a process that ended is enough for that, until its parent reaps it.
    ///
    /// This only tests the process. A signal to its number could reach another process if the
    /// command was reaped a moment ago.
    fn command_refused(&self) -> bool {
        !self.ended && (self.system.test_process)(self.command) == Err(Errno::PERM)
    }

    /// Tells that the command ended. From now on, `is_alive` forgets its group after any error, so
    /// that the job does not wait for processes of another user.
    pub fn command_ended(&mut self) {
        self.ended = true;
    }

    #[cfg(test)]
    pub(crate) fn with_system(&mut self, system: System) {
        self.system = system;
    }

    /// Returns false if the system refused the signal for the group of the command.
    fn send(&self, signal: Signal) -> bool {
        let mut accepted = true;
        for group in &self.ids {
            let result = (self.system.signal_group)(*group, Some(signal));
            if *group == self.command && result == Err(Errno::PERM) {
                accepted = false;
            }
        }
        accepted
    }
}

/// The numbers of each process, its parent and its group, one process per line.
fn process_table() -> io::Result<String> {
    ps(&["pid=", "ppid=", "pgid="])
}

/// Runs "ps" for all processes, with one line per process and these columns.
fn ps(columns: &[&str]) -> io::Result<String> {
    let mut command = Command::new("ps");
    command.arg("-A");
    for column in columns {
        command.args(["-o", column]);
    }
    let (status, table) = output(&mut command)?;
    if !status.success() {
        return Err(io::Error::other(status.to_string()));
    }
    Ok(table)
}

/// Runs a short command and returns its output. After 5 seconds, it ends the command by force.
pub fn output(command: &mut Command) -> io::Result<(ExitStatus, String)> {
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // A second Control-C must not end the search for child processes.
        .process_group(0)
        .spawn()?;
    let group = Pid::from_child(&child);
    let mut stdout = child.stdout.take().expect("stdout is a pipe");
    let (sender, result) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let read = stdout.read_to_end(&mut bytes);
        let _ = sender.send(read.map(|_| bytes));
    });
    // The stop of a job waits for "ps", so a command that hangs must not block it.
    let Ok(bytes) = result.recv_timeout(OUTPUT_LIMIT) else {
        let _ = kill_process_group(group, Signal::KILL);
        thread::spawn(move || child.wait());
        let text = format!("no answer after {} s", OUTPUT_LIMIT.as_secs());
        return Err(io::Error::new(io::ErrorKind::TimedOut, text));
    };
    // The output is complete, so the command is at its end.
    let status = child.wait()?;
    Ok((status, String::from_utf8_lossy(&bytes?).into_owned()))
}

/// A process of any user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Process {
    pub pid: i32,
    pub parent: i32,
    pub command: String,
}

/// All processes that run now.
pub fn processes() -> io::Result<Vec<Process>> {
    let table = ps(&["pid=", "ppid=", "args="])?;
    Ok(table.lines().filter_map(parse_process).collect())
}

fn parse_process(line: &str) -> Option<Process> {
    let mut rest = line;
    let mut word = || {
        let (word, after) = rest.trim_start().split_once(' ')?;
        rest = after;
        Some(word)
    };
    Some(Process {
        pid: word()?.parse().ok()?,
        parent: word()?.parse().ok()?,
        command: rest.trim_start().to_string(),
    })
}

/// Places that a process uses.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct OpenFiles {
    /// The current folder, or an empty text.
    pub folder: String,
    /// The files of its normal output and its error output.
    pub outputs: Vec<String>,
}

#[cfg(target_os = "linux")]
pub fn open_files(pid: i32) -> OpenFiles {
    let link = |name: &str| {
        let path = fs::read_link(format!("/proc/{pid}/{name}")).ok()?;
        Some(path.to_string_lossy().into_owned())
    };
    OpenFiles {
        folder: link("cwd").unwrap_or_default(),
        outputs: ["fd/1", "fd/2"].into_iter().filter_map(link).collect(),
    }
}

#[cfg(not(target_os = "linux"))]
pub fn open_files(pid: i32) -> OpenFiles {
    let pid = pid.to_string();
    let mut command = Command::new("lsof");
    command.args(["-a", "-p", &pid, "-d", "cwd,1,2", "-Ffn"]);
    // "lsof" can fail and still give a part of the answer.
    let text = output(&mut command).map_or_else(|_| String::new(), |(_, text)| text);
    parse_lsof(&text)
}

/// Each file has a line "f" with its number, and then a line "n" with its name.
#[cfg(any(test, not(target_os = "linux")))]
fn parse_lsof(text: &str) -> OpenFiles {
    let mut files = OpenFiles::default();
    let mut is_folder = false;
    for line in text.lines() {
        if let Some(file) = line.strip_prefix('f') {
            is_folder = file == "cwd";
        } else if let Some(name) = line.strip_prefix('n') {
            if is_folder {
                files.folder = name.to_string();
            } else {
                files.outputs.push(name.to_string());
            }
        }
    }
    files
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

/// From this call on, each new command keeps this lock open, as `start` does with its own lock.
pub fn keep_open(lock: &File) -> io::Result<()> {
    Ok(fcntl_setfd(lock, FdFlags::empty())?)
}

/// Starts a command in its own group. The command and its child processes keep `lock` open, so the
/// lock stays until they all end or until this process unlocks it.
///
/// The group exists when this function returns. A stop after that reaches the whole job.
pub fn start(command: &mut Command, lock: &File) -> io::Result<(Child, Group)> {
    keep_open(lock)?;
    // If the caller ignores CHLD, Linux throws the exit code of the command away. A handler
    // prevents that. The command itself gets the default again.
    flag::register(SIGCHLD, Arc::default())?;
    command.process_group(0);
    // SAFETY: the function does nothing. It makes the standard library use "execvp" in place of
    // "posix_spawnp". On Linux, only "execvp" runs a script without a "#!" line in the shell.
    unsafe { command.pre_exec(|| Ok(())) };
    let child = command.spawn()?;
    let command = Pid::from_child(&child);
    let group = Group {
        ids: vec![command],
        command,
        lost: None,
        ended: false,
        killed: false,
        told: false,
        system: System::REAL,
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

/// The shell that a new terminal of this user starts. The variable `SHELL` can have another value,
/// for example if a script started this process.
pub fn login_shell() -> Option<std::path::PathBuf> {
    let mut buffer = vec![0; 4096];
    // SAFETY: all fields of `passwd` are numbers and pointers, so zero is a valid value.
    let mut entry: libc::passwd = unsafe { std::mem::zeroed() };
    let mut found = std::ptr::null_mut();
    // SAFETY: all pointers are valid during the call, and the length belongs to the buffer.
    let code = unsafe {
        libc::getpwuid_r(
            libc::getuid(),
            &mut entry,
            buffer.as_mut_ptr(),
            buffer.len(),
            &mut found,
        )
    };
    if code != 0 || found.is_null() || entry.pw_shell.is_null() {
        return None;
    }
    // SAFETY: the system wrote a text with an end into the buffer, which still exists.
    let shell = unsafe { std::ffi::CStr::from_ptr(entry.pw_shell) };
    Some(OsStr::from_bytes(shell.to_bytes()).into())
}

/// The exit code that a shell shows: 128 + signal if a signal ended the command.
pub fn exit_code(status: ExitStatus) -> u8 {
    let code = status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0));
    code as u8
}

pub fn process_exists(pid: i32) -> bool {
    // A damaged line of the log can have such a number. For the system, it means a process group.
    if pid < 1 {
        return false;
    }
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
    fn processes_have_this_process() {
        let _guard = crate::test_guard::starts_processes();
        let own = std::process::id() as i32;
        let all = processes().unwrap();
        let own = all.iter().find(|process| process.pid == own).unwrap();
        assert!(own.command.contains("hilera_core"), "{own:?}");
        assert!(all.iter().any(|process| process.pid == own.parent));
    }

    #[test]
    fn only_positive_numbers_are_processes() {
        assert!(process_exists(std::process::id() as i32));
        for pid in [0, -1, i32::MIN, i32::MAX] {
            assert!(!process_exists(pid), "{pid}");
        }
    }

    #[test]
    fn a_line_of_ps() {
        let process = parse_process("  12     1 /usr/bin/a  b c").unwrap();
        assert_eq!((process.pid, process.parent), (12, 1));
        assert_eq!(process.command, "/usr/bin/a  b c");
        assert_eq!(parse_process("no process"), None);
    }

    #[test]
    fn open_files_of_this_process() {
        let _guard = crate::test_guard::starts_processes();
        let files = open_files(std::process::id() as i32);
        let folder = env::current_dir().unwrap().canonicalize().unwrap();
        assert_eq!(Path::new(&files.folder), folder);
    }

    #[test]
    fn the_output_of_lsof() {
        let files = parse_lsof("p7\nfcwd\nn/a b\nf1\nn/out\nf2\nn/err\n");
        assert_eq!(files.folder, "/a b");
        assert_eq!(files.outputs, ["/out", "/err"]);
        assert_eq!(parse_lsof(""), OpenFiles::default());
    }

    #[test]
    fn a_command_in_the_background_tells_that_it_is_ready_or_why_it_failed() {
        let _guard = crate::test_guard::starts_processes();
        let start = |script: &str, limit| {
            let mut command = Command::new("sh");
            start_in_background(command.args(["-c", script]), Duration::from_secs(limit))
        };
        let begin = std::time::Instant::now();
        assert_eq!(start("echo; exec sleep 5", 60), Ok(()));
        assert!(
            begin.elapsed().as_secs() < 5,
            "it does not wait for the end"
        );
        assert_eq!(start("exit 0", 60), Ok(()));
        let failed = start("echo 'hilera: no display' >&2; exit 1", 60);
        assert_eq!(failed, Err("no display".into()));
        let failed = start("exit 3", 60).unwrap_err();
        assert!(failed.contains("exit status: 3"), "{failed}");
        let failed = start("exec sleep 60", 1).unwrap_err();
        assert!(failed.contains("in 1 seconds"), "{failed}");
        let start = "ps -o pgid= -p $$ | grep -qw $$ || { echo no group >&2; exit 1; }";
        let mut command = Command::new("sh");
        let own_group = start_in_background(command.args(["-c", start]), Duration::from_secs(60));
        assert_eq!(own_group, Ok(()));
    }

    /// The answer of the system for the groups of a user who became root.
    fn another_user(_: Pid, _: Option<Signal>) -> Answer {
        Err(Errno::PERM)
    }

    #[test]
    fn the_group_of_a_command_of_another_user_stays_until_the_command_ends() {
        let _guard = crate::test_guard::starts_processes();
        let lock = File::open("/dev/null").unwrap();
        let (mut child, mut group) = start(Command::new("sleep").arg("30"), &lock).unwrap();
        group.with_system(System {
            signal_group: another_user,
            ..System::REAL
        });
        for _ in 0..3 {
            assert!(group.is_alive());
            assert_eq!(
                group.cannot_stop().unwrap().raw_os_error(),
                Some(libc::EPERM)
            );
        }
        child.kill().unwrap();
        child.wait().unwrap();
        group.command_ended();
        assert!(
            !group.is_alive(),
            "it does not wait for processes of another user"
        );
    }

    #[test]
    fn a_refused_command_counts_only_after_the_end_by_force() {
        let _guard = crate::test_guard::starts_processes();
        let lock = File::open("/dev/null").unwrap();
        let (mut child, mut group) = start(Command::new("sleep").arg("30"), &lock).unwrap();
        // As for "sudo -u" with a script of this user.
        group.with_system(System {
            signal_group: |_, _| Ok(()),
            test_process: |_| Err(Errno::PERM),
            ..System::REAL
        });
        group.stop();
        assert!(group.cannot_stop().is_none(), "the script can handle it");
        assert!(!group.kill());
        assert!(group.cannot_stop().is_some());
        child.kill().unwrap();
        child.wait().unwrap();
    }

    #[test]
    fn a_stop_does_not_go_to_a_group_that_is_gone() {
        let _guard = crate::test_guard::starts_processes();
        let lock = File::open("/dev/null").unwrap();
        let (mut child, mut group) = start(&mut Command::new("true"), &lock).unwrap();
        child.wait().unwrap();
        group.with_system(System {
            signal_group: |_, signal| {
                assert_eq!(signal, None, "the number can belong to another group");
                Err(Errno::SRCH)
            },
            ..System::REAL
        });
        group.stop();
        group.kill();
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
