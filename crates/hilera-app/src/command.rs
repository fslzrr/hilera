//! Adds the command `hilera` to the terminal, without a question or a password. The app of a release
//! contains the program, but a terminal does not look into apps. So the command is a link to the
//! program in `Hilera.app`, and an update of the app also updates the command.

use std::{
    env,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
    process::{self, Stdio},
};

use gpui::{App, Context, Entity, Global, prelude::*};
use hilera_core::{Paths, reason, say, sys};

use crate::bundle::{self, PROGRAM};

/// The folder of the link, in the home folder. A folder of the system needs a password.
const FOLDER: &str = ".local/bin";

/// Adds the folder to the end, so that it hides no other command.
const LINE: &str = r#"case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$PATH:$HOME/.local/bin" ;; esac # added by Hilera"#;

const FISH_LINE: &str = r#"contains -- "$HOME/.local/bin" $PATH; or set -gx PATH $PATH "$HOME/.local/bin" # added by Hilera"#;

/// What the window shows about the installation.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Hidden,
    /// The app is not in a folder for apps, for example because it runs from the DMG file and another
    /// version is installed.
    WrongFolder,
    /// The app is in a folder for apps, but it has this name in place of "Hilera".
    WrongName(String),
    /// The command is new.
    Installed,
    /// The command is new, but the user must add its folder to `PATH`.
    OtherShell,
    Failed(String),
}

impl State {
    pub(crate) fn message(&self) -> Option<String> {
        Some(match self {
            Self::Hidden => return None,
            Self::WrongFolder => "This copy of Hilera is not the installed one. To use it, quit Hilera, drag this copy to the Applications folder and open it there.".into(),
            Self::WrongName(name) => format!("This app has the name \"{name}\", so it cannot add the command \"hilera\". Quit Hilera and rename the app to \"Hilera\" in the Applications folder. If another Hilera is there, delete it first. Then open the app again."),
            Self::Installed => "Hilera and the command \"hilera\" are installed. Open a new terminal to use the command.".into(),
            Self::OtherShell => "The command \"hilera\" is in ~/.local/bin. Add this folder to the PATH of your shell to use the command.".into(),
            Self::Failed(error) => format!("The command \"hilera\" is not ready: {error}"),
        })
    }

    /// Shows the message if this copy of the app is the wrong one. Another copy already runs, and its
    /// window does not know about this copy. This process ends, so it has no window.
    pub(crate) fn alert(&self) {
        if !matches!(self, Self::WrongFolder | Self::WrongName(_)) {
            return;
        }
        let script =
            "on run {theMessage}\nactivate\ndisplay alert \"Hilera\" message theMessage\nend run";
        let mut alert = process::Command::new("/usr/bin/osascript");
        alert.args(["-e", script]).args(self.message());
        // `hilera dashboard` waits until the output closes, and the alert stays open for longer.
        alert.stdin(Stdio::null());
        alert.stdout(Stdio::null()).stderr(Stdio::null());
        if let Err(error) = alert.spawn() {
            say!("cannot show a message: {}", reason(&error));
        }
    }
}

pub struct Command {
    pub state: State,
}

struct Shared(Entity<Command>);
impl Global for Shared {}

impl Command {
    pub(crate) fn set(state: State, cx: &mut App) {
        let this = cx.new(|_| Self { state });
        cx.set_global(Shared(this));
    }

    pub fn global(cx: &App) -> Option<Entity<Self>> {
        Some(cx.try_global::<Shared>()?.0.clone())
    }

    pub fn hide(&mut self, cx: &mut Context<Self>) {
        self.state = State::Hidden;
        cx.notify();
    }
}

/// Adds the command if it is missing. Only the app of a release does this. A developer makes the link
/// by hand, and a test with its own queue must not change the shell.
pub fn install_here(paths: &Paths) -> State {
    let (Some(program), Some(home)) = (bundle::released_program(), env::home_dir()) else {
        return State::Hidden;
    };
    if !paths.is_default_queue() {
        return State::Hidden;
    }
    let shell = sys::login_shell().unwrap_or_default();
    // A link to the hidden folder of macOS would stop to work.
    let program = bundle::original(&program);
    install(&program, &bundle::folders(), &home, &shell)
}

