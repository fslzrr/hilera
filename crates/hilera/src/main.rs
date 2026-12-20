//! The command-line tool. It has the commands, messages and exit codes of the Perl tool, and the
//! command "cancel".

use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::{Command, ExitCode},
};

use hilera_core::{Entry, Job, Paths, Queue, reason, say, sys};

fn main() -> ExitCode {
    let queue = Queue::open(Paths::from_env());
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let code = match args.as_slice() {
        [only] if only == "status" => status(&queue).map(|()| 0),
        [only] if only == "dashboard" => dashboard(&queue),
        [only] if only == "app" => Ok(app(queue.paths)),
        [first, rest @ ..] if first == "cancel" => match rest {
            [which] => cancel(&queue, &which.to_string_lossy()),
            // A job name without quotes must not start a job with the name "cancel".
            _ => Ok(wrong_use()),
        },
        _ => match job(args) {
            // The job that called this one already has the place in the queue.
            Some(job) if is_held() => {
                let error = sys::replace(&mut job.command());
                Ok(job.cannot_run(&error))
            }
            Some(job) => job.run(&queue),
            None => Ok(wrong_use()),
        },
    };
    code.unwrap_or_else(|error| {
        say!("{}", reason(&error));
        1
    })
    .into()
}

fn wrong_use() -> u8 {
    let _ = writeln!(
        io::stderr(),
        "Use: hilera [--low] \"<job>\" <command> [arguments]  |  hilera status  |  hilera cancel <job or process number>  |  hilera dashboard  |  hilera app"
    );
    2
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
    env::var_os("HILERA_HELD").is_some_and(|value| !value.is_empty() && value != "0")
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

/// Cancels the job with this name or process number, and returns when the job ended.
fn cancel(queue: &Queue, which: &str) -> io::Result<u8> {
    let mut found = queue.entries()?;
    found.retain(|entry| entry.name == which || entry.pid.to_string() == which);
    let state = |entry: &Entry| if entry.active { "active" } else { "waiting" };
    match found.as_slice() {
        [] => {
            say!("cannot cancel \"{which}\": no such job");
            Ok(1)
        }
        [entry] => {
            say!("cancels \"{}\" ({})", entry.name, state(entry));
            queue.cancel(entry)?;
            say!("\"{}\" is canceled", entry.name);
            Ok(0)
        }
        _ => {
            say!("cannot cancel \"{which}\": more than one job. Use a process number:");
            for entry in &found {
                say!("{} \"{}\" ({})", entry.pid, entry.name, state(entry));
            }
            Ok(1)
        }
    }
}

/// Opens the window. This is the only command that starts GPUI.
#[cfg(feature = "app")]
fn app(paths: Paths) -> u8 {
    match hilera_app::run(paths) {
        Ok(()) => 0,
        Err(error) => {
            say!("{error}");
            1
        }
    }
}

#[cfg(not(feature = "app"))]
fn app(_: Paths) -> u8 {
    say!("cannot open a window: this program was built without the app");
    1
}

/// Starts the Python server of the web page. Its file must be in the same folder as this binary.
fn dashboard(queue: &Queue) -> io::Result<u8> {
    let page = env::current_exe()?
        .canonicalize()?
        .with_file_name("hilera-dashboard.py");
    let error = sys::replace(
        Command::new("/usr/bin/python3")
            .arg(&page)
            .env("HILERA_DIR", &queue.paths.dir)
            .env("HILERA_LOG", &queue.paths.log),
    );
    say!("cannot run {}: {}", page.display(), reason(&error));
    Ok(127)
}
