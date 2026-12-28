//! Finds a newer release and installs it. This module has the parts that are the same on each
//! system: the question to GitHub, the download, the progress and the state for the window. `macos`
//! makes sure that the new app is authentic and replaces the old one.
//!
//! Jobs do not notice an update. Each process of `hilera` keeps the program that it started with.

#[cfg(target_os = "macos")]
mod macos;

use std::{
    env, fmt, fs,
    io::{self, Read},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    thread,
    time::{Duration, SystemTime},
};

use futures::{
    StreamExt,
    channel::{mpsc::unbounded, oneshot},
};
use gpui::{App, Context, Entity, Global, prelude::*};
use hilera_core::{Paths, reason, say};
use serde_json::Value;

/// The page of the newest release, for a person.
pub const PAGE: &str = "https://github.com/fslzrr/hilera/releases/latest";
const LATEST: &str = "https://api.github.com/repos/fslzrr/hilera/releases/latest";

/// How often the app asks GitHub.
const INTERVAL: Duration = Duration::from_secs(24 * 60 * 60);
/// How often the app looks at the clock. A timer can stop while the computer sleeps, so one timer for
/// the whole interval is not enough. The app also asks again after this time if it got no answer.
const TICK: Duration = Duration::from_secs(60 * 60);

/// The version of a release. All releases have three numbers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version([u32; 3]);

impl Version {
    fn parse(text: &str) -> Option<Self> {
        let mut parts = text.split('.');
        let mut part = || {
            let part = parts.next()?;
            // "+1" is a number for Rust.
            let is_number = part.bytes().all(|byte| byte.is_ascii_digit());
            part.parse().ok().filter(|_| is_number)
        };
        let version = Self([part()?, part()?, part()?]);
        parts.next().is_none().then_some(version)
    }

    pub fn current() -> Self {
        Self::parse(env!("CARGO_PKG_VERSION")).expect("Cargo.toml has a version with three numbers")
    }
}

impl fmt::Display for Version {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let [major, minor, patch] = self.0;
        write!(f, "{major}.{minor}.{patch}")
    }
}

/// A release on GitHub.
#[derive(Debug, Clone, PartialEq)]
pub struct Release {
    pub version: Version,
    /// The address and the size of the DMG file. Only macOS uses it.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    file: Option<(String, u64)>,
}

impl Release {
    fn read(answer: &str) -> Option<Self> {
        let answer: Value = serde_json::from_str(answer).ok()?;
        let version = Version::parse(answer["tag_name"].as_str()?.strip_prefix('v')?)?;
        let files = answer["assets"].as_array();
        let mut files = files.into_iter().flatten();
        let file = files.find(|file| file["name"] == "Hilera-macos-arm64.dmg");
        let file = file.and_then(|file| {
            let address = file["browser_download_url"].as_str()?;
            Some((address.to_string(), file["size"].as_u64()?))
        });
        Some(Self { version, file })
    }
}

/// Who can replace this program.
#[derive(Debug, Clone, PartialEq)]
pub enum Owner {
    /// The app itself. This is the path of the bundle.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    App(PathBuf),
    /// A package manager, with this command.
    Manager(String),
    /// The person who built it from source.
    Developer,
}

impl Owner {
    /// `None` if this copy of the app must not look for updates, for example in the DMG file.
    fn find() -> Option<Self> {
        let program = fs::canonicalize(env::current_exe().ok()?).ok()?;
        if let Some(formula) = formula(&program) {
            return Some(Self::Manager(format!("brew upgrade {formula}")));
        }
        #[cfg(target_os = "macos")]
        if crate::bundle::released_program().is_some() {
            return macos::owner(&program);
        }
        Some(Self::Developer)
    }
}

/// The name of the package if Homebrew built or downloaded this program. Homebrew keeps it in
/// `Cellar/<name>/<version>`, on each system.
fn formula(program: &Path) -> Option<&str> {
    let mut parts = program.iter();
    parts.find(|part| *part == "Cellar")?;
    parts.next()?.to_str()
}

#[derive(Debug, Clone, PartialEq)]
pub enum State {
    /// The app knows no newer version.
    Current,
    Available(Release),
    /// The part that is complete, in percent.
    Downloads(Release, u64),
    Installs(Release),
    Failed(Release, String),
}

/// The message of a thread that updates the app.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
enum Progress {
    Downloads(u64),
    Installs,
}

pub struct Updates {
    pub state: State,
    pub owner: Owner,
    /// This file exists if the user does not want that the app contacts GitHub.
    off: PathBuf,
    /// The time of the last answer of GitHub.
    asked: Option<SystemTime>,
    is_asking: bool,
}

