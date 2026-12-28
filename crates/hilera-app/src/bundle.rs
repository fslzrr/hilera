//! `Hilera.app`, which `macos/make-app.sh` makes. The app of a release contains the program, and the
//! command `hilera` is a link to it. The app of a developer has a link to the program.
//!
//! macOS shows the name and the icon of the bundle in the Dock in two cases: if macOS itself opened
//! the bundle, or if a process started the program through its path in the bundle.

use std::{
    env,
    ffi::CStr,
    fs, io,
    path::{Path, PathBuf},
    process::{self, Command},
};

use hilera_core::{Paths, reason};

/// The same text is in `macos/Info.plist`.
const ID: &str = "com.fslzrr.hilera";
pub(crate) const PROGRAM: &str = "Hilera.app/Contents/MacOS/Hilera";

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
    find(&env::current_exe().ok()?, &folders())
}

/// The folders for apps.
pub(crate) fn folders() -> [PathBuf; 2] {
    let home = env::home_dir().unwrap_or_default();
    ["/Applications".into(), home.join("Applications")]
}

/// The program of this process, if a bundle contains it. This is the app of a release. The bundle can
/// have another name, for example "Hilera 2.app" after "Keep Both" in Finder.
pub(crate) fn released_program() -> Option<PathBuf> {
    let program = fs::canonicalize(env::current_exe().ok()?).ok()?;
    is_released(&program).then_some(program)
}

fn is_released(program: &Path) -> bool {
    program.ends_with("Contents/MacOS/Hilera")
        && app_of(program).is_some_and(|app| app.extension().is_some_and(|end| end == "app"))
}

/// The bundle that contains this program.
pub(crate) fn app_of(program: &Path) -> Option<&Path> {
    program.ancestors().nth(3)
}

/// The place of this program that the user knows. macOS can start a downloaded app from a hidden
/// folder with "AppTranslocation" in its path. It mounts the real app there, so the mount has the
/// real path.
pub(crate) fn original(program: &Path) -> PathBuf {
    let is_hidden = program.iter().any(|name| name == "AppTranslocation");
    let find = || {
        let mount = rustix::fs::statfs(program).ok()?;
        let bytes = mount.f_mntfromname.map(|byte| byte as u8);
        let app = CStr::from_bytes_until_nul(&bytes).ok()?.to_str().ok()?;
        in_app(program, app.as_ref())
    };
    is_hidden
        .then(find)
        .flatten()
        .unwrap_or_else(|| program.into())
}

/// The path of this program in another place of its bundle.
fn in_app(program: &Path, app: &Path) -> Option<PathBuf> {
    Some(app.join(program.strip_prefix(app_of(program)?).ok()?))
}

/// Tells if the bundle of this program is in one of these folders, with any name.
pub(crate) fn is_in(program: &Path, folders: &[PathBuf]) -> bool {
    let parent = app_of(program).and_then(Path::parent);
    parent.is_some_and(|parent| {
        folders
            .iter()
            .any(|folder| fs::canonicalize(folder).is_ok_and(|folder| folder == parent))
    })
}

/// If the user opens the app in the DMG file, this copies the app to a folder for apps and opens the
/// copy. It returns true if this process must end. If the user already has an app, this changes
/// nothing, because the DMG file can have an older version.
pub fn install() -> Result<bool, String> {
    let Some(program) = released_program().filter(|_| is_opened()) else {
        return Ok(false);
    };
    let folders = folders();
    // A second copy with the usual name would only confuse the user. The window tells what to do.
    if is_in(&original(&program), &folders) {
        return Ok(false);
    }
    let text = |error: io::Error| format!("cannot install Hilera.app: {}", reason(&error));
    let Some(app) = copy(&program, &folders).map_err(text)? else {
        return Ok(false);
    };
    // Without "-n", macOS shows this process again, because it has the same bundle ID.
    let mut open = Command::new("/usr/bin/open");
    run(open.arg("-n").arg(app)).map_err(text)?;
    Ok(true)
}

