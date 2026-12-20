//! The command-line tool. It has the same commands, messages and exit codes as the Perl tool.

use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::{Command, ExitCode},
};

use mac_queue_core::{Job, Paths, Queue, reason, say, sys};

const USE: &str = "Use: mac-queue [--low] \"<job>\" <command> [arguments]  |  mac-queue status  |  mac-queue dashboard";

fn main() -> ExitCode {
    let queue = Queue::open(Paths::from_env());
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let code = match args.as_slice() {
        [only] if only == "status" => status(&queue).map(|()| 0),
        [only] if only == "dashboard" => dashboard(&queue),
        _ => match job(args) {
            // The job that called this one already has the place in the queue.
            Some(job) if is_held() => {
                let error = sys::replace(&mut job.command());
                say!("cannot run {}: {}", job.program.display(), reason(&error));
                Ok(127)
            }
            Some(job) => job.run(&queue),
            None => {
                let _ = writeln!(io::stderr(), "{USE}");
                Ok(2)
            }
        },
    };
    code.unwrap_or_else(|error| {
        say!("{}", reason(&error));
        1
    })
    .into()
}

fn job(args: Vec<OsString>) -> Option<Job> {
    let mut args = args.into_iter().peekable();
    let low = args.next_if(|arg| arg == "--low").is_some();
    Some(Job {
        low,
        name: args.next()?.to_string_lossy().into_owned(),
        program: args.next()?,
        args: args.collect(),
    })
}

fn is_held() -> bool {
    env::var_os("MAC_QUEUE_HELD").is_some_and(|value| !value.is_empty() && value != "0")
}

fn status(queue: &Queue) -> io::Result<()> {
    let active = queue.active();
    let mut text = format!("active: {}\n", active.as_deref().unwrap_or("nothing"));
    for (n, name) in queue.waiting()?.iter().enumerate() {
        text += &format!("waiting {}: {name}\n", n + 1);
    }
    // The reader can close the output early, for example "head -1". That is not an error.
    let _ = io::stdout().write_all(text.as_bytes());
    Ok(())
}

/// Starts the Python server of the web page. Its file must be in the same folder as this binary.
fn dashboard(queue: &Queue) -> io::Result<u8> {
    let page = env::current_exe()?
        .canonicalize()?
        .with_file_name("mac-queue-dashboard.py");
    let error = sys::replace(
        Command::new("/usr/bin/python3")
            .arg(&page)
            .env("MAC_QUEUE_DIR", &queue.paths.dir)
            .env("MAC_QUEUE_LOG", &queue.paths.log),
    );
    say!("cannot run {}: {}", page.display(), reason(&error));
    Ok(127)
}
