use std::{
    fs::OpenOptions,
    io::Write,
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

use serde_json::{Value, json};

use crate::sys;

/// The seconds since 1970, as in the ticket names and in the log.
pub fn now() -> f64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0.0, |d| d.as_secs_f64())
}

/// Adds one line to the event log. A problem with the log must never stop a job, so this ignores
/// errors.
pub fn write(log: &Path, mut event: Value) {
    event["t"] = json!(now());
    let mut options = OpenOptions::new();
    options.append(true).create(true);
    sys::only_for_owner(&mut options);
    if let Ok(mut file) = options.open(log) {
        // One write for the whole line, so that the lines of two jobs do not mix.
        let _ = file.write_all(format!("{event}\n").as_bytes());
    }
}
