//! Replaces `Hilera.app` with the app in the DMG file of a release.
//!
//! All files of an update are in a hidden folder beside the app, because macOS can swap two apps in
//! one step only on the same disk. The command `hilera` is a link into the app, and other programs
//! can use it at any time, so there must be no moment without an app.

use std::{
    fs, io,
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Mutex, PoisonError},
    thread,
    time::{Duration, Instant},
};

use hilera_core::reason;
use rustix::{
    fs::{Access, CWD, RenameFlags, access, renameat_with},
    process::getuid,
};

use super::{Owner, Progress, Release, download};
use crate::bundle;

/// Apple made the certificate of the new app for the developer of Hilera and notarized the app, and the
/// app is Hilera. `make-dmg.sh` tests each release with the same file. The
/// names of the fields are the ones that Apple gives to "Developer ID" certificates. The team ID alone
/// proves nothing, because everybody can write it into a signature.
const REQUIREMENT: &str = include_str!("../../../../macos/update-requirement.txt");

/// How long one program of macOS can take. Without a limit, the window could show "Installs" forever.
const LIMIT: Duration = Duration::from_secs(300);

/// An update and the clean-up at the start of the app use the same folder.
static FOLDER: Mutex<()> = Mutex::new(());

/// The app of a release can replace itself if it is installed. A copy in another place, for example
/// in the DMG file, does not look for updates. `command` tells the user about such a copy.
pub(super) fn owner(program: &Path) -> Option<Owner> {
    let program = bundle::original(program);
    if !bundle::is_in(&program, &bundle::folders()) {
        return None;
    }
    let app = bundle::app_of(&program)?;
    let folders = ["/opt/homebrew/Caskroom", "/usr/local/Caskroom"].map(Path::new);
    Some(match cask(app, &folders) {
        Some(name) => Owner::Manager(format!("brew upgrade --cask {name}")),
        None => Owner::App(app.into()),
    })
}

/// The name of the package if Homebrew installed this app. Homebrew then has a link to the app in
/// `Caskroom/<name>/<version>`.
fn cask(app: &Path, folders: &[&Path]) -> Option<String> {
    let entries = |folder: &Path| fs::read_dir(folder).into_iter().flatten().flatten();
    let mut casks = folders.iter().flat_map(|folder| entries(folder));
    let cask = casks.find(|cask| {
        entries(&cask.path()).any(|version| {
            let link = version.path().join(app.file_name().unwrap_or_default());
            fs::read_link(link).is_ok_and(|target| target == app)
        })
    })?;
    cask.file_name().into_string().ok()
}

/// The hidden folder of an update. Another user of this Mac has another one, because nobody can delete
/// the files of another user.
fn work_folder(app: &Path) -> PathBuf {
    let name = app.file_name().unwrap_or_default().to_string_lossy();
    app.with_file_name(format!(".{name}-update-{}", getuid().as_raw()))
}

/// Removes the files of an update that was interrupted.
pub(super) fn clean(app: &Path) {
    let _guard = FOLDER.lock().unwrap_or_else(PoisonError::into_inner);
    remove_work(app);
}

fn remove_work(app: &Path) {
    let work = work_folder(app);
    if fs::symlink_metadata(&work).is_err() {
        return;
    }
    let mut detach = Command::new("/usr/bin/hdiutil");
    // This fails if the DMG file is not open, which is usual.
    let _ = run(detach.args(["detach", "-force"]).arg(work.join("dmg")));
    let _ = fs::remove_dir_all(work);
}

/// Installs the release in the place of this app. If it returns an error, the old app is still there.
pub(super) fn install(
    app: &Path,
    release: &Release,
    tell: &dyn Fn(Progress),
) -> Result<(), String> {
    install_checked(app, release, tell, &is_authentic)
}

/// The tests have no certificate of Apple, so they use another `check`.
fn install_checked(
    app: &Path,
    release: &Release,
    tell: &dyn Fn(Progress),
    check: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let _guard = FOLDER.lock().unwrap_or_else(PoisonError::into_inner);
    let result = replace(app, release, tell, check);
    remove_work(app);
    result
}

