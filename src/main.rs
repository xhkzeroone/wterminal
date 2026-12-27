rust_i18n::i18n!("locales", fallback = "en");

/// Translate by key, returns `String` (`rust_i18n::t!` returns `Cow`).
macro_rules! tr {
    ($($t:tt)*) => { rust_i18n::t!($($t)*).into_owned() };
}

mod app;
mod boxdraw;
mod colors;
mod fonts;
mod handoff;
mod layout;
mod profiles;
mod pty;
mod session;
mod settings;
mod view;

/// `--take <socket>`: open with the tab torn off another window.
pub const TAKE_ARG: &str = "--take";
/// Always open a new window (otherwise the tab opens in the window used last).
pub const NEW_WINDOW_ARG: &str = "--new-window";
/// App id: Wayland app id, and the folder of the single-instance sockets.
pub const APP_ID: &str = "wterminal";

/// What a later `wterminal …` asks the open window for: one tab. Sent as `key:value` strings.
#[derive(Default)]
pub struct Launch {
    pub profile: Option<String>,
    pub cwd: Option<std::path::PathBuf>,
    pub command: Option<Vec<String>>,
}

impl Launch {
    pub fn encode(&self) -> Vec<String> {
        let mut v = vec![];
        if let Some(p) = &self.profile {
            v.push(format!("p:{p}"));
        }
        if let Some(d) = &self.cwd {
            v.push(format!("d:{}", d.to_string_lossy()));
        }
        for a in self.command.iter().flatten() {
            v.push(format!("e:{a}"));
        }
        v
    }

    pub fn decode(args: &[String]) -> Launch {
        let mut l = Launch::default();
        for a in args {
            if let Some(p) = a.strip_prefix("p:") {
                l.profile = Some(p.to_string());
            } else if let Some(d) = a.strip_prefix("d:") {
                l.cwd = Some(d.into());
            } else if let Some(e) = a.strip_prefix("e:") {
                l.command.get_or_insert_with(Vec::new).push(e.to_string());
            }
        }
        l
    }
}

fn usage() {
    println!(
        "wterminal {}\n\nUsage: wterminal [--new-window] [--profile NAME] [--working-directory DIR] [-e COMMAND [ARGS…]]\n\nWith a window open, the new tab opens in the window used last.\n\n      --new-window              open a new window\n  -p, --profile NAME            start with this profile (bash, zsh, fish… or a path)\n  -d, --working-directory DIR   start in DIR (default: the current directory)\n  -e, --command COMMAND…        run COMMAND instead of a shell (the rest of the line)",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> eframe::Result {
    let mut take = None;
    let mut new_window = false;
    let mut profile = None;
    let mut cwd = None;
    let mut command: Option<Vec<String>> = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str().unwrap_or("") {
            TAKE_ARG => take = args.next().map(std::path::PathBuf::from),
            NEW_WINDOW_ARG => new_window = true,
            "-p" | "--profile" => profile = args.next().map(|p| p.to_string_lossy().into_owned()),
            "-d" | "--working-directory" | "--workdir" => {
                cwd = args.next().map(std::path::PathBuf::from)
            }
            "-e" | "-x" | "--command" | "--" => {
                let rest: Vec<String> = args
                    .by_ref()
                    .map(|a| a.to_string_lossy().into_owned())
                    .collect();
                // one argument with spaces is a shell command line (`-e "vim notes.txt"`)
                command = match rest.as_slice() {
                    [] => None,
                    [one] if one.contains(char::is_whitespace) => {
                        Some(vec!["/bin/sh".into(), "-c".into(), one.clone()])
                    }
                    _ => Some(rest),
                };
            }
            "-h" | "--help" => {
                usage();
                return Ok(());
            }
            "--version" => {
                println!("wterminal {}", env!("CARGO_PKG_VERSION"));
                return Ok(());
            }
            _ => {}
        }
    }
    // started from a file manager or another program: open where it was started
    if cwd.is_none() && take.is_none() {
        cwd = std::env::current_dir()
            .ok()
            .filter(|d| d.as_os_str() != "/");
    }
    // a window is open: the tab opens there
    if !new_window && take.is_none() {
        let l = Launch {
            profile: profile.clone(),
            cwd: cwd.clone(),
            command: command.clone(),
        };
        if w11ui::instance::forward(APP_ID, &l.encode()) {
            return Ok(());
        }
    }
    let settings = settings::Settings::load();
    settings::init_language(&settings);
    let mut opts = w11ui::chrome::native_options("WTerminal", APP_ID, [960.0, 600.0]);
    // transparent surface, so the terminal background can be see-through (Settings › opacity)
    opts.viewport = opts
        .viewport
        .with_min_inner_size([420.0, 260.0])
        .with_transparent(true);
    eframe::run_native(
        APP_ID,
        opts,
        Box::new(move |cc| {
            Ok(Box::new(app::App::new(
                cc, settings, take, profile, cwd, command,
            )))
        }),
    )
}