struct Shared(Entity<Updates>);
impl Global for Shared {}

impl Updates {
    /// Looks for a new release now and then one time per day. Only the app of the usual queue does
    /// this, so that a test never contacts GitHub and never replaces the app.
    pub fn start(paths: &Paths, cx: &mut App) {
        if !paths.is_default_queue() {
            return;
        }
        let Some(owner) = Owner::find() else {
            return;
        };
        #[cfg(target_os = "macos")]
        if let Owner::App(app) = owner.clone() {
            // An update that the user interrupted can leave files. This app has the lock of the
            // queue, so no other update of this user runs.
            thread::spawn(move || macos::clean(&app));
        }
        let this = cx.new(|cx| {
            cx.spawn(async move |this, cx| {
                loop {
                    if this.update(cx, Self::look).is_err() {
                        return;
                    }
                    cx.background_executor().timer(TICK).await;
                }
            })
            .detach();
            Self::new(owner, paths.dir.with_file_name("updates-off"))
        });
        cx.set_global(Shared(this));
    }

    fn new(owner: Owner, off: PathBuf) -> Self {
        Self {
            state: State::Current,
            owner,
            off,
            asked: None,
            is_asking: false,
        }
    }

    /// `None` if this app does not look for updates.
    pub fn global(cx: &App) -> Option<Entity<Self>> {
        Some(cx.try_global::<Shared>()?.0.clone())
    }

    /// Uses this state and never contacts GitHub.
    #[cfg(test)]
    pub fn set(state: State, owner: Owner, off: PathBuf, cx: &mut App) {
        let this = cx.new(|_| Self {
            state,
            is_asking: true,
            ..Self::new(owner, off)
        });
        cx.set_global(Shared(this));
    }

    pub fn is_on(&self) -> bool {
        !self.off.exists()
    }

    /// Turns the search for updates on or off. The choice stays after the app ends.
    pub fn toggle(&mut self, cx: &mut Context<Self>) {
        let result = if self.is_on() {
            fs::write(&self.off, "")
        } else {
            fs::remove_file(&self.off)
        };
        if let Err(error) = result {
            say!("cannot change {}: {}", self.off.display(), reason(&error));
        }
        if self.is_on() {
            self.asked = None;
            self.look(cx);
        } else if !self.is_busy() {
            self.state = State::Current;
        }
        cx.notify();
    }

    /// Asks GitHub if the last answer is old. Without an answer, nothing changes and the user sees no
    /// error, because the app works without a network too.
    fn look(&mut self, cx: &mut Context<Self>) {
        let is_new = |time: SystemTime| time.elapsed().is_ok_and(|age| age < INTERVAL);
        if self.is_asking || !self.is_on() || self.asked.is_some_and(is_new) {
            return;
        }
        self.is_asking = true;
        let (sender, answer) = oneshot::channel();
        thread::spawn(move || {
            let _ = sender.send(ask(LATEST));
        });
        cx.spawn(async move |this, cx| {
            let answer = answer.await.ok().flatten();
            let _ = this.update(cx, |this, cx| {
                this.is_asking = false;
                if let Some(release) = answer {
                    this.asked = Some(SystemTime::now());
                    this.found(release, cx);
                }
            });
        })
        .detach();
    }

    fn found(&mut self, release: Release, cx: &mut Context<Self>) {
        // The user can turn the search off while the app waits for the answer.
        if self.is_busy() || !self.is_on() {
            return;
        }
        // The message of a failed update stays until the user closes it.
        if matches!(&self.state, State::Failed(old, _) if *old == release) {
            return;
        }
        // A new release has no DMG file for a moment if somebody makes it by hand.
        let is_complete = !matches!(self.owner, Owner::App(_)) || release.file.is_some();
        self.state = if release.version > Version::current() && is_complete {
            State::Available(release)
        } else {
            State::Current
        };
        cx.notify();
    }

    fn is_busy(&self) -> bool {
        matches!(self.state, State::Downloads(..) | State::Installs(_))
    }

    /// Hides the message of a failed update. The button stays.
    pub fn dismiss(&mut self, cx: &mut Context<Self>) {
        if let State::Failed(release, _) = &self.state {
            self.state = State::Available(release.clone());
            cx.notify();
        }
    }

