use std::{
    env,
    ffi::OsString,
    path::{Path, PathBuf},
};

/// The places where the queue keeps its data.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Paths {
    /// The folder with the tickets, the lock and the active job.
    pub dir: PathBuf,
    /// The event log.
    pub log: PathBuf,
}

impl Paths {
    /// Reads `HILERA_DIR` and `HILERA_LOG`. The default places are in the home folder.
    ///
    /// The old names `MAC_QUEUE_DIR` and `MAC_QUEUE_LOG` still work, because a test that sets only
    /// them must not reach the real queue. The new name wins.
    pub fn from_env() -> Self {
        // Without `HOME`, this asks the system. All jobs of a user must find the same queue.
        let home = env::home_dir().unwrap_or_else(|| "/".into());
        Self::from_vars(&home, |name| env::var_os(name))
    }

    fn from_vars(home: &Path, var: impl Fn(&str) -> Option<OsString>) -> Self {
        // An empty variable counts as not set.
        let path = |name: &str| var(name).filter(|v| !v.is_empty()).map(PathBuf::from);
        let data = if cfg!(target_os = "macos") {
            home.join("Library/Application Support")
        } else {
            // The XDG standard ignores a path that is not absolute.
            path("XDG_STATE_HOME")
                .filter(|path| path.is_absolute())
                .unwrap_or_else(|| home.join(".local/state"))
        }
        .join("hilera");
        let dir = path("HILERA_DIR").or_else(|| path("MAC_QUEUE_DIR"));
        let log = path("HILERA_LOG").or_else(|| path("MAC_QUEUE_LOG"));
        let log = log.unwrap_or_else(|| {
            // A test with its own folder must not write to the real log.
            dir.as_ref().unwrap_or(&data).join("events.jsonl")
        });
        Self {
            dir: dir.unwrap_or_else(|| data.join("queue")),
            log,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn paths(vars: &[(&str, &str)]) -> (String, String) {
        let paths = Paths::from_vars(Path::new("/home/a"), |name| {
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

    #[cfg(target_os = "macos")]
    const DATA: &str = "/home/a/Library/Application Support/hilera";
    #[cfg(not(target_os = "macos"))]
    const DATA: &str = "/home/a/.local/state/hilera";

    fn defaults() -> (String, String) {
        pair(&format!("{DATA}/queue"), &format!("{DATA}/events.jsonl"))
    }

    #[test]
    fn default_places() {
        assert_eq!(paths(&[]), defaults());
    }

    #[cfg(not(target_os = "macos"))]
    #[test]
    fn xdg_state_home_moves_the_data() {
        assert_eq!(
            paths(&[("XDG_STATE_HOME", "/s")]),
            pair("/s/hilera/queue", "/s/hilera/events.jsonl")
        );
        assert_eq!(paths(&[("XDG_STATE_HOME", "s")]), defaults());
        assert_eq!(paths(&[("XDG_STATE_HOME", "")]), defaults());
    }

    #[test]
    fn log_goes_into_a_custom_folder() {
        assert_eq!(
            paths(&[("HILERA_DIR", "/q")]),
            pair("/q", "/q/events.jsonl")
        );
    }

    #[test]
    fn custom_log_wins() {
        assert_eq!(
            paths(&[("HILERA_DIR", "/q"), ("HILERA_LOG", "/l.jsonl")]),
            pair("/q", "/l.jsonl")
        );
        assert_eq!(
            paths(&[("HILERA_LOG", "/l.jsonl")]),
            pair(&format!("{DATA}/queue"), "/l.jsonl")
        );
    }

    #[test]
    fn empty_variables_count_as_not_set() {
        assert_eq!(paths(&[("HILERA_DIR", ""), ("HILERA_LOG", "")]), defaults());
    }

    #[test]
    fn the_old_names_work_and_the_new_names_win() {
        assert_eq!(
            paths(&[("MAC_QUEUE_DIR", "/q")]),
            pair("/q", "/q/events.jsonl")
        );
        assert_eq!(
            paths(&[("MAC_QUEUE_DIR", "/q"), ("MAC_QUEUE_LOG", "/l.jsonl")]),
            pair("/q", "/l.jsonl")
        );
        assert_eq!(
            paths(&[("MAC_QUEUE_DIR", "/old"), ("HILERA_DIR", "/q")]),
            pair("/q", "/q/events.jsonl")
        );
        assert_eq!(
            paths(&[("MAC_QUEUE_DIR", "/q"), ("HILERA_DIR", "")]),
            pair("/q", "/q/events.jsonl"),
            "an empty new name does not hide the old name"
        );
    }
}