fn replace(
    app: &Path,
    release: &Release,
    tell: &dyn Fn(Progress),
    check: &dyn Fn(&Path) -> Result<(), String>,
) -> Result<(), String> {
    let (address, size) = release.file.as_ref().ok_or("the release has no DMG file")?;
    remove_work(app);
    let work = work_folder(app);
    // This comes before the download, so that the user does not wait for nothing. macOS needs the
    // second permission to move an app to another folder.
    let allowed = fs::create_dir(&work).and_then(|()| Ok(access(app, Access::WRITE_OK)?));
    allowed.map_err(|error| {
        let folder = app.parent().unwrap_or(app).display();
        format!("you cannot change the app in {folder} ({})", reason(&error))
    })?;
    let file = work.join("Hilera.dmg");
    download(address, *size, &file, &|percent| {
        tell(Progress::Downloads(percent));
    })?;

    tell(Progress::Installs);
    let new = work.join("Hilera.app");
    copy_from(&file, &work.join("dmg"), &new)?;
    check(&new)?;
    is_right_version(&new, release)?;
    // The new app gets the place of the old one and the old one gets the place of the new one.
    renameat_with(CWD, &new, CWD, app, RenameFlags::EXCHANGE)
        .map_err(|error| format!("cannot replace the app: {}", reason(&error.into())))
}

/// Copies the app out of the DMG file. `mount` is a new folder for the content of the file.
fn copy_from(file: &Path, mount: &Path, new: &Path) -> Result<(), String> {
    let failed = |error| format!("cannot open the DMG file: {}", reason(&error));
    fs::create_dir(mount).map_err(failed)?;
    let mut attach = Command::new("/usr/bin/hdiutil");
    attach
        .args(["attach", "-nobrowse", "-readonly", "-noautoopen"])
        .arg("-mountpoint")
        .args([mount, file]);
    run(&mut attach).map_err(failed)?;
    let mut ditto = Command::new("/usr/bin/ditto");
    run(ditto.arg(mount.join("Hilera.app")).arg(new))
        .map_err(|error| format!("cannot copy the new version: {}", reason(&error)))
}

/// Runs a program of macOS and stops it after `LIMIT`.
fn run(command: &mut Command) -> io::Result<()> {
    run_for(command, LIMIT)
}

fn run_for(command: &mut Command, limit: Duration) -> io::Result<()> {
    // These programs write at most a few lines, so the pipe never gets full.
    let command = command.stdin(Stdio::null()).stdout(Stdio::null());
    let mut child = command.stderr(Stdio::piped()).spawn()?;
    let start = Instant::now();
    while child.try_wait()?.is_none() {
        if start.elapsed() > limit {
            child.kill()?;
            child.wait()?;
            return Err(io::Error::other("macOS did not answer"));
        }
        thread::sleep(Duration::from_millis(20));
    }
    let out = child.wait_with_output()?;
    if out.status.success() {
        return Ok(());
    }
    let text = String::from_utf8_lossy(&out.stderr);
    Err(io::Error::other(text.trim().to_string()))
}

/// Makes sure that the app has the certificate of the developer, that Apple checked it and that nobody
/// changed it later.
fn is_authentic(new: &Path) -> Result<(), String> {
    let mut codesign = Command::new("/usr/bin/codesign");
    codesign
        .args(["--verify", "--strict", "--deep"])
        .args(["-R", &format!("={REQUIREMENT}")])
        .arg(new);
    run(&mut codesign).map_err(|error| {
        let text = reason(&error);
        let text = text.lines().next().unwrap_or_default();
        // The path of the hidden folder does not help the user.
        let text = text.trim_start_matches(&format!("{}: ", new.display()));
        format!("the new version does not have the signature of Hilera ({text})")
    })
}

/// The answer of GitHub is not signed, but the app is. So an old release cannot come back as a new one.
fn is_right_version(new: &Path, release: &Release) -> Result<(), String> {
    let found = info(new, "CFBundleShortVersionString")?;
    if found != release.version.to_string() {
        return Err(format!("the file has version {found}"));
    }
    let needed = info(new, "LSMinimumSystemVersion")?;
    let mut version = Command::new("/usr/bin/sw_vers");
    let system = output(version.arg("-productVersion"))?;
    if numbers(&system) < numbers(&needed) {
        return Err(format!("it needs macOS {needed}"));
    }
    Ok(())
}

