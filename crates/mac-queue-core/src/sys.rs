//! All code that differs per operating system. To support another system, add a module with the
//! same items as `unix`. The file locks are not here, because the standard library has them for
//! each system.

#[cfg(unix)]
mod unix;
#[cfg(unix)]
pub use unix::{
    Group, can_run, exit_code, on_stop, only_for_owner, process_exists, replace, start, stop,
};