    /// Downloads and installs the new version, and opens it. If a step fails, the old version stays.
    pub fn install(&mut self, cx: &mut Context<Self>) {
        let (State::Available(release) | State::Failed(release, _)) = &self.state else {
            return;
        };
        let (Owner::App(app), release) = (self.owner.clone(), release.clone()) else {
            return;
        };
        self.state = State::Downloads(release.clone(), 0);
        cx.notify();
        let (sender, mut progress) = unbounded();
        let (done, result) = oneshot::channel();
        let (target, wanted) = (app.clone(), release.clone());
        thread::spawn(move || {
            let tell = |step| {
                let _ = sender.unbounded_send(step);
            };
            let _ = done.send(install(&target, &wanted, &tell));
        });
        cx.spawn(async move |this, cx| {
            while let Some(step) = progress.next().await {
                let release = release.clone();
                let _ = this.update(cx, |this, cx| {
                    this.state = match step {
                        Progress::Downloads(percent) => State::Downloads(release, percent),
                        Progress::Installs => State::Installs(release),
                    };
                    cx.notify();
                });
            }
            let result = result
                .await
                .unwrap_or_else(|_| Err("the app has an error".into()));
            match result {
                Ok(()) => cx.update(|cx| crate::restart(app, cx)),
                Err(error) => {
                    say!("cannot update to {}: {error}", release.version);
                    let _ = this.update(cx, |this, cx| {
                        this.state = State::Failed(release, error);
                        cx.notify();
                    });
                }
            }
        })
        .detach();
    }
}

#[cfg(target_os = "macos")]
use macos::install;

/// There is no release for this system yet, so `Owner::App` does not exist here.
#[cfg(not(target_os = "macos"))]
fn install(_: &Path, _: &Release, _: &dyn Fn(Progress)) -> Result<(), String> {
    Err("there is no release for this system".into())
}

fn ask(address: &str) -> Option<Release> {
    let out = curl(address).args(["--max-time", "60"]).output().ok()?;
    let answer = out.status.success().then_some(out.stdout)?;
    Release::read(&String::from_utf8(answer).ok()?)
}

/// `curl` is a part of macOS, and most Linux systems have it. So hilera needs no library for HTTPS.
fn curl(address: &str) -> Command {
    let program = if cfg!(target_os = "macos") {
        "/usr/bin/curl"
    } else {
        "curl"
    };
    // A test has a server without a certificate.
    let protocol = if cfg!(test) { "=http" } else { "=https" };
    let mut curl = Command::new(program);
    // "--disable" must be first. The configuration file of the user can change the output.
    curl.args(["--disable", "--silent", "--show-error", "--fail"])
        .args(["--location", "--proto", protocol, "--proto-redir", protocol])
        .args(["--connect-timeout", "30", "--user-agent", "hilera"])
        .arg(address)
        .stdin(Stdio::null());
    curl
}

