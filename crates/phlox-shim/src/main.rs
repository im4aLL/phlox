//! Scaffold binary for Phlox CLI shims (`php`, `composer`, `mysql`, `psql`).

use std::process::ExitCode;

use phlox_core::paths::default_phlox_dir;

/// Prints scaffold version and usage information for `phlox-shim`.
fn print_info() {
    let phlox_dir = default_phlox_dir()
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.phlox".to_string());

    println!("phlox-shim {}", env!("CARGO_PKG_VERSION"));
    println!("Phlox home directory: {phlox_dir}");
    println!("CLI shim runtime resolution will be implemented in PHX-015.");
}

/// Process entry point for the `phlox-shim` scaffold binary.
fn main() -> ExitCode {
    let first_arg = std::env::args().nth(1);

    if matches!(first_arg.as_deref(), Some("--version" | "-V")) {
        println!("phlox-shim {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }

    print_info();
    ExitCode::SUCCESS
}
