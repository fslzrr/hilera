//! Replaces `Hilera.app` with the app in the DMG file of a release.
//!
//! All files of an update are in a hidden folder beside the app, because macOS can swap two apps in
//! one step only on the same disk. The command `hilera` is a link into the app, and other programs
//! can use it at any time, so there must be no moment without an app.

use std::{
    fs,
    path::{Path, PathBuf},
    process::Command,
};

use hilera_core::reason;
use rustix::fs::{Access, CWD, RenameFlags, access, renameat_with};

use super::{Owner, Progress, Release, download};
use crate::bundle::{self, run};

/// Apple made the certificate of the new app for the developer of Hilera, and the app is Hilera. The
/// names of the fields are the ones that Apple gives to "Developer ID" certificates. The team ID alone
/// proves nothing, because everybody can write it into a signature.
const REQUIREMENT: &str = r#"=identifier "com.fslzrr.hilera" and anchor apple generic and certificate 1[field.1.2.840.113635.100.6.2.6] exists and certificate leaf[field.1.2.840.113635.100.6.1.13] exists and certificate leaf[subject.OU] = "96LNKVKKG5""#;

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

/// The hidden folder of an update.
fn work_folder(app: &Path) -> PathBuf {
    let name = app.file_name().unwrap_or_default().to_string_lossy();
    app.with_file_name(format!(".{name}-update"))
}

/// Removes the files of an update.
pub(super) fn clean(app: &Path) {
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
    let result = replace(app, release, REQUIREMENT, tell);
    clean(app);
    result
}

fn replace(
    app: &Path,
    release: &Release,
    requirement: &str,
    tell: &dyn Fn(Progress),
) -> Result<(), String> {
    let (address, size) = release.file.as_ref().ok_or("the release has no DMG file")?;
    clean(app);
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
    is_authentic(&new, requirement)?;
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

/// Makes sure that the app has the certificate of the developer, that Apple checked it and that nobody
/// changed it later.
fn is_authentic(new: &Path, requirement: &str) -> Result<(), String> {
    let mut codesign = Command::new("/usr/bin/codesign");
    codesign
        .args(["--verify", "--strict", "--deep", "--check-notarization"])
        .args(["-R", requirement])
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

    #[test]
    fn an_app_that_somebody_changed_is_not_authentic() {
        let s = Sample::new();
        fs::write(s.app.join(PROGRAM), "other").unwrap();
        assert!(is_authentic(&s.app, r#"=identifier "com.fslzrr.hilera""#).is_err());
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

    /// The tests have no certificate of Apple, so this has the steps after the signature.
    #[test]
    fn the_new_app_gets_the_place_of_the_old_one() {
        let s = Sample::new();
        let release = publish("2.0.0", "11.0");
        // An update that was interrupted.
        let work = work_folder(&s.app);
        fs::create_dir(&work).unwrap();
        fs::write(work.join("Hilera.dmg"), "old").unwrap();
        clean(&s.app);
        assert_eq!(s.files(), 1);

        fs::create_dir(&work).unwrap();
        let (address, size) = release.file.as_ref().unwrap();
        let file = work.join("Hilera.dmg");
        download(address, *size, &file, &|_| {}).unwrap();
        let new = work.join("Hilera.app");
        copy_from(&file, &work.join("dmg"), &new).unwrap();
        is_right_version(&new, &release).unwrap();
        renameat_with(CWD, &new, CWD, &s.app, RenameFlags::EXCHANGE).unwrap();
        clean(&s.app);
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
