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

fn usage() {
    println!(
        "wterminal {}\n\nUsage: wterminal [--profile NAME] [--working-directory DIR]\n\n  -p, --profile NAME            start with this profile (bash, zsh, fish… or a path)\n  -d, --working-directory DIR   start in DIR",
        env!("CARGO_PKG_VERSION")
    );
}

fn main() -> eframe::Result {
    let mut take = None;
    let mut profile = None;
    let mut cwd = None;
    let mut args = std::env::args_os().skip(1);
    while let Some(a) = args.next() {
        match a.to_str().unwrap_or("") {
            TAKE_ARG => take = args.next().map(std::path::PathBuf::from),
            "-p" | "--profile" => profile = args.next().map(|p| p.to_string_lossy().into_owned()),
            "-d" | "--working-directory" => cwd = args.next().map(std::path::PathBuf::from),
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
    let settings = settings::Settings::load();
    settings::init_language(&settings);
    let mut opts = w11ui::chrome::native_options("WTerminal", "wterminal", [960.0, 600.0]);
    opts.viewport = opts.viewport.with_min_inner_size([420.0, 260.0]);
    eframe::run_native("wterminal", opts, Box::new(move |cc| Ok(Box::new(app::App::new(cc, settings, take, profile, cwd)))))
}
