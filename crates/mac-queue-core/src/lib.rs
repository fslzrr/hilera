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

/// Prints a line for the user. A closed error output must not stop a job, so this ignores errors.
#[macro_export]
macro_rules! say {
    ($($arg:tt)*) => {{
        use std::io::Write as _;
        let _ = std::io::stderr().write_all(format!("mac-queue: {}\n", format_args!($($arg)*)).as_bytes());
    }};
}