fn numbers(version: &str) -> Vec<u32> {
    version.split('.').map_while(|n| n.parse().ok()).collect()
}

/// A value of `Info.plist`.
fn info(app: &Path, key: &str) -> Result<String, String> {
    let mut plutil = Command::new("/usr/bin/plutil");
    plutil
        .args(["-extract", key, "raw", "-o", "-"])
        .arg(app.join("Contents/Info.plist"));
    output(&mut plutil)
}

fn output(command: &mut Command) -> Result<String, String> {
    let failed = |text: String| format!("cannot read the version: {text}");
    let out = command.output().map_err(|error| failed(reason(&error)))?;
    if !out.status.success() {
        return Err(failed(String::from_utf8_lossy(&out.stderr).trim().into()));
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::update::{
        Version,
        tests::{release, serve},
    };
    use std::os::unix::fs::{PermissionsExt, symlink};

    struct Sample {
        _dir: tempfile::TempDir,
        folder: PathBuf,
        app: PathBuf,
    }

    const PROGRAM: &str = "Contents/MacOS/Hilera";

    /// An app with a local signature.
    fn make_app(app: &Path, version: &str, system: &str) {
        fs::create_dir_all(app.join("Contents/MacOS")).unwrap();
        fs::copy("/usr/bin/true", app.join(PROGRAM)).unwrap();
        let info = format!(
            r#"<plist version="1.0"><dict><key>CFBundleIdentifier</key><string>com.fslzrr.hilera</string><key>CFBundleExecutable</key><string>Hilera</string><key>CFBundlePackageType</key><string>APPL</string><key>CFBundleShortVersionString</key><string>{version}</string><key>LSMinimumSystemVersion</key><string>{system}</string></dict></plist>"#
        );
        fs::write(app.join("Contents/Info.plist"), info).unwrap();
        let mut codesign = Command::new("/usr/bin/codesign");
        run(codesign.args(["--force", "--sign", "-"]).arg(app)).unwrap();
    }

    impl Sample {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let folder = fs::canonicalize(dir.path()).unwrap().join("Applications");
            let app = folder.join("Hilera.app");
            make_app(&app, "0.0.1", "11.0");
            Self {
                _dir: dir,
                folder,
                app,
            }
        }

        fn version(&self) -> String {
            info(&self.app, "CFBundleShortVersionString").unwrap()
        }

        fn files(&self) -> usize {
            fs::read_dir(&self.folder).unwrap().count()
        }
    }

    /// A server with the DMG file of a release.
    fn publish(version: &str, system: &str) -> Release {
        let dir = tempfile::tempdir().unwrap();
        let content = dir.path().join("content");
        make_app(&content.join("Hilera.app"), version, system);
        let file = dir.path().join("a.dmg");
        let mut hdiutil = Command::new("/usr/bin/hdiutil");
        hdiutil
            .args(["create", "-volname", "Hilera test", "-srcfolder"])
            .args([&content, &file]);
        run(&mut hdiutil).unwrap();
        let file = fs::read(file).unwrap();
        let size = file.len();
        Release {
            version: Version::parse(version).unwrap(),
            file: Some((serve(file, size), size as u64)),
        }
    }

    #[test]
    fn a_wrong_signature_keeps_the_old_version() {
        let s = Sample::new();
        let error = install(&s.app, &publish("2.0.0", "11.0"), &|_| {}).unwrap_err();
        assert!(
            error.starts_with("the new version does not have the signature of Hilera ("),
            "{error}"
        );
        assert!(!error.contains(".Hilera.app-update"), "{error}");
        assert_eq!((s.version().as_str(), s.files()), ("0.0.1", 1));
    }

    /// codesign gives the same exit code for a wrong app as for a requirement with an error.
    #[test]
    fn the_requirement_has_no_error_and_needs_the_notarization() {
        let mut csreq = Command::new("/usr/bin/csreq");
        let text = output(csreq.args(["-r", &format!("={REQUIREMENT}"), "-t"])).unwrap();
        for part in [
            r#"identifier "com.fslzrr.hilera" and anchor apple generic"#,
            r#"certificate leaf[subject.OU] = "96LNKVKKG5""#,
        ] {
            assert!(text.contains(part), "{text}");
        }
        assert!(text.ends_with("and notarized"), "{text}");
        let id = format!("identifier \"{}\"", crate::bundle::ID);
        assert!(text.starts_with(&id));
    }

    #[test]
    fn a_program_that_does_not_end_gives_an_error() {
        let start = Instant::now();
        let mut sleep = Command::new("/bin/sleep");
        let error = run_for(sleep.arg("60"), Duration::from_millis(100)).unwrap_err();
        assert_eq!(error.to_string(), "macOS did not answer");
        assert!(start.elapsed() < Duration::from_secs(30));
    }

    #[test]
    fn the_version_in_the_app_counts() {
        let s = Sample::new();
        assert_eq!(is_right_version(&s.app, &release("0.0.1")), Ok(()));
        let error = is_right_version(&s.app, &release("2.0.0")).unwrap_err();
        assert_eq!(error, "the file has version 0.0.1");
        make_app(&s.app, "2.0.0", "999.1");
        let error = is_right_version(&s.app, &release("2.0.0")).unwrap_err();
        assert_eq!(error, "it needs macOS 999.1");
        assert!(numbers("26.10") > numbers("26.9.1"));
    }

    #[test]
    fn the_new_app_gets_the_place_of_the_old_one() {
        let s = Sample::new();
        // An update that was interrupted.
        let work = work_folder(&s.app);
        fs::create_dir(&work).unwrap();
        fs::write(work.join("Hilera.dmg"), "old").unwrap();
        clean(&s.app);
        assert_eq!(s.files(), 1);

        fs::create_dir(&work).unwrap();
        fs::write(work.join("Hilera.dmg"), "old").unwrap();
        let check = |new: &Path| {
            assert_eq!(s.version(), "0.0.1", "the old app is still there");
            assert_eq!(info(new, "CFBundleShortVersionString").unwrap(), "2.0.0");
            Ok(())
        };
        let release = publish("2.0.0", "11.0");
        install_checked(&s.app, &release, &|_| {}, &check).unwrap();
        assert_eq!((s.version().as_str(), s.files()), ("2.0.0", 1));

        // The release says 3.0.0, but the file has an old version.
        let mut old = publish("1.0.0", "11.0");
        old.version = Version::parse("3.0.0").unwrap();
        let error = install_checked(&s.app, &old, &|_| {}, &|_| Ok(())).unwrap_err();
        assert_eq!(error, "the file has version 1.0.0");
        assert_eq!((s.version().as_str(), s.files()), ("2.0.0", 1));
    }

    #[test]
    fn a_folder_without_permission_and_a_failed_download_keep_the_old_version() {
        let s = Sample::new();
        let error = install(&s.app, &release("2.0.0"), &|_| {}).unwrap_err();
        assert!(error.starts_with("the download failed: "), "{error}");
        assert_eq!((s.version().as_str(), s.files()), ("0.0.1", 1));

        let allow = |mode| {
            fs::set_permissions(&s.folder, fs::Permissions::from_mode(mode)).unwrap();
        };
        allow(0o555);
        let error = install(&s.app, &release("2.0.0"), &|_| {});
        allow(0o755);
        let folder = s.folder.display();
        let text = format!("you cannot change the app in {folder} (Permission denied)");
        assert_eq!(error, Err(text));
        assert_eq!((s.version().as_str(), s.files()), ("0.0.1", 1));
    }

    #[test]
    fn homebrew_has_a_link_to_its_app() {
        let s = Sample::new();
        let caskroom = s.folder.join("Caskroom");
        let version = caskroom.join("hilera-app/1.2.3");
        fs::create_dir_all(&version).unwrap();
        let folders = [Path::new("/no/folder"), &caskroom];
        assert_eq!(cask(&s.app, &folders), None);
        symlink(&s.app, version.join("Hilera.app")).unwrap();
        assert_eq!(cask(&s.app, &folders).as_deref(), Some("hilera-app"));
    }
}
