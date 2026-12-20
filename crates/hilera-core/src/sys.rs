//! All code that differs per operating system. To support another system, add a module with the
//! same items as `unix`. The file locks are not here, because the standard library has them for
//! each system.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    FileId, Group, OpenFiles, Process, can_run, exit_code, file_id, is_own, load, on_stop,
    only_for_owner, open_files, output, process_exists, processes, replace, start, stop,
};