fn install(program: &Path, folders: &[PathBuf], home: &Path, shell: &Path) -> State {
    let is_installed = |folder: &PathBuf| leads_to(&folder.join(PROGRAM), program);
    // A link to the DMG file would stop to work.
    if !folders.iter().any(is_installed) {
        let name = bundle::app_of(program).and_then(Path::file_stem);
        return match name {
            Some(name) if bundle::is_in(program, folders) => {
                State::WrongName(name.to_string_lossy().into())
            }
            _ => State::WrongFolder,
        };
    }
    let link = home.join(FOLDER).join("hilera");
    let is_new_link = match add_link(program, &link) {
        Ok(is_new) => is_new,
        Err(error) => {
            let reason = reason(&error);
            return State::Failed(format!("cannot make {}: {reason}", link.display()));
        }
    };
    let Some((file, line)) = startup_file(home, shell) else {
        return if is_new_link {
            State::OtherShell
        } else {
            State::Hidden
        };
    };
    match add_line(&file, line) {
        Ok(is_new) if is_new || is_new_link => State::Installed,
        Ok(_) => State::Hidden,
        Err(error) => State::Failed(format!(
            "cannot change {}: {}",
            file.display(),
            reason(&error)
        )),
    }
}

fn leads_to(link: &Path, program: &Path) -> bool {
    fs::canonicalize(link).is_ok_and(|target| target == program)
}

/// Returns true if it made or changed the link.
fn add_link(program: &Path, link: &Path) -> io::Result<bool> {
    if leads_to(link, program) {
        return Ok(false);
    }
    match fs::read_link(link) {
        // The app moved.
        Ok(target) if target.ends_with(PROGRAM) => fs::remove_file(link)?,
        Err(error) if error.kind() == io::ErrorKind::NotFound => {}
        _ => return Err(io::Error::other("another program has this name")),
    }
    if let Some(folder) = link.parent() {
        fs::create_dir_all(folder)?;
    }
    symlink(program, link)?;
    Ok(true)
}

/// The file that each new shell of this type reads, and the line for it.
fn startup_file(home: &Path, shell: &Path) -> Option<(PathBuf, &'static str)> {
    match shell.file_name()?.to_str()? {
        // Scripts read this file too.
        "zsh" => Some((home.join(".zshenv"), LINE)),
        // Bash reads only the first of these files that exists.
        "bash" => {
            let files = [".bash_profile", ".bash_login", ".profile"].map(|file| home.join(file));
            let first = files.iter().position(|file| file.exists()).unwrap_or(0);
            Some((files[first].clone(), LINE))
        }
        "fish" => Some((home.join(".config/fish/conf.d/hilera.fish"), FISH_LINE)),
        _ => None,
    }
}

