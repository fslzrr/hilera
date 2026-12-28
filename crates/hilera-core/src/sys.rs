//! All code that differs per operating system. To support another system, add a module with the
//! same items as `unix`. The file locks are not here, because the standard library has them for
//! each system.

#[cfg(unix)]
mod unix;
#[cfg(all(test, unix))]
pub(crate) use unix::{Answer, System, signal_group};
#[cfg(unix)]
pub use unix::{
    FileId, Group, OpenFiles, Process, can_run, exit_code, file_id, is_own, is_ready, keep_open,
    login_shell, on_stop, on_wake, only_for_owner, open_files, output, process_exists, processes,
    replace, start, start_in_background, stop, wake,
};
#[cfg(unix)]
pub(crate) use unix::{Task, TaskUse, arguments, computer, largest_child, task_use, tasks};
