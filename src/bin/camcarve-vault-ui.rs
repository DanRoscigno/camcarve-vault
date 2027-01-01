//! Launch the CAMCarve Vault web UI: `camcarve-vault-ui [FOLDER] [PORT] [--no-browser]`
//!
//! FOLDER is the directory of database files to manage (default: the current directory).
//! PORT defaults to 8717. The browser opens itself unless --no-browser is given; the server binds
//! to 127.0.0.1 only.

fn main() -> std::process::ExitCode {
    use std::path::PathBuf;
    use std::process::ExitCode;
    const USAGE: &str = "usage: camcarve-vault-ui [FOLDER] [PORT] [--no-browser]   (FOLDER: default the current directory; PORT: default 8717)";
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let before = args.len();
    args.retain(|a| a != "--no-browser");
    let open_browser = args.len() == before;
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    if args.len() > 2 {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    let dir = match args.first() {
        Some(d) => PathBuf::from(d),
        None => match std::env::current_dir() {
            Ok(d) => d,
            Err(e) => {
                eprintln!("camcarve-vault-ui: can't work out the current directory: {e}");
                return ExitCode::FAILURE;
            }
        },
    };
    let port = match args.get(1) {
        None => 8717,
        Some(p) => match p.parse::<u16>() {
            Ok(p) => p,
            Err(_) => {
                eprintln!("camcarve-vault-ui: '{p}' is not a port number\n{USAGE}");
                return ExitCode::from(2);
            }
        },
    };
    if let Err(e) = camcarve_vault::server::run(dir, port, open_browser) {
        eprintln!("camcarve-vault-ui: {e}");
        return ExitCode::FAILURE;
    }
    ExitCode::SUCCESS
}
