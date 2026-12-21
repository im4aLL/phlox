//! Standalone multi-call CLI shim for `php`, `composer`, `mysql`, and `psql`.

use std::ffi::{OsStr, OsString};
use std::io;
use std::process::{Command, ExitCode};

use phlox_core::{
    resolve_phlox_dir, resolve_shim_execution, ShimContext, ShimError, ShimExecutionPlan, ShimTool,
    PHLOX_SHIM_TOOL_ENV, PHLOX_SHIM_TOOL_FLAG_PREFIX,
};

/// Result of parsing `argv` and `PHLOX_SHIM_TOOL` to determine shim dispatch mode.
#[derive(Debug, PartialEq, Eq)]
enum DispatchMode {
    /// Execute a managed or host-fallback CLI tool with the remaining arguments.
    RunTool {
        /// Selected CLI tool (`php`, `composer`, `mysql`, or `psql`).
        tool: ShimTool,
        /// User arguments forwarded verbatim to the target command.
        args: Vec<OsString>,
    },
    /// Print `phlox-shim` version string and exit successfully.
    PrintVersion,
    /// Print `phlox-shim` usage information and exit successfully.
    PrintUsage,
}

/// Parses `argv[0]`, optional `--phlox-shim-tool=<tool>` flag, and `PHLOX_SHIM_TOOL` env override.
///
/// Precedence:
/// 1. Leading `--phlox-shim-tool=<tool>` CLI flag (stripped before forwarding args).
/// 2. `argv[0]` basename (`php`, `composer`, `mysql`, `psql`).
/// 3. `PHLOX_SHIM_TOOL` environment variable.
///
/// # Errors
///
/// Returns an error message when an explicit `--phlox-shim-tool=` flag or `PHLOX_SHIM_TOOL`
/// environment variable names an unsupported tool.
fn parse_dispatch_mode(
    argv0: Option<&OsStr>,
    raw_args: &[OsString],
    env_tool: Option<&OsStr>,
) -> Result<DispatchMode, String> {
    if let Some(first) = raw_args.first().and_then(|arg| arg.to_str()) {
        if let Some(tool_name) = first.strip_prefix(PHLOX_SHIM_TOOL_FLAG_PREFIX) {
            let tool = ShimTool::from_name(tool_name).ok_or_else(|| {
                format!(
                    "unsupported shim tool `{tool_name}` (expected php, composer, mysql, psql, valkey-cli, or redis-cli)"
                )
            })?;

            return Ok(DispatchMode::RunTool {
                tool,
                args: raw_args[1..].to_vec(),
            });
        }
    }

    if let Some(tool) = argv0.and_then(ShimTool::from_argv0) {
        return Ok(DispatchMode::RunTool {
            tool,
            args: raw_args.to_vec(),
        });
    }

    if let Some(raw_env) = env_tool.filter(|value| !value.is_empty()) {
        let env_str = raw_env.to_string_lossy();
        let tool = ShimTool::from_name(&env_str).ok_or_else(|| {
            format!(
                "unsupported {PHLOX_SHIM_TOOL_ENV} value `{env_str}` (expected php, composer, mysql, psql, valkey-cli, or redis-cli)"
            )
        })?;

        return Ok(DispatchMode::RunTool {
            tool,
            args: raw_args.to_vec(),
        });
    }

    if matches!(
        raw_args.first().and_then(|arg| arg.to_str()),
        Some("--version" | "-V")
    ) {
        return Ok(DispatchMode::PrintVersion);
    }

    Ok(DispatchMode::PrintUsage)
}

/// Prints usage and configuration details when `phlox-shim` is invoked directly without a tool name.
fn print_usage() {
    let phlox_dir = resolve_phlox_dir(None)
        .map(|path| path.display().to_string())
        .unwrap_or_else(|_| "~/.phlox".to_string());

    println!("phlox-shim {}", env!("CARGO_PKG_VERSION"));
    println!("Phlox home directory: {phlox_dir}");
    println!("Supported multi-call symlinks: php, composer, mysql, psql, valkey-cli, redis-cli");
    println!("Testing overrides: --phlox-shim-tool=<tool> or {PHLOX_SHIM_TOOL_ENV}=<tool>");
}