/// Returns true if the line is new. Another line can already add the folder in many ways, and this
/// does not look for it, because the new line then does nothing.
fn add_line(file: &Path, line: &str) -> io::Result<bool> {
    match fs::read(file) {
        Ok(text) if String::from_utf8_lossy(&text).lines().any(|l| l == line) => return Ok(false),
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    if let Some(folder) = file.parent() {
        fs::create_dir_all(folder)?;
    }
    let mut file = OpenOptions::new().append(true).create(true).open(file)?;
    // The last line of the file can have no line end.
    file.write_all(format!("\n{line}\n").as_bytes())?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, os::unix::fs::PermissionsExt};

    struct Sample {
        _dir: tempfile::TempDir,
        home: PathBuf,
        folders: [PathBuf; 1],
        program: PathBuf,
        link: PathBuf,
    }

    impl Sample {
        fn new() -> Self {
            let dir = tempfile::tempdir().unwrap();
            let home = fs::canonicalize(dir.path()).unwrap();
            let folders = [home.join("Applications")];
            let program = folders[0].join(PROGRAM);
            fs::create_dir_all(program.parent().unwrap()).unwrap();
            fs::create_dir_all(home.join(FOLDER)).unwrap();
            File::create(&program).unwrap();
            let link = home.join(FOLDER).join("hilera");
            Self {
                _dir: dir,
                home,
                folders,
                program,
                link,
            }
        }

        fn install(&self, shell: &str) -> State {
            install(&self.program, &self.folders, &self.home, shell.as_ref())
        }

        fn read(&self, file: &str) -> String {
            fs::read_to_string(self.home.join(file)).unwrap()
        }
    }

    #[test]
    fn a_new_shell_finds_the_command() {
        for (shell, file) in [("/bin/zsh", ".zshenv"), ("/bin/bash", ".profile")] {
            let s = Sample::new();
            // This file has no line end.
            fs::write(s.home.join(file), "export OTHER=1").unwrap();
            assert_eq!(s.install(shell), State::Installed);
            let text = s.read(file);
            assert_eq!(s.install(shell), State::Hidden, "the second start");
            assert_eq!(s.read(file), text);

            let out = process::Command::new(shell)
                .args(["-lc", "echo $OTHER; command -v hilera; echo $PATH"])
                .env_clear()
                .env("HOME", &s.home)
                .env("PATH", "/usr/bin:/bin")
                .output()
                .unwrap();
            // The shell finds only a program that can run, so this looks at PATH.
            let out = String::from_utf8(out.stdout).unwrap();
            assert!(out.starts_with("1\n"), "{shell}: {out}");
            let folder = s.home.join(FOLDER);
            assert!(out.trim().ends_with(folder.to_str().unwrap()), "{out}");
        }
    }

    #[test]
    fn a_line_that_only_looks_like_the_folder_does_not_count() {
        let s = Sample::new();
        let line = "export CLAUDE_PATH=\"$HOME/.local/bin/claude\"\n";
        fs::write(s.home.join(".zshenv"), line).unwrap();
        assert_eq!(s.install("/bin/zsh"), State::Installed);
        assert_eq!(s.read(".zshenv"), format!("{line}\n{LINE}\n"));
    }

    #[test]
    fn a_link_to_an_app_that_moved_is_replaced() {
        let s = Sample::new();
        symlink(Path::new("/old").join(PROGRAM), &s.link).unwrap();
        assert_eq!(s.install("/bin/zsh"), State::Installed);
        assert!(leads_to(&s.link, &s.program));
    }

    #[test]
    fn another_program_with_the_same_name_stays() {
        let s = Sample::new();
        fs::write(&s.link, "other").unwrap();
        assert!(matches!(s.install("/bin/zsh"), State::Failed(_)));
        assert_eq!(s.read(".local/bin/hilera"), "other");

        fs::remove_file(&s.link).unwrap();
        symlink("/other/hilera", &s.link).unwrap();
        assert!(matches!(s.install("/bin/zsh"), State::Failed(_)));
        assert_eq!(fs::read_link(&s.link).unwrap(), Path::new("/other/hilera"));
    }

    #[test]
    fn an_app_outside_the_folders_for_apps_changes_nothing() {
        let mut s = Sample::new();
        s.folders = ["/no/folder".into()];
        assert_eq!(s.install("/bin/zsh"), State::WrongFolder);
        assert!(!s.link.exists() && !s.home.join(".zshenv").exists());
    }

    #[test]
    fn an_app_with_another_name_changes_nothing_and_gives_a_message() {
        let s = Sample::new();
        let program = s.folders[0].join("Hilera 2.app/Contents/MacOS/Hilera");
        fs::create_dir_all(program.parent().unwrap()).unwrap();
        File::create(&program).unwrap();
        // The app with the usual name can be there or not.
        for _ in 0..2 {
            let state = install(&program, &s.folders, &s.home, "/bin/zsh".as_ref());
            assert_eq!(state, State::WrongName("Hilera 2".into()));
            assert!(!s.link.exists() && !s.home.join(".zshenv").exists());
            let _ = fs::remove_dir_all(s.folders[0].join("Hilera.app"));
        }
    }

    /// The checks on GitHub have fish. Without fish, this test does nothing.
    #[test]
    fn a_new_fish_shell_finds_the_command() {
        let fish = |args: &[&str], home: &Path| {
            process::Command::new("fish")
                .args(args)
                .env_clear()
                .env("HOME", home)
                .env("PATH", "/opt/homebrew/bin:/usr/local/bin:/usr/bin:/bin")
                .output()
        };
        let s = Sample::new();
        if fish(&["--version"], &s.home).is_err() {
            assert!(env::var_os("CI").is_none(), "the checks need fish");
            eprintln!("fish is not installed");
            return;
        }
        fs::set_permissions(&s.program, fs::Permissions::from_mode(0o755)).unwrap();
        let find = |option| {
            let out = fish(&[option, "command -s hilera"], &s.home).unwrap();
            String::from_utf8(out.stdout).unwrap()
        };
        assert_eq!(find("-c"), "", "the command is not there before");
        assert_eq!(s.install("/opt/homebrew/bin/fish"), State::Installed);
        // The terminal starts a login shell. A script does not.
        for option in ["-c", "-lc"] {
            assert_eq!(find(option).trim(), s.link.to_str().unwrap(), "{option}");
        }
    }

    #[test]
    fn fish_gets_its_own_file() {
        let s = Sample::new();
        assert_eq!(s.install("/opt/homebrew/bin/fish"), State::Installed);
        let text = s.read(".config/fish/conf.d/hilera.fish");
        assert_eq!(text, format!("\n{FISH_LINE}\n"));
        assert_eq!(s.install("/opt/homebrew/bin/fish"), State::Hidden);
    }

    #[test]
    fn an_unknown_shell_gives_a_message_one_time() {
        let s = Sample::new();
        assert_eq!(s.install("/opt/nu"), State::OtherShell);
        assert_eq!(s.install("/opt/nu"), State::Hidden);
        assert!(leads_to(&s.link, &s.program));
    }

    #[test]
    fn the_login_shell_is_known() {
        assert!(sys::login_shell().is_some_and(|shell| shell.is_absolute()));
    }
}
