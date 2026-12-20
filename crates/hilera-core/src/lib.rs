//! The code that the command-line tool and the app share.

mod cancel;
mod events;
mod history;
mod job;
mod paths;
mod queue;
pub mod sys;

pub use cancel::Entry;
pub use history::{End, History, LoggedJob};
pub use job::Job;
pub use paths::Paths;
pub use queue::Queue;

/// The message of an error without the " (os error 2)" that Rust adds.
pub fn reason(error: &std::io::Error) -> String {
    let text = error.to_string();
    match text.find(" (os error ") {
        Some(end) => text[..end].to_string(),
        None => text,
    }
}

/// The name in the messages. Scripts and agents that call the old name `mac-queue` get the messages
/// that they know.
pub fn tool_name() -> &'static str {
    let called = std::env::args_os().next().unwrap_or_default();
    match std::path::Path::new(&called).file_name() {
        Some(name) if name == "mac-queue" => "mac-queue",
        _ => "hilera",
    }
}

/// A job has these variables. A command that finds one of them does not wait for its own job. A job
/// gets both names, because a nested call can be another version of the program.
pub const HELD: [&str; 2] = ["HILERA_HELD", "MAC_QUEUE_HELD"];

/// Prints a line for the user. A closed error output must not stop a job, so this ignores errors.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = std::io::stderr().write_all(format!("{}: {}\n", $crate::tool_name(), format_args!($($arg)*)).as_bytes());
    }};
}

/// A new child process has a copy of each open file for an instant, and with it the file locks. So
/// a test that starts processes must not run at the same time as a test that needs a free lock.
#[cfg(test)]
pub(crate) mod test_guard {
    use std::sync::{PoisonError, RwLock, RwLockReadGuard, RwLockWriteGuard};

    static GUARD: RwLock<()> = RwLock::new(());

    pub fn starts_processes() -> RwLockWriteGuard<'static, ()> {
        GUARD.write().unwrap_or_else(PoisonError::into_inner)
    }

    pub fn needs_locks() -> RwLockReadGuard<'static, ()> {
        GUARD.read().unwrap_or_else(PoisonError::into_inner)
    }
}
