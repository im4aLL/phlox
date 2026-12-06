//! Integration tests for `phlox` sidecar daemon lifecycle management.

use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use phlox::sidecar::{SidecarDaemon, SidecarError};
use phlox_core::paths::{PHLOX_DATA_DIR_ENV, PHLOX_DB_ENV, PHLOX_RUNTIMES_ENV};
use phlox_core::IpcClient;

/// Counter used to generate unique short socket filenames per test.
static SOCKET_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Environment variable overriding the embedded `phloxd` UDP DNS bind address.
const PHLOX_DNS_ADDR_ENV: &str = "PHLOX_DNS_ADDR";

/// Temporary directory cleaned up automatically when dropped.
struct TempDir {
    path: PathBuf,
}

impl TempDir {
    /// Creates a unique temporary directory under the system temp directory.
    fn new(label: &str) -> Self {
        let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let path = std::env::temp_dir().join(format!("phlox-sidecar-{label}-{pid}-{id}"));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create temp test dir");
        Self { path }
    }

    /// Returns the root path of this temporary directory.
    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Builds isolated environment overrides so parallel sidecar tests never collide on port 53535 or `~/.phlox`.
fn isolated_sidecar_env(temp_root: &Path) -> Vec<(&'static str, String)> {
    vec![
        (PHLOX_DNS_ADDR_ENV, "127.0.0.1:0".to_string()),
        (PHLOX_DATA_DIR_ENV, temp_root.display().to_string()),
        (
            PHLOX_DB_ENV,
            temp_root.join("phlox.db").display().to_string(),
        ),
        (
            PHLOX_RUNTIMES_ENV,
            temp_root.join("runtimes").display().to_string(),
        ),
    ]
}

/// Creates a short unique socket path inside `/tmp`.
fn unique_socket_path(label: &str) -> PathBuf {
    let id = SOCKET_COUNTER.fetch_add(1, Ordering::Relaxed);
    let pid = std::process::id();

    std::env::temp_dir().join(format!("phlox-sidecar-{label}-{pid}-{id}.sock"))
}

/// Locates the workspace `phloxd` binary in the `target/<profile>` directory.
///
/// Walks up from the test executable so both the classic `target/<profile>/deps` layout and
/// Cargo's newer `target/<profile>/build/...` build-dir layout resolve the same binary.
fn workspace_phloxd_binary() -> Option<PathBuf> {
    let current_exe = std::env::current_exe().ok()?;

    current_exe
        .ancestors()
        .skip(1)
        .map(|dir| dir.join("phloxd"))
        .find(|candidate| candidate.is_file())
}

#[test]
fn sidecar_spawns_connects_and_cleans_up_on_shutdown() {
    let Some(daemon_bin) = workspace_phloxd_binary() else {
        panic!(
            "expected compiled `phloxd` binary next to target profile directory; run `cargo build --workspace`"
        );
    };

    let temp = TempDir::new("lifecycle");
    let socket_path = unique_socket_path("lifecycle");
    let _ = fs::remove_file(&socket_path);

    let (mut sidecar, initial_status) = SidecarDaemon::spawn_with_binary_and_env(
        daemon_bin,
        socket_path.clone(),
        isolated_sidecar_env(temp.path()),
    )
    .expect("sidecar should spawn and complete handshake");

    let child_pid = sidecar.child_pid().expect("child PID should be present");
    assert_eq!(initial_status.pid, child_pid);
    assert!(initial_status.dns.running);
    assert!(socket_path.exists());

    let refreshed = sidecar.status().expect("status refresh should succeed");
    assert_eq!(refreshed.pid, child_pid);

    sidecar.shutdown();
    assert!(sidecar.child_pid().is_none());
    assert!(
        !socket_path.exists(),
        "socket file should not remain after sidecar shutdown"
    );

    let probe = IpcClient::new(socket_path);
    assert!(
        probe.ping().is_err(),
        "daemon should no longer respond after shutdown"
    );
}

#[test]
fn sidecar_drop_shuts_down_daemon_and_removes_socket() {
    let Some(daemon_bin) = workspace_phloxd_binary() else {
        panic!("expected compiled `phloxd` binary");
    };

    let temp = TempDir::new("drop");
    let socket_path = unique_socket_path("drop");
    let _ = fs::remove_file(&socket_path);

    {
        let (sidecar, status) = SidecarDaemon::spawn_with_binary_and_env(
            daemon_bin,
            socket_path.clone(),
            isolated_sidecar_env(temp.path()),
        )
        .expect("sidecar should start");
        assert!(status.pid > 0);
        assert!(status.dns.running);
        assert!(sidecar.socket_path().exists());
    }

    assert!(
        !socket_path.exists(),
        "dropping SidecarDaemon should cleanly shut down phloxd and remove socket"
    );
}

#[test]
fn sidecar_reports_error_when_binary_is_missing() {
    let socket_path = unique_socket_path("missing");
    let missing_bin = PathBuf::from("/nonexistent/path/to/phloxd");

    let result = SidecarDaemon::spawn_with_binary(missing_bin, socket_path);

    assert!(matches!(result, Err(SidecarError::Spawn { .. })));
}
