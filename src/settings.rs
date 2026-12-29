//! User preferences, shared by all windows (`~/.config/wterminal/settings.json`).

use std::path::PathBuf;

use serde::{Deserialize, Serialize};

use crate::colors::SchemeChoice;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum Cursor {
    #[default]
    Bar,
    Block,
    Underline,
}

impl Cursor {
    pub fn shape(self) -> alacritty_terminal::vte::ansi::CursorShape {
        use alacritty_terminal::vte::ansi::CursorShape;
        match self {
            Cursor::Bar => CursorShape::Beam,
            Cursor::Block => CursorShape::Block,
            Cursor::Underline => CursorShape::Underline,
        }
    }
}

#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(default)]
pub struct Settings {
    /// Language code; empty = from the environment.
    pub language: String,
    /// Name of the default profile; empty = the login shell (`$SHELL`).
    pub default_profile: String,
    /// Font family (fontconfig); empty = the system monospace font.
    pub font_family: String,
    pub font_size: f32,
    pub scheme: SchemeChoice,
    pub cursor: Cursor,
    pub cursor_blink: bool,
    pub scrollback: usize,
    /// Ask before closing a tab, pane or window while a program is running in it.
    pub confirm_close: bool,
    /// Copy the selection as soon as the mouse button is released.
    pub copy_on_select: bool,
    /// New tabs and panes open in the working directory of the current one.
    pub inherit_cwd: bool,
    /// Opacity of the terminal background, in percent (the tab strip stays opaque).
    pub opacity: u8,
    /// Background and text over the color scheme (sRGB); `None` = the scheme's.
    pub bg: Option<[u8; 3]>,
    pub fg: Option<[u8; 3]>,
}

impl Default for Settings {
    fn default() -> Self {
        Settings {
            language: String::new(),
            default_profile: String::new(),
            font_family: String::new(),
            font_size: 14.0,
            scheme: SchemeChoice::Auto,
            cursor: Cursor::Bar,
            cursor_blink: true,
            scrollback: 10_000,
            confirm_close: true,
            copy_on_select: false,
            inherit_cwd: true,
            opacity: 100,
            bg: None,
            fg: None,
        }
    }
}

fn path() -> PathBuf {
    w11ui::xdg::config_home()
        .join("wterminal")
        .join("settings.json")
}

impl Settings {
    pub fn load() -> Self {
        std::fs::read(path())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self) {
        let p = path();
        let _ = std::fs::create_dir_all(p.parent().unwrap());
        if let Ok(s) = serde_json::to_string_pretty(self) {
            let tmp = p.with_extension("json.tmp");
            if std::fs::write(&tmp, s).is_ok() {
                let _ = std::fs::rename(&tmp, &p);
            }
        }
    }

    /// Modification time of the file, to pick up changes made by another window.
    pub fn stamp() -> Option<std::time::SystemTime> {
        std::fs::metadata(path()).and_then(|m| m.modified()).ok()
    }

    pub fn session_options(&self) -> crate::session::Options {
        crate::session::Options {
            scrollback: self.scrollback.min(1_000_000),
            cursor: self.cursor.shape(),
            blink: self.cursor_blink,
        }
    }
}

pub fn init_language(s: &Settings) {
    let codes: Vec<&str> = w11ui::i18n::LANGUAGES.iter().map(|(c, _)| *c).collect();
    let lang = if codes.contains(&s.language.as_str()) {
        s.language.clone()
    } else {
        w11ui::i18n::detect(&codes)
    };
    w11ui::i18n::set(&lang);
}

/// Monospace font families known to fontconfig, sorted, without duplicates.
pub fn mono_families() -> Vec<String> {
    let out = std::process::Command::new("fc-list")
        .args([":spacing=mono", "family"])
        .output();
    let mut v: Vec<String> = match out {
        Ok(o) => String::from_utf8_lossy(&o.stdout)
            .lines()
            .filter_map(|l| l.split(',').next())
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .collect(),
        Err(_) => vec![],
    };
    v.sort_by_key(|s| s.to_lowercase());
    v.dedup();
    v
}
