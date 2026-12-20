//! The command-line tool. It has no queue yet (FER-250), so it refuses each command. If it ran the
//! command without a queue, two jobs could run at the same time.

use std::process::ExitCode;

use mac_queue_core::Paths;

fn main() -> ExitCode {
    let paths = Paths::from_env();
    eprintln!(
        "mac-queue: the Rust version has no queue yet and did not run the command. \
         Use the Perl tool \"mac-queue\" in the main folder of the repository.\n\
         folder: {}\nlog: {}",
        paths.dir.display(),
        paths.log.display()
    );
    ExitCode::FAILURE
}
