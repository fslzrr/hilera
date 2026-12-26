//! `Hilera.app`, which `macos/make-app.sh` makes. Its program is a link to the installed program.
//!
//! macOS shows the name and the icon of the bundle in the Dock in two cases: if macOS itself opened
//! the bundle, or if a process started the program through the link in the bundle.

use std::{
    env, fs,
    path::{Path, PathBuf},
};

use hilera_core::Paths;

/// The same text is in `macos/Info.plist`.
const ID: &str = "com.fslzrr.hilera";
const PROGRAM: &str = "Hilera.app/Contents/MacOS/Hilera";

/// Tells if macOS started this process because the user opened the bundle. macOS then gives no
/// arguments. It also replaces the link by its target, so the path of the program does not help.
pub fn is_opened() -> bool {
    env::var_os("__CFBundleIdentifier").is_some_and(|id| id == ID)
}

/// The program to start in place of this one, so that the Dock shows the bundle. It is `None` if
/// this process already belongs to the bundle, or if no installed bundle uses this program.
pub fn program(paths: &Paths) -> Option<PathBuf> {
    // A click on the bundle must open the window of the default queue. If the app of another queue
    // belonged to the bundle, macOS would show that app.
    if is_opened() || !paths.is_default_queue() {
        return None;
    }
    let folders = [
        env::home_dir()?.join("Applications"),
        "/Applications".into(),
    ];
    find(&env::current_exe().ok()?, &folders)
}

fn find(current: &Path, folders: &[PathBuf]) -> Option<PathBuf> {
    let links = folders.iter().map(|folder| folder.join(PROGRAM));
    let target = fs::canonicalize(current).ok()?;
    let mut links = links.filter(|link| fs::canonicalize(link).is_ok_and(|path| path == target));
    links.next().filter(|link| link != current)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::unix::fs::symlink};

    #[test]
    fn only_a_bundle_with_the_same_program_is_used() {
        let dir = tempfile::tempdir().unwrap();
        // The temporary folder of macOS is itself behind a link.
        let dir = fs::canonicalize(dir.path()).unwrap();
        let program = dir.join("hilera");
        File::create(&program).unwrap();
        File::create(dir.join("other")).unwrap();
        let folders = [dir.join("a"), dir.join("b")];
        assert_eq!(find(&program, &folders), None, "there is no bundle");

        let links = folders.each_ref().map(|folder| folder.join(PROGRAM));
        for (link, target) in links.iter().zip(["other", "hilera"]) {
            fs::create_dir_all(link.parent().unwrap()).unwrap();
            symlink(dir.join(target), link).unwrap();
        }
        assert_eq!(find(&program, &folders).as_ref(), Some(&links[1]));
        assert_eq!(find(&links[1], &folders), None, "it already runs");

        fs::remove_file(&program).unwrap();
        assert_eq!(find(&program, &folders), None, "the program is gone");
    }

    #[test]
    fn the_bundle_has_the_same_id() {
        let info = include_str!("../../../macos/Info.plist");
        assert!(info.contains(&format!("<string>{ID}</string>")));
    }
}
