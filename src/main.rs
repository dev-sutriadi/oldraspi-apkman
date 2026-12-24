//! rapk: a small graphical front end of apk for Raspberry Pi 1. Lists the packages of the Ruztpi
//! repository and of Alpine Linux, and installs, removes and upgrades them.

mod app;
mod data;
mod draw;
mod helper;
mod ruztpi;
mod x;

const HELP: &str = "\
rapk - Ruztpi APK Manager: pengelola paket apk / apk package manager

Usage: rapk
       rapk --help | --version";

/// The Indonesian or the English text, depending on the locale.
fn tr(id: &'static str, en: &'static str) -> &'static str {
    static ENGLISH: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let english = ENGLISH.get_or_init(|| {
        ["LC_ALL", "LC_MESSAGES", "LANG"]
            .iter()
            .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
            .is_some_and(|l| l.starts_with("en"))
    });
    if *english { en } else { id }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    match args.first().map(String::as_str) {
        None => {
            if let Err(e) = app::App::new().and_then(|mut a| a.run()) {
                eprintln!("rapk: {e}");
                std::process::exit(1);
            }
        }
        Some("--help" | "-h") => println!("{HELP}"),
        Some("--version" | "-V") => println!("rapk {}", env!("CARGO_PKG_VERSION")),
        Some("--helper") => std::process::exit(helper::main(&args[1..])),
        Some(_) => {
            eprintln!("rapk: unknown argument: {}\n\n{HELP}", args.join(" "));
            std::process::exit(2);
        }
    }
}
