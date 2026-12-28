//! Adds the command `hilera` to the terminal, without a question or a password. The app of a release
//! contains the program, but a terminal does not look into apps. So the command is a link to the
//! program in `Hilera.app`, and an update of the app also updates the command.

use std::{
    env,
    ffi::OsStr,
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::fs::symlink,
    path::{Path, PathBuf},
};

use gpui::{App, Context, Entity, Global, prelude::*};
use hilera_core::reason;

use crate::bundle::{self, PROGRAM};

/// The folder of the link, in the home folder. A folder of the system needs a password.
const FOLDER: &str = ".local/bin";

/// Adds the folder to the end, so that it hides no other command.
const LINE: &str = r#"case ":$PATH:" in *":$HOME/.local/bin:"*) ;; *) export PATH="$PATH:$HOME/.local/bin" ;; esac # added by Hilera"#;

/// What the window shows about the installation.
#[derive(Debug, Clone, PartialEq)]
pub enum State {
    Hidden,
    /// The app is not in a folder for apps, for example because it runs from the DMG file and another
    /// version is installed.
    WrongFolder,
    /// The command is new.
    Installed,
    Failed(String),
}

pub struct Command {
    pub state: State,
}

struct Shared(Entity<Command>);
impl Global for Shared {}

impl Command {
    /// Only the app of a release adds the command. A developer makes the link by hand.
    pub fn start(cx: &mut App) {
        let (Some(program), Some(home)) = (bundle::released_program(), env::home_dir()) else {
            return;
        };
        let shell = env::var_os("SHELL").unwrap_or_default();
        Self::set(install(&program, &bundle::folders(), &home, &shell), cx);
    }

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

fn install(program: &Path, folders: &[PathBuf], home: &Path, shell: &OsStr) -> State {
    let is_installed = |folder: &PathBuf| leads_to(&folder.join(PROGRAM), program);
    // A link to the DMG file would stop to work.
    if !folders.iter().any(is_installed) {
        return State::WrongFolder;
    }
    let link = home.join(FOLDER).join("hilera");
    let is_new_link = match add_link(program, &link) {
        Ok(is_new) => is_new,
        Err(error) => {
            let reason = reason(&error);
            return State::Failed(format!("cannot make {}: {reason}", link.display()));
        }
    };
    match add_to_path(home, shell) {
        Ok(is_new) if is_new || is_new_link => State::Installed,
        Ok(_) => State::Hidden,
        Err(error) => State::Failed(format!(
            "cannot add ~/{FOLDER} to the PATH of your shell: {}",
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

/// Returns true if it changed a file of the shell.
fn add_to_path(home: &Path, shell: &OsStr) -> io::Result<bool> {
    let shell = Path::new(shell).file_name().and_then(OsStr::to_str);
    // The files that the shell reads at its start. The first one gets the line.
    let files: &[&str] = match shell {
        // Scripts read this file too.
        Some("zsh") => &[".zshenv", ".zprofile", ".zshrc", ".zlogin"],
        // Bash reads only the first of these files that exists.
        Some("bash") => {
            let all = &[".bash_profile", ".bash_login", ".profile"];
            let first = all.iter().position(|file| home.join(file).exists());
            &all[first.unwrap_or(0)..][..1]
        }
        _ => return Err(io::Error::other("the app does not know this shell")),
    };
    for file in files {
        match fs::read(home.join(file)) {
            Ok(text) if has_folder(&String::from_utf8_lossy(&text)) => return Ok(false),
            Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
            _ => {}
        }
    }
    let path = home.join(files[0]);
    let mut file = OpenOptions::new().append(true).create(true).open(path)?;
    // The last line of the file can have no line end.
    file.write_all(format!("\n{LINE}\n").as_bytes())?;
    Ok(true)
}

/// Tells if a file of the shell already adds the folder to `PATH`.
fn has_folder(text: &str) -> bool {
    text.lines().any(|line| {
        let line = line.trim_start();
        !line.starts_with('#') && line.contains(FOLDER) && line.to_lowercase().contains("path")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{fs::File, process};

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
    fn a_folder_that_is_in_the_path_is_not_added_again() {
        let s = Sample::new();
        let line = "export PATH=\"$HOME/.local/bin:$PATH\"\n";
        fs::write(s.home.join(".zshrc"), line).unwrap();
        assert_eq!(s.install("/bin/zsh"), State::Installed);
        assert!(!s.home.join(".zshenv").exists());
        assert_eq!(s.read(".zshrc"), line);
        assert!(!has_folder("# export PATH=$HOME/.local/bin"));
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
    fn an_unknown_shell_gives_a_message() {
        let s = Sample::new();
        assert!(matches!(s.install("/opt/fish"), State::Failed(_)));
    }
}
