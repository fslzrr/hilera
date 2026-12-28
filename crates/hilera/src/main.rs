//! The command-line tool. It has the commands, messages and exit codes of the Perl tool, and the
//! command "cancel".

use std::{
    env,
    ffi::OsString,
    io::{self, Write},
    process::ExitCode,
};
#[cfg(feature = "app")]
use std::{path, process::Command, time::Duration};

use hilera_core::{Entry, HELD_ALONE, Job, Paths, Queue, reason, say, sys};

fn main() -> ExitCode {
    let queue = Queue::open(Paths::from_env());
    let mut args: Vec<OsString> = env::args_os().skip(1).collect();
    if args.is_empty() && is_opened_by_macos() {
        args.push("app".into());
    }
    let code = match args.as_slice() {
        [only] if only == "--version" => {
            let _ = writeln!(io::stdout(), "hilera {}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        [only] if only == "status" => status(&queue).map(|()| 0),
        [only] if only == "dashboard" => Ok(dashboard(&queue.paths)),
        [only] if only == "app" => Ok(app(queue.paths, false)),
        // Only `dashboard` uses this.
        [first, second] if first == "app" && second == "--background" => Ok(app(queue.paths, true)),
        [first, rest @ ..] if first == "cancel" => match rest {
            [which] => cancel(&queue, &which.to_string_lossy()),
            // A job name without quotes must not start a job with the name "cancel".
            _ => Ok(wrong_use()),
        },
        _ => match job(args) {
            // The job that called this one already has the place in the queue.
            Some(job) if is_held() => {
                if job.exclusive && env::var_os("HILERA_HELD").is_none_or(|v| v != HELD_ALONE) {
                    say!(
                        "\"{}\" is not exclusive, because it runs in a job without --exclusive",
                        job.name
                    );
                }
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

/// Tells if the user opened `Hilera.app`, for example in Finder. macOS gives it no arguments.
fn is_opened_by_macos() -> bool {
    #[cfg(all(feature = "app", target_os = "macos"))]
    return hilera_app::bundle::is_opened();
    #[cfg(not(all(feature = "app", target_os = "macos")))]
    return false;
}

fn wrong_use() -> u8 {
    let _ = writeln!(
        io::stderr(),
        "Use: hilera [--low] [--short | --exclusive] \"<job>\" <command> [arguments]  |  hilera status  |  hilera cancel <job or process number>  |  hilera dashboard  |  hilera app  |  hilera --version"
    );
    2
}

fn job(args: Vec<OsString>) -> Option<Job> {
    let mut args = args.into_iter().peekable();
    let (mut low, mut short, mut exclusive) = (false, false, false);
    while let Some(option) = args.peek() {
        match option.to_str() {
            Some("--low") => low = true,
            Some("--short") => short = true,
            Some("--exclusive") => exclusive = true,
            _ => break,
        }
        args.next();
    }
    Some(Job {
        low,
        short,
        exclusive,
        name: args.next()?.to_string_lossy().into_owned(),
        program: args.next()?,
        args: args.collect(),
    })
}

fn is_held() -> bool {
    env::var_os("HILERA_HELD").is_some_and(|value| !value.is_empty() && value != "0")
}

fn status(queue: &Queue) -> io::Result<()> {
    let mut active = queue.active();
    if active.is_empty() {
        active.push("nothing".into());
    }
    let mut text: String = active
        .iter()
        .map(|job| format!("active: {job}\n"))
        .collect();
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

/// Opens the window in a process that continues to run, and returns when the window is open. If the
/// app already runs, it shows its window.
#[cfg(feature = "app")]
fn dashboard(paths: &Paths) -> u8 {
    let start = || -> Result<(), String> {
        let text = |error: io::Error| reason(&error);
        let mut command = Command::new(env::current_exe().map_err(text)?);
        command
            .args(["app", "--background"])
            .env("HILERA_DIR", path::absolute(&paths.dir).map_err(text)?)
            .env("HILERA_LOG", path::absolute(&paths.log).map_err(text)?)
            // The app must not keep the folder of the caller in use.
            .current_dir("/");
        // The computer can be very busy, because the queue runs heavy jobs.
        sys::start_in_background(&mut command, Duration::from_secs(60))
    };
    exit_code(start())
}

/// Runs the app until the user quits it. This is the only command that starts GPUI.
#[cfg(feature = "app")]
fn app(paths: Paths, in_background: bool) -> u8 {
    #[cfg(target_os = "macos")]
    match hilera_app::bundle::install() {
        Ok(true) => return 0,
        Ok(false) => {}
        // The app also works from the DMG file, and its window tells what to do.
        Err(error) => say!("{error}"),
    }
    // The Dock then shows the name and the icon of `Hilera.app`.
    #[cfg(target_os = "macos")]
    if let Some(program) = hilera_app::bundle::program(&paths) {
        let error = sys::replace(Command::new(program).args(env::args_os().skip(1)));
        say!("cannot use Hilera.app: {}", reason(&error));
    }
    exit_code(hilera_app::run(paths, in_background))
}

#[cfg(feature = "app")]
fn exit_code(result: Result<(), String>) -> u8 {
    match result {
        Ok(()) => 0,
        Err(error) => {
            say!("{error}");
            1
        }
    }
}

#[cfg(not(feature = "app"))]
fn dashboard(_: &Paths) -> u8 {
    no_app()
}

#[cfg(not(feature = "app"))]
fn app(_: Paths, _: bool) -> u8 {
    no_app()
}

#[cfg(not(feature = "app"))]
fn no_app() -> u8 {
    say!("cannot open a window: this program was built without the app");
    1
}
