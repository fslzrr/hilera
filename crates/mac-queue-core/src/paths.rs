use std::{env, ffi::OsString, path::PathBuf};

/// The places where the queue keeps its data. They are the same as in the Perl tool, because both
/// tools must see the same queue.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The folder with the tickets, the lock and the active job.
    pub dir: PathBuf,
    /// The event log.
    pub log: PathBuf,
}

impl Paths {
    /// Reads `MAC_QUEUE_DIR`, `MAC_QUEUE_LOG` and `HOME`.
    pub fn from_env() -> Self {
        Self::from_vars(|name| env::var_os(name))
    }

    fn from_vars(var: impl Fn(&str) -> Option<OsString>) -> Self {
        // An empty variable counts as not set.
        let path = |name| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let dir = path("MAC_QUEUE_DIR");
        let log = path("MAC_QUEUE_LOG").unwrap_or_else(|| match &dir {
            // A test with its own folder must not write to the real log.
            Some(dir) => dir.join("events.jsonl"),
            None => path("HOME")
                .unwrap_or_else(|| "/".into())
                .join("Library/Logs/reprise-mac-queue.jsonl"),
        });
        Self {
            dir: dir.unwrap_or_else(|| "/tmp/reprise-mac-queue".into()),
            log,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(vars: &[(&str, &str)]) -> (String, String) {
        let paths = Paths::from_vars(|name| {
            let (_, value) = vars.iter().find(|(n, _)| *n == name)?;
            Some(value.into())
        });
        (
            paths.dir.display().to_string(),
            paths.log.display().to_string(),
        )
    }

    fn pair(dir: &str, log: &str) -> (String, String) {
        (dir.into(), log.into())
    }

    const DEFAULT_DIR: &str = "/tmp/reprise-mac-queue";
    const DEFAULT_LOG: &str = "/home/a/Library/Logs/reprise-mac-queue.jsonl";

    #[test]
    fn defaults() {
        assert_eq!(
            paths(&[("HOME", "/home/a")]),
            pair(DEFAULT_DIR, DEFAULT_LOG)
        );
    }

    #[test]
    fn missing_home_gives_an_absolute_path() {
        assert_eq!(
            paths(&[]),
            pair(DEFAULT_DIR, "/Library/Logs/reprise-mac-queue.jsonl")
        );
    }

    #[test]
    fn log_goes_into_a_custom_folder() {
        assert_eq!(
            paths(&[("HOME", "/home/a"), ("MAC_QUEUE_DIR", "/q")]),
            pair("/q", "/q/events.jsonl")
        );
    }

    #[test]
    fn custom_log_wins() {
        assert_eq!(
            paths(&[("MAC_QUEUE_DIR", "/q"), ("MAC_QUEUE_LOG", "/l.jsonl")]),
            pair("/q", "/l.jsonl")
        );
        assert_eq!(
            paths(&[("MAC_QUEUE_LOG", "/l.jsonl")]),
            pair(DEFAULT_DIR, "/l.jsonl")
        );
    }

    #[test]
    fn empty_variables_count_as_not_set() {
        assert_eq!(
            paths(&[
                ("HOME", "/home/a"),
                ("MAC_QUEUE_DIR", ""),
                ("MAC_QUEUE_LOG", "")
            ]),
            pair(DEFAULT_DIR, DEFAULT_LOG)
        );
    }
}
