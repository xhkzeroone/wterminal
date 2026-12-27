//! Profiles: the shells listed in `/etc/shells` (one per program), the login shell `$SHELL`
//! first and default.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    /// Shown in the menu and used as the key in the settings ("bash", "zsh", "fish"…).
    pub name: String,
    pub program: String,
}

impl Profile {
    pub fn command(&self, cwd: Option<PathBuf>) -> crate::pty::Command {
        crate::pty::Command {
            program: self.program.clone(),
            args: vec![],
            login: true,
            cwd,
        }
    }
}

fn usable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    let name = p
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    if [
        "nologin",
        "false",
        "git-shell",
        "systemd-home-fallback-shell",
        "rbash",
    ]
    .contains(&name.as_str())
    {
        return false;
    }
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// All profiles; the first one is the login shell.
pub fn load() -> Vec<Profile> {
    let mut list: Vec<(PathBuf, Profile)> = vec![];
    fn add(list: &mut Vec<(PathBuf, Profile)>, path: &str) {
        let p = Path::new(path.trim());
        if !p.is_absolute() || !usable(p) {
            return;
        }
        let real = std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
        if list.iter().any(|(r, _)| *r == real) {
            return;
        }
        let mut name = p
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| path.to_owned());
        // two different programs with one name (e.g. /usr/bin/sh vs /usr/local/bin/sh)
        if list.iter().any(|(_, x)| x.name == name) {
            name = path.to_owned();
        }
        list.push((
            real,
            Profile {
                name,
                program: path.trim().to_owned(),
            },
        ));
    }
    if let Ok(sh) = std::env::var("SHELL") {
        add(&mut list, &sh);
    }
    if let Ok(text) = std::fs::read_to_string("/etc/shells") {
        for l in text.lines() {
            let l = l.trim();
            if !l.is_empty() && !l.starts_with('#') {
                add(&mut list, l);
            }
        }
    }
    if list.is_empty() {
        add(&mut list, "/bin/sh");
    }
    list.into_iter().map(|(_, p)| p).collect()
}