/// Downloads a file with this size. `tell` gets the part that is complete, in percent.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
fn download(address: &str, size: u64, file: &Path, tell: &dyn Fn(u64)) -> Result<(), String> {
    let failed = |text: &str| format!("the download failed: {text}");
    let mut curl = curl(address);
    // The download stops if it gets almost no data for 30 seconds.
    curl.args(["--speed-limit", "1000", "--speed-time", "30"])
        .args(["--max-filesize", &size.to_string(), "--output"])
        .arg(file)
        .stderr(Stdio::piped());
    let text = |error: io::Error| failed(&reason(&error));
    let mut child = curl.spawn().map_err(text)?;
    let status = loop {
        if let Some(status) = child.try_wait().map_err(text)? {
            break status;
        }
        let done = file.metadata().map_or(0, |file| file.len());
        tell(done * 100 / size.max(1));
        thread::sleep(Duration::from_millis(200));
    };
    if !status.success() {
        let mut error = String::new();
        if let Some(mut out) = child.stderr.take() {
            let _ = out.read_to_string(&mut error);
        }
        // For example "curl: (6) Could not resolve host: github.com".
        let error = error.trim();
        return Err(failed(
            error.split_once(") ").map_or(error, |(_, text)| text),
        ));
    }
    match file.metadata() {
        Ok(file) if file.len() == size => Ok(()),
        _ => Err(failed("the file is not complete")),
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::{
        cell::RefCell,
        io::Write,
        net::{Shutdown, TcpListener},
    };

    pub(crate) fn release(version: &str) -> Release {
        Release {
            version: Version::parse(version).unwrap(),
            file: Some(("http://127.0.0.1:1/".into(), 1)),
        }
    }

    /// A server that gives one answer and then closes the connection. The answer says that it has
    /// `size` bytes.
    pub(crate) fn serve(body: Vec<u8>, size: usize) -> String {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let address = format!("http://{}/file", listener.local_addr().unwrap());
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let head =
                format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
            let _ = stream.write_all(head.as_bytes());
            let _ = stream.write_all(&body);
            let _ = stream.shutdown(Shutdown::Write);
        });
        address
    }

    #[test]
    fn versions_have_three_numbers_and_an_order() {
        let version = |text| Version::parse(text);
        assert!(version("0.10.0") > version("0.9.9"));
        assert!(version("1.0.0") > version("0.99.0"));
        assert_eq!(version("1.2.3").unwrap().to_string(), "1.2.3");
        for text in ["", "1.2", "1.2.3.4", "1.2.x", "1.2.+3", "1.2.", "1.2.3-rc1"] {
            assert_eq!(version(text), None, "{text}");
        }
        Version::current();
    }

    #[test]
    fn the_answer_of_github_has_the_version_and_the_file() {
        let answer = r#"{"tag_name": "v1.2.3", "assets": [
            {"name": "SHA256SUMS", "size": 89, "browser_download_url": "https://x/SHA256SUMS"},
            {"name": "Hilera-macos-arm64.dmg", "size": 7, "browser_download_url": "https://x/a.dmg"}]}"#;
        let found = ask(&serve(answer.into(), answer.len())).unwrap();
        assert_eq!(found.version.to_string(), "1.2.3");
        assert_eq!(found.file, Some(("https://x/a.dmg".into(), 7)));

        let without = Release::read(r#"{"tag_name": "v1.2.3", "assets": []}"#).unwrap();
        assert_eq!(without.file, None);
        for answer in ["", "{}", r#"{"tag_name": "nightly"}"#] {
            assert_eq!(Release::read(answer), None, "{answer}");
        }
        assert_eq!(ask("http://127.0.0.1:1/"), None, "there is no network");
    }

    #[test]
    fn an_interrupted_download_gives_an_error() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("file");
        let steps = RefCell::new(Vec::new());
        let load = |address: &str| {
            download(address, 1000, &file, &|percent| {
                steps.borrow_mut().push(percent);
            })
        };
        assert_eq!(load(&serve(vec![1; 1000], 1000)), Ok(()));
        assert!(steps.borrow().iter().all(|percent| *percent <= 100));
        assert_eq!(fs::read(&file).unwrap(), [1; 1000]);

        let error = load(&serve(vec![1; 400], 1000)).unwrap_err();
        assert!(error.starts_with("the download failed: "), "{error}");
        assert!(!error.contains("curl"), "{error}");
        let error = load(&serve(vec![1; 400], 400)).unwrap_err();
        assert_eq!(error, "the download failed: the file is not complete");
        assert!(load("http://127.0.0.1:1/").is_err());
    }

    #[test]
    fn a_program_of_homebrew_has_the_name_of_its_package() {
        let path = "/opt/homebrew/Cellar/hilera/1.2.3/bin/hilera";
        assert_eq!(formula(path.as_ref()), Some("hilera"));
        assert_eq!(formula("/usr/local/bin/hilera".as_ref()), None);
    }

    #[test]
    fn only_a_newer_release_changes_the_state() {
        let cx = gpui::TestAppContext::single();
        let dir = tempfile::tempdir().unwrap();
        let off = dir.path().join("updates-off");
        cx.update(|cx| {
            Updates::set(State::Current, Owner::App("/a.app".into()), off.clone(), cx);
            let updates = Updates::global(cx).unwrap();
            updates.update(cx, |this, cx| {
                this.found(release(env!("CARGO_PKG_VERSION")), cx);
                assert_eq!(this.state, State::Current);
                this.found(release("0.0.1"), cx);
                assert_eq!(this.state, State::Current, "an old release");
                let new = release("999.0.0");
                let mut empty = new.clone();
                empty.file = None;
                this.found(empty, cx);
                assert_eq!(this.state, State::Current, "it has no file");
                this.found(new.clone(), cx);
                assert_eq!(this.state, State::Available(new.clone()));

                this.state = State::Failed(new.clone(), "no".into());
                this.found(new.clone(), cx);
                assert!(matches!(this.state, State::Failed(..)), "the user reads it");
                this.dismiss(cx);
                assert_eq!(this.state, State::Available(new.clone()));

                this.toggle(cx);
                assert!(off.exists() && !this.is_on());
                assert_eq!(this.state, State::Current);
                this.found(new.clone(), cx);
                assert_eq!(this.state, State::Current, "a late answer");
                this.toggle(cx);
                assert!(!off.exists() && this.is_on());
            });
        });
    }
}
