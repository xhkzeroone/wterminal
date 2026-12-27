//! Terminal fonts: the system monospace font (or the one chosen in Settings) in regular, bold,
//! italic and bold italic, with fallbacks for Nerd Font symbols and emoji.

use std::path::PathBuf;
use std::sync::Arc;

use egui::{FontData, FontFamily, FontId};

pub const REGULAR: &str = "term";
pub const BOLD: &str = "term-bold";
pub const ITALIC: &str = "term-italic";
pub const BOLD_ITALIC: &str = "term-bold-italic";

/// Which faces really exist (the others are drawn from the regular face: fake italics).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Faces {
    pub bold: bool,
    pub italic: bool,
    pub bold_italic: bool,
}

fn fc_match(pattern: &str) -> Option<(PathBuf, u32, String)> {
    let o = std::process::Command::new("fc-match")
        .args(["-f", "%{file}\n%{index}\n%{family[0]}", pattern])
        .output()
        .ok()?;
    let s = String::from_utf8_lossy(&o.stdout).into_owned();
    let mut it = s.lines();
    let file = PathBuf::from(it.next()?);
    let index = it.next().and_then(|i| i.trim().parse().ok()).unwrap_or(0);
    let family = it.next().unwrap_or("").to_owned();
    file.exists().then_some((file, index, family))
}

fn data(file: &PathBuf, index: u32) -> Option<FontData> {
    let bytes = std::fs::read(file).ok()?;
    let mut d = FontData::from_owned(bytes);
    d.index = index;
    Some(d)
}

/// A font with Nerd Font symbols (powerline, devicons) if one is installed.
fn nerd_symbols() -> Option<(PathBuf, u32)> {
    for p in ["Symbols Nerd Font Mono", "Symbols Nerd Font"] {
        if let Some((f, i, fam)) = fc_match(p) {
            if fam.contains("Nerd") {
                return Some((f, i));
            }
        }
    }
    let o = std::process::Command::new("fc-list")
        .args([":spacing=mono", "family", "file"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&o.stdout).into_owned();
    let mut best: Option<PathBuf> = None;
    for l in text.lines() {
        let Some((file, fam)) = l.split_once(": ") else {
            continue;
        };
        if fam.contains("Nerd Font Mono") && !file.contains("Bold") && !file.contains("Italic") {
            best = Some(PathBuf::from(file));
            if file.contains("Regular") {
                break;
            }
        }
    }
    best.map(|f| (f, 0))
}

/// Build the font definitions with our families added to `base` (the current definitions).
pub fn build(base: &egui::FontDefinitions, family: &str) -> (egui::FontDefinitions, Faces) {
    let mut defs = base.clone();
    let fam = if family.trim().is_empty() {
        "monospace".to_owned()
    } else {
        family.trim().to_owned()
    };
    let regular = fc_match(&fam);
    let mut faces = Faces::default();
    let add = |defs: &mut egui::FontDefinitions, key: &str, pattern: &str| -> Option<PathBuf> {
        let (file, index, _) = fc_match(pattern)?;
        let d = data(&file, index)?;
        defs.font_data.insert(key.to_owned(), Arc::new(d));
        Some(file)
    };
    let reg_file = add(&mut defs, "wt-regular", &fam);
    // fontconfig falls back to the nearest face (regular, bold) when there is no such face
    let bold_file = add(&mut defs, "wt-bold", &format!("{fam}:bold"));
    let italic_file = add(&mut defs, "wt-italic", &format!("{fam}:italic"));
    let bi_file = add(&mut defs, "wt-bold-italic", &format!("{fam}:bold:italic"));
    faces.bold = bold_file.is_some() && bold_file != reg_file;
    faces.italic = italic_file.is_some() && italic_file != reg_file;
    faces.bold_italic =
        bi_file.is_some() && bi_file != reg_file && bi_file != bold_file && bi_file != italic_file;
    let nerd = nerd_symbols().and_then(|(f, i)| data(&f, i));
    if let Some(n) = nerd {
        defs.font_data.insert("wt-nerd".into(), Arc::new(n));
    }
    // fallbacks: Nerd symbols, then egui's monospace chain (Hack, emoji…), then the UI font
    let mut tail: Vec<String> = vec![];
    if defs.font_data.contains_key("wt-nerd") {
        tail.push("wt-nerd".into());
    }
    for f in defs
        .families
        .get(&FontFamily::Monospace)
        .cloned()
        .unwrap_or_default()
    {
        if !tail.contains(&f) {
            tail.push(f);
        }
    }
    for f in defs
        .families
        .get(&FontFamily::Proportional)
        .cloned()
        .unwrap_or_default()
    {
        if !tail.contains(&f) {
            tail.push(f);
        }
    }
    let have_reg = regular.is_some() && defs.font_data.contains_key("wt-regular");
    for (name, key, real) in [
        (REGULAR, "wt-regular", true),
        (BOLD, "wt-bold", faces.bold),
        (ITALIC, "wt-italic", faces.italic),
        (BOLD_ITALIC, "wt-bold-italic", faces.bold_italic),
    ] {
        let mut chain = vec![];
        if real && defs.font_data.contains_key(key) {
            chain.push(key.to_owned());
        }
        if have_reg && !chain.iter().any(|c| c == "wt-regular") {
            chain.push("wt-regular".into());
        }
        chain.extend(tail.iter().cloned());
        defs.families.insert(FontFamily::Name(name.into()), chain);
    }
    (defs, faces)
}

pub fn ready(ctx: &egui::Context) -> bool {
    ctx.fonts(|f| {
        f.definitions()
            .families
            .contains_key(&FontFamily::Name(REGULAR.into()))
    })
}

pub fn font(size: f32, bold: bool, italic: bool, faces: Faces, ready: bool) -> (FontId, bool) {
    if !ready {
        return (FontId::monospace(size), italic);
    }
    let (name, fake) = match (bold, italic) {
        (false, false) => (REGULAR, false),
        (true, false) => (if faces.bold { BOLD } else { REGULAR }, false),
        (false, true) => (if faces.italic { ITALIC } else { REGULAR }, !faces.italic),
        (true, true) => {
            if faces.bold_italic {
                (BOLD_ITALIC, false)
            } else if faces.bold {
                (BOLD, true)
            } else {
                (REGULAR, true)
            }
        }
    };
    (FontId::new(size, FontFamily::Name(name.into())), fake)
}
