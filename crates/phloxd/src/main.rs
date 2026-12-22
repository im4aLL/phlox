//! Entry point for the `phloxd` sidecar daemon binary.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use phloxd::{parse_port, DaemonConfig, DaemonConfigOverrides, DaemonServer};

/// Parsed CLI options for `phloxd`.
struct CliArgs {
    overrides: DaemonConfigOverrides,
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
        overrides: DaemonConfigOverrides::default(),
        show_help: false,
        show_version: false,
    };

    while let Some(arg) = iter.next() {
        match arg.as_str() {
            "--socket" | "-s" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.socket_path = Some(PathBuf::from(value));
            }
            "--data-dir" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.phlox_dir = Some(PathBuf::from(value));
            }
            "--db" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.db_path = Some(PathBuf::from(value));
            }
            "--runtimes-dir" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.runtimes_dir = Some(PathBuf::from(value));
            }
            "--http-port" => {
                let value = next_value(&mut iter, &arg)?;
                let port = parse_port("--http-port", &value).map_err(|err| err.to_string())?;
                parsed.overrides.http_port = Some(port);
            }
            "--https-port" => {
                let value = next_value(&mut iter, &arg)?;
                let port = parse_port("--https-port", &value).map_err(|err| err.to_string())?;
                parsed.overrides.https_port = Some(port);
            }
            "--caddy-admin" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.caddy_admin_addr = Some(value);
            }
            "--apache-port" => {
                let value = next_value(&mut iter, &arg)?;
                let port = parse_port("--apache-port", &value).map_err(|err| err.to_string())?;
                parsed.overrides.apache_port = Some(port);
            }
            "--nginx-port" => {
                let value = next_value(&mut iter, &arg)?;
                let port = parse_port("--nginx-port", &value).map_err(|err| err.to_string())?;
                parsed.overrides.nginx_port = Some(port);
            }
            "--dns-addr" => {
                let value = next_value(&mut iter, &arg)?;
                parsed.overrides.dns_addr = Some(value);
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

/// Reads the required argument value following `flag`.
fn next_value<I>(iter: &mut I, flag: &str) -> Result<String, String>
where
    I: Iterator<Item = String>,
{
    iter.next()
        .ok_or_else(|| format!("missing value for {flag}"))
}

/// Prints brief CLI usage information for `phloxd`.
fn print_usage() {
    println!("phloxd {}", env!("CARGO_PKG_VERSION"));
    println!(
        "Usage: phloxd [--socket <path>] [--data-dir <path>] [--db <path>] [--runtimes-dir <path>] [--http-port <port>] [--https-port <port>] [--caddy-admin <addr>] [--apache-port <port>] [--nginx-port <port>] [--dns-addr <addr>]"
    );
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

    let config = DaemonConfig::resolve(args.overrides).map_err(|err| err.to_string())?;
    let server = DaemonServer::bind_with_config(config).map_err(|err| err.to_string())?;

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