/// Copies the bundle of this program to the first folder that this user can change. It returns
/// `None` if one of the folders already has an app.
fn copy(program: &Path, folders: &[PathBuf]) -> io::Result<Option<PathBuf>> {
    let app = |folder: &PathBuf| folder.join("Hilera.app");
    if folders
        .iter()
        .any(|folder| fs::symlink_metadata(app(folder)).is_ok())
    {
        return Ok(None);
    }
    let source = app_of(program).expect("a bundle contains the program");
    let mut result = Ok(None);
    for folder in folders {
        // An interrupted copy must not look like an app.
        let draft = folder.join(format!(".Hilera-{}.app", process::id()));
        let mut ditto = Command::new("/usr/bin/ditto");
        // The user already allowed macOS to open this app. With the mark of a download, macOS would
        // ask again and start the copy from a hidden folder.
        let mut unmark = Command::new("/usr/bin/xattr");
        unmark.args(["-dr", "com.apple.quarantine"]).arg(&draft);
        let copied = fs::create_dir_all(folder)
            .and_then(|()| run(ditto.arg(source).arg(&draft)))
            .and_then(|()| run(&mut unmark))
            .and_then(|()| fs::rename(&draft, app(folder)));
        match copied {
            Ok(()) => return Ok(Some(app(folder))),
            Err(error) => {
                let _ = fs::remove_dir_all(&draft);
                result = Err(error);
            }
        }
    }
    result
}

pub(crate) fn run(command: &mut Command) -> io::Result<()> {
    let out = command.output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    Err(io::Error::other(text.trim().to_string()))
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
    fn the_command_of_a_release_uses_its_bundle() {
        let dir = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(dir.path()).unwrap();
        let program = dir.join(PROGRAM);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        File::create(&program).unwrap();
        let command = dir.join("hilera");
        symlink(&program, &command).unwrap();
        let folders = [dir];
        assert_eq!(find(&command, &folders).as_ref(), Some(&program));
        assert_eq!(find(&program, &folders), None, "it already runs");
    }

    #[test]
    fn the_app_installs_itself_in_the_first_folder_that_it_can_change() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let dir = fs::canonicalize(dir.path()).unwrap();
        let program = dir.join("dmg").join(PROGRAM);
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        fs::write(&program, "program").unwrap();
        let mut xattr = Command::new("/usr/bin/xattr");
        let mark = ["-w", "com.apple.quarantine", "0081;00000000;Safari;"];
        run(xattr.args(mark).arg(&program)).unwrap();

        let folders = [dir.join("system"), dir.join("home/Applications")];
        fs::create_dir(&folders[0]).unwrap();
        fs::set_permissions(&folders[0], fs::Permissions::from_mode(0o555)).unwrap();
        let app = folders[1].join("Hilera.app");
        assert_eq!(copy(&program, &folders).unwrap(), Some(app));
        let installed = folders[1].join(PROGRAM);
        assert_eq!(fs::read_to_string(&installed).unwrap(), "program");
        let marks = Command::new("/usr/bin/xattr").arg(&installed).output();
        let marks = String::from_utf8(marks.unwrap().stdout).unwrap();
        assert!(!marks.contains("quarantine"), "{marks}");
        assert_eq!(fs::read_dir(&folders[1]).unwrap().count(), 1);

        fs::write(&installed, "the version of the user").unwrap();
        assert_eq!(copy(&program, &folders).unwrap(), None);
        let text = fs::read_to_string(&installed).unwrap();
        assert_eq!(text, "the version of the user");
    }

    #[test]
    fn a_bundle_with_another_name_is_a_release_too() {
        for app in ["Hilera.app", "Hilera 2.app"] {
            let program = Path::new("/Applications")
                .join(app)
                .join("Contents/MacOS/Hilera");
            assert!(is_released(&program), "{app}");
            assert_eq!(original(&program), program);
        }
        for program in ["/src/target/release/hilera", "/a/b/Contents/MacOS/Hilera"] {
            assert!(!is_released(program.as_ref()), "{program}");
        }
    }

    #[test]
    fn a_program_in_the_hidden_folder_has_its_real_path() {
        // The paths that macOS 26 gives.
        let hidden = "/private/var/folders/g8/x/T/AppTranslocation/BF32732A/d/Hilera 2.app";
        let program = Path::new(hidden).join("Contents/MacOS/Hilera");
        let real = in_app(&program, "/Applications/Hilera 2.app".as_ref()).unwrap();
        let path = "/Applications/Hilera 2.app/Contents/MacOS/Hilera";
        assert_eq!(real, Path::new(path));
    }

    #[test]
    fn the_bundle_has_the_same_id() {
        let info = include_str!("../../../macos/Info.plist");
        assert!(info.contains(&format!("<string>{ID}</string>")));
    }
}