/// Replaces the current process with `plan` on Unix, or spawns and forwards exit status elsewhere.
fn execute_plan(plan: &ShimExecutionPlan) -> ExitCode {
    let mut cmd = Command::new(&plan.program);

    cmd.args(&plan.args);

    for (key, value) in &plan.env {
        cmd.env(key, value);
    }

    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt;

        let err = cmd.exec();

        eprintln!(
            "phlox-shim: failed to execute `{}`: {err}",
            plan.program.display()
        );

        if err.kind() == io::ErrorKind::NotFound {
            ExitCode::from(127)
        } else {
            ExitCode::from(126)
        }
    }

    #[cfg(not(unix))]
    {
        match cmd.status() {
            Ok(status) => match status.code() {
                Some(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                None => ExitCode::FAILURE,
            },
            Err(err) => {
                eprintln!(
                    "phlox-shim: failed to execute `{}`: {err}",
                    plan.program.display()
                );

                if err.kind() == io::ErrorKind::NotFound {
                    ExitCode::from(127)
                } else {
                    ExitCode::from(126)
                }
            }
        }
    }
}

/// Process entry point for the standalone multi-call `phlox-shim` binary.
fn main() -> ExitCode {
    let mut all_args = std::env::args_os();
    let argv0 = all_args.next();
    let raw_args: Vec<OsString> = all_args.collect();
    let env_tool = std::env::var_os(PHLOX_SHIM_TOOL_ENV);

    let mode = match parse_dispatch_mode(argv0.as_deref(), &raw_args, env_tool.as_deref()) {
        Ok(mode) => mode,
        Err(message) => {
            eprintln!("phlox-shim: {message}");
            return ExitCode::from(2);
        }
    };

    match mode {
        DispatchMode::PrintVersion => {
            println!("phlox-shim {}", env!("CARGO_PKG_VERSION"));
            ExitCode::SUCCESS
        }
        DispatchMode::PrintUsage => {
            print_usage();
            ExitCode::SUCCESS
        }
        DispatchMode::RunTool { tool, args } => {
            let ctx = match ShimContext::from_env() {
                Ok(ctx) => ctx,
                Err(err) => {
                    eprintln!("phlox-shim: {err}");
                    return ExitCode::FAILURE;
                }
            };

            let plan = match resolve_shim_execution(tool, &args, &ctx) {
                Ok(plan) => plan,
                Err(ShimError::HostBinaryNotFound { tool }) => {
                    eprintln!("phlox-shim: `{tool}` not found on host PATH (outside ~/.phlox/bin)");
                    return ExitCode::from(127);
                }
                Err(err) => {
                    eprintln!("phlox-shim: {err}");
                    return ExitCode::FAILURE;
                }
            };

            execute_plan(&plan)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dispatches_flag_then_argv0_then_env_and_rejects_unknown_tools() {
        let flag_mode = parse_dispatch_mode(
            Some(OsStr::new("phlox-shim")),
            &[
                OsString::from("--phlox-shim-tool=php"),
                OsString::from("-v"),
            ],
            None,
        )
        .expect("flag dispatch");

        assert_eq!(
            flag_mode,
            DispatchMode::RunTool {
                tool: ShimTool::Php,
                args: vec![OsString::from("-v")],
            }
        );

        let argv0_mode = parse_dispatch_mode(
            Some(OsStr::new("/tmp/.phlox/bin/mysql")),
            &[OsString::from("--version")],
            Some(OsStr::new("psql")),
        )
        .expect("argv0 takes precedence over env");

        assert_eq!(
            argv0_mode,
            DispatchMode::RunTool {
                tool: ShimTool::Mysql,
                args: vec![OsString::from("--version")],
            }
        );

        let env_mode = parse_dispatch_mode(
            Some(OsStr::new("phlox-shim")),
            &[OsString::from("--version")],
            Some(OsStr::new("composer")),
        )
        .expect("env dispatch");

        assert_eq!(
            env_mode,
            DispatchMode::RunTool {
                tool: ShimTool::Composer,
                args: vec![OsString::from("--version")],
            }
        );

        assert!(parse_dispatch_mode(
            Some(OsStr::new("phlox-shim")),
            &[OsString::from("--phlox-shim-tool=ruby")],
            None
        )
        .is_err());

        assert!(parse_dispatch_mode(
            Some(OsStr::new("phlox-shim")),
            &[],
            Some(OsStr::new("node"))
        )
        .is_err());
    }
}
