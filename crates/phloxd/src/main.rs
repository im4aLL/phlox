//! Entry point for the `phloxd` sidecar daemon binary.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use phlox_core::paths::resolve_socket_path;
use phloxd::DaemonServer;

/// Parsed CLI options for `phloxd`.
struct CliArgs {
    socket_path: Option<PathBuf>,
    show_help: bool,
    show_version: bool,
}

/// Parses command-line arguments passed to `phloxd`.
fn parse_args<I>(args: I) -> Result<CliArgs, String>
where
    I: IntoIterator<Item = String>,
{
    let mut iter = args.into_iter().skip(1);
    let mut parsed = CliArgs {
        socket_path: None,
        show_help: false,
        show_version: false,
    };

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--socket" | "-s" => {
                let value = iter
                    .next()
                    .ok_or_else(|| format!("missing value for {arg}"))?;
                parsed.socket_path = Some(PathBuf::from(value));
            }
            "--help" | "-h" => {
                parsed.show_help = true;
            }
            "--version" | "-V" => {
                parsed.show_version = true;
            }
            unknown => {
                return Err(format!("unknown argument: {unknown}"));
            }
        }
    }

    Ok(parsed)
}

/// Prints brief CLI usage information for `phloxd`.
fn print_usage() {
    println!("phloxd {}", env!("CARGO_PKG_VERSION"));
    println!("Usage: phloxd [--socket <path>]");
}

/// Runs the `phloxd` daemon until interrupted or asked to shut down via IPC.
fn run() -> Result<(), String> {
    let args = parse_args(std::env::args())?;

    if args.show_help {
        print_usage();
        return Ok(());
    }

    if args.show_version {
        println!("phloxd {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }

    let socket_path =
        resolve_socket_path(args.socket_path).map_err(|err| err.to_string())?;
    let server = DaemonServer::bind(socket_path).map_err(|err| err.to_string())?;

    let shutdown_flag = Arc::new(AtomicBool::new(false));
    let signal_flag = Arc::clone(&shutdown_flag);

    ctrlc::set_handler(move || {
        signal_flag.store(true, Ordering::SeqCst);
    })
    .map_err(|err| format!("failed to install signal handler: {err}"))?;

    server.run(shutdown_flag).map_err(|err| err.to_string())
}

/// Process entry point for `phloxd`.
fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("phloxd error: {err}");
            ExitCode::FAILURE
        }
    }
}
