//! State controller for the Services panel managing global auxiliary services (Mailpit, Valkey, Memcached).

use std::collections::BTreeMap;
use std::path::PathBuf;

use phlox_core::{
    inspect_php_memcached_support, probe_port_conflict, resolve_db_path, resolve_runtimes_dir,
    AuxiliaryServiceConfig, AuxiliaryServiceId, AuxiliaryServiceState, AuxiliaryServiceStatus,
    IpcClient, PhpMemcachedStatus, ProjectRegistry,
};

/// State controller for the Phlox Services page.
pub struct ServicesPanel {
    db_path: Option<PathBuf>,
    runtimes_dir: Option<PathBuf>,
    statuses: Vec<AuxiliaryServiceStatus>,
    php_memcached: Vec<PhpMemcachedStatus>,
    dirty: bool,
    inputs_dirty: bool,
    feedback: Option<Result<String, String>>,
    dismissed_errors: BTreeMap<AuxiliaryServiceId, String>,
}

impl ServicesPanel {
    /// Creates a [`ServicesPanel`] using the default SQLite registry and runtimes directory paths.
    pub fn open_default() -> Self {
        Self::with_paths(resolve_db_path(None).ok(), resolve_runtimes_dir(None).ok())
    }

    /// Creates a [`ServicesPanel`] backed by an explicit SQLite `db_path`.
    pub fn with_db_path(db_path: Option<PathBuf>) -> Self {
        Self::with_paths(db_path, None)
    }

    /// Creates a [`ServicesPanel`] backed by explicit SQLite `db_path` and `runtimes_dir`.
    pub fn with_paths(db_path: Option<PathBuf>, runtimes_dir: Option<PathBuf>) -> Self {
        Self {
            db_path,
            runtimes_dir,
            statuses: Vec::new(),
            php_memcached: Vec::new(),
            dirty: true,
            inputs_dirty: false,
            feedback: None,
            dismissed_errors: BTreeMap::new(),
        }
    }

    /// Marks the service status list as stale so it refreshes on next render.
    pub fn mark_dirty(&mut self) {
        self.dirty = true;
    }

    /// Clears any transient feedback banner.
    pub fn clear_feedback(&mut self) {
        self.feedback = None;
    }

    /// Dismisses a daemon-reported error message for `service_id` until a different error occurs.
    pub fn dismiss_service_error(&mut self, service_id: AuxiliaryServiceId, error: String) {
        self.dismissed_errors.insert(service_id, error);
    }

    /// Returns `true` if `error` for `service_id` should be displayed (has not been dismissed).
    pub fn should_show_service_error(&self, service_id: AuxiliaryServiceId, error: &str) -> bool {
        self.dismissed_errors
            .get(&service_id)
            .map(String::as_str)
            != Some(error)
    }

    /// Returns the most recent success or error feedback banner, if any.
    pub fn feedback(&self) -> Option<&Result<String, String>> {
        self.feedback.as_ref()
    }

    /// Sets an explicit feedback message.
    pub fn set_feedback(&mut self, feedback: Result<String, String>) {
        self.feedback = Some(feedback);
    }

    /// Returns `true` if the UI port inputs should re-sync from persisted state.
    pub fn take_inputs_dirty(&mut self) -> bool {
        let dirty = self.inputs_dirty;
        self.inputs_dirty = false;
        dirty
    }

    /// Returns all currently cached auxiliary service status snapshots.
    pub fn statuses(&self) -> &[AuxiliaryServiceStatus] {
        &self.statuses
    }

    /// Returns the status snapshot for `service_id`, if loaded.
    pub fn status_for(&self, service_id: AuxiliaryServiceId) -> Option<&AuxiliaryServiceStatus> {
        self.statuses.iter().find(|s| s.service_id == service_id)
    }

    /// Returns cached `ext-memcached` compatibility snapshots for installed PHP runtimes.
    pub fn php_memcached_statuses(&self) -> &[PhpMemcachedStatus] {
        &self.php_memcached
    }

    /// Refreshes service states from `phloxd` if connected, or falls back to persisted SQLite config.
    pub fn ensure_fresh(&mut self, ipc_client: Option<&IpcClient>) {
        if self.dirty {
            self.refresh(ipc_client);
        }
    }

    /// Reloads service states from `phloxd` (or SQLite defaults when offline) and refreshes
    /// `ext-memcached` availability across installed PHP runtimes.
    pub fn refresh(&mut self, ipc_client: Option<&IpcClient>) {
        self.refresh_statuses(ipc_client);
        self.php_memcached = self
            .runtimes_dir
            .as_deref()
            .map(inspect_php_memcached_support)
            .unwrap_or_default();
    }

    /// Reloads only service runtime states without re-probing installed PHP binaries.
    fn refresh_statuses(&mut self, ipc_client: Option<&IpcClient>) {
        let loaded = ipc_client
            .and_then(|client| client.list_auxiliary_service_states().ok())
            .unwrap_or_else(|| load_offline_statuses(self.db_path.as_deref()));

        self.statuses = loaded;
        self.dirty = false;
        self.inputs_dirty = true;
        self.dismissed_errors.clear();
    }

    /// Starts or stops `service_id` via IPC and updates cached state and feedback.
    pub fn toggle_service(
        &mut self,
        service_id: AuxiliaryServiceId,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(client) = ipc_client else {
            self.feedback = Some(Err("phloxd daemon is not connected.".to_string()));
            return;
        };

        let is_running = self
            .status_for(service_id)
            .is_some_and(|s| s.state == AuxiliaryServiceState::Running);

        let result = if is_running {
            client.stop_auxiliary_service(service_id)
        } else {
            client.start_auxiliary_service(service_id)
        };

        match result {
            Ok(updated) => {
                let verb = if updated.state == AuxiliaryServiceState::Running {
                    "started"
                } else {
                    "stopped"
                };
                self.dismissed_errors.remove(&service_id);
                self.feedback = Some(Ok(format!("{} {verb}.", service_id.display_name())));
                self.replace_status(updated);
            }
            Err(err) => {
                self.dismissed_errors.remove(&service_id);
                self.feedback = Some(Err(err.to_string()));
            }
        }
    }

    /// Restarts `service_id` via IPC using its latest persisted SQLite configuration.
    pub fn restart_service(
        &mut self,
        service_id: AuxiliaryServiceId,
        ipc_client: Option<&IpcClient>,
    ) {
        let Some(client) = ipc_client else {
            self.feedback = Some(Err("phloxd daemon is not connected.".to_string()));
            return;
        };

        match client.restart_auxiliary_service(service_id) {
            Ok(updated) => {
                self.feedback = Some(Ok(format!("{} restarted.", service_id.display_name())));
                self.replace_status(updated);
            }
            Err(err) => {
                self.refresh_statuses(Some(client));
                self.feedback = Some(Err(err.to_string()));
            }
        }
    }

    /// Validates and persists custom SMTP/HTTP ports for Mailpit, restarting if running.
    pub fn apply_mailpit_ports(
        &mut self,
        raw_smtp: &str,
        raw_http: &str,
        ipc_client: Option<&IpcClient>,
    ) {
        let (smtp_port, http_port) = match validate_mailpit_port_pair(raw_smtp, raw_http) {
            Ok(ports) => ports,
            Err(msg) => {
                self.feedback = Some(Err(msg));
                return;
            }
        };

        if let Err(msg) = self.validate_auxiliary_port_collisions(AuxiliaryServiceId::Mailpit, smtp_port)
        {
            self.feedback = Some(Err(msg));
            return;
        }

        if let Err(msg) = self.validate_auxiliary_port_collisions(AuxiliaryServiceId::Mailpit, http_port)
        {
            self.feedback = Some(Err(msg));
            return;
        }

        let is_running = self
            .status_for(AuxiliaryServiceId::Mailpit)
            .is_some_and(|s| s.state == AuxiliaryServiceState::Running);
        let active_ports = self.mailpit_active_ports(is_running);

        if let Some(err) = check_mailpit_port_availability(smtp_port, http_port, &active_ports) {
            self.feedback = Some(Err(err));
            return;
        }

        let mut cfg = self.load_config(AuxiliaryServiceId::Mailpit);
        cfg.primary_port = smtp_port;
        cfg.secondary_port = Some(http_port);

        if let Err(err) = self.save_config(&cfg) {
            self.feedback = Some(Err(err));
            return;
        }

        if is_running {
            self.restart_service(AuxiliaryServiceId::Mailpit, ipc_client);
        } else {
            self.feedback = Some(Ok(format!(
                "Saved Mailpit ports (SMTP {smtp_port}, UI {http_port})."
            )));
            self.refresh_statuses(ipc_client);
        }
    }

    /// Returns the ports currently owned by a running managed Mailpit instance.
    fn mailpit_active_ports(&self, is_running: bool) -> Vec<u16> {
        if !is_running {
            return Vec::new();
        }

        let Some(status) = self.status_for(AuxiliaryServiceId::Mailpit) else {
            return Vec::new();
        };

        let mut owned = vec![status.primary_port];
        if let Some(http) = status.secondary_port {
            owned.push(http);
        }
        owned
    }

    /// Validates and persists a custom TCP port for Valkey, restarting if running.
    pub fn apply_valkey_port(&mut self, raw_port: &str, ipc_client: Option<&IpcClient>) {
        let port = match parse_port(raw_port, "Valkey port") {
            Ok(port) => port,
            Err(msg) => {
                self.feedback = Some(Err(msg));
                return;
            }
        };

        if let Err(msg) = self.validate_auxiliary_port_collisions(AuxiliaryServiceId::Valkey, port) {
            self.feedback = Some(Err(msg));
            return;
        }

        let is_running = self
            .status_for(AuxiliaryServiceId::Valkey)
            .is_some_and(|s| s.state == AuxiliaryServiceState::Running);
        let active_port = is_running
            .then(|| {
                self.status_for(AuxiliaryServiceId::Valkey)
                    .map(|s| s.primary_port)
            })
            .flatten();

        if active_port != Some(port) {
            if let Some(conflict) = probe_port_conflict("Valkey", "127.0.0.1", port, true) {
                self.feedback = Some(Err(conflict.summary()));
                return;
            }
        }

        let mut cfg = self.load_config(AuxiliaryServiceId::Valkey);
        cfg.primary_port = port;

        if let Err(err) = self.save_config(&cfg) {
            self.feedback = Some(Err(err));
            return;
        }

        if is_running {
            self.restart_service(AuxiliaryServiceId::Valkey, ipc_client);
        } else {
            self.feedback = Some(Ok(format!("Saved Valkey port ({port}).")));
            self.refresh_statuses(ipc_client);
        }
    }

    /// Validates and persists custom TCP port and memory limit (MB) for Memcached, restarting if running.
    pub fn apply_memcached_settings(
        &mut self,
        raw_port: &str,
        raw_memory_mb: &str,
        ipc_client: Option<&IpcClient>,
    ) {
        let port = match parse_port(raw_port, "Memcached port") {
            Ok(port) => port,
            Err(msg) => {
                self.feedback = Some(Err(msg));
                return;
            }
        };

        let memory_mb = match parse_memory_mb(raw_memory_mb) {
            Ok(limit) => limit,
            Err(msg) => {
                self.feedback = Some(Err(msg));
                return;
            }
        };

        if let Err(msg) =
            self.validate_auxiliary_port_collisions(AuxiliaryServiceId::Memcached, port)
        {
            self.feedback = Some(Err(msg));
            return;
        }

        let is_running = self
            .status_for(AuxiliaryServiceId::Memcached)
            .is_some_and(|s| s.state == AuxiliaryServiceState::Running);
        let active_port = is_running
            .then(|| {
                self.status_for(AuxiliaryServiceId::Memcached)
                    .map(|s| s.primary_port)
            })
            .flatten();

        if active_port != Some(port) {
            if let Some(conflict) = probe_port_conflict("Memcached", "127.0.0.1", port, true) {
                self.feedback = Some(Err(conflict.summary()));
                return;
            }
        }

        let mut cfg = self.load_config(AuxiliaryServiceId::Memcached);
        cfg.primary_port = port;
        cfg.memory_mb = Some(memory_mb);

        if let Err(err) = self.save_config(&cfg) {
            self.feedback = Some(Err(err));
            return;
        }

        if is_running {
            self.restart_service(AuxiliaryServiceId::Memcached, ipc_client);
        } else {
            self.feedback = Some(Ok(format!(
                "Saved Memcached settings (port {port}, {memory_mb} MB)."
            )));
            self.refresh_statuses(ipc_client);
        }
    }

    /// Rejects ports reserved by core infrastructure or already assigned to another auxiliary service.
    fn validate_auxiliary_port_collisions(
        &self,
        service_id: AuxiliaryServiceId,
        port: u16,
    ) -> Result<(), String> {
        const CORE_RESERVED_PORTS: &[u16] = &[80, 443, 2019, 18080, 53535];
        if CORE_RESERVED_PORTS.contains(&port) {
            return Err(format!(
                "Port {port} is reserved for Phlox infrastructure services. Choose a different port for {}.",
                service_id.display_name()
            ));
        }

        for other_id in AuxiliaryServiceId::ALL {
            if other_id == service_id {
                continue;
            }
            let other_cfg = self.load_config(other_id);
            let default_cfg = other_id.default_config();
            let collides_configured =
                port == other_cfg.primary_port || other_cfg.secondary_port == Some(port);
            let collides_default =
                port == default_cfg.primary_port || default_cfg.secondary_port == Some(port);

            if collides_configured || collides_default {
                return Err(format!(
                    "Port {port} is reserved for or collides with {}. Choose a different port for {}.",
                    other_id.display_name(),
                    service_id.display_name()
                ));
            }
        }

        Ok(())
    }

    /// Toggles autostart for `service_id` and persists it to SQLite.
    pub fn toggle_autostart(
        &mut self,
        service_id: AuxiliaryServiceId,
        ipc_client: Option<&IpcClient>,
    ) {
        let mut cfg = self.load_config(service_id);
        cfg.autostart = !cfg.autostart;

        if let Err(err) = self.save_config(&cfg) {
            self.feedback = Some(Err(err));
            return;
        }

        let state_label = if cfg.autostart { "enabled" } else { "disabled" };
        self.feedback = Some(Ok(format!(
            "{} autostart {state_label}.",
            service_id.display_name()
        )));
        self.refresh_statuses(ipc_client);
    }

    /// Toggles HTTPS exposure via Caddy (`mailpit.test`) for `service_id` and refreshes Caddy if running.
    pub fn toggle_https(
        &mut self,
        service_id: AuxiliaryServiceId,
        ipc_client: Option<&IpcClient>,
    ) {
        let mut cfg = self.load_config(service_id);
        cfg.expose_https = !cfg.expose_https;

        if let Err(err) = self.save_config(&cfg) {
            self.feedback = Some(Err(err));
            return;
        }

        let is_running = self
            .status_for(service_id)
            .is_some_and(|s| s.state == AuxiliaryServiceState::Running);

        if is_running {
            self.restart_service(service_id, ipc_client);
        } else {
            let state_label = if cfg.expose_https {
                "enabled"
            } else {
                "disabled"
            };
            self.feedback = Some(Ok(format!(
                "{} HTTPS (mailpit.test) {state_label}.",
                service_id.display_name()
            )));
            self.refresh_statuses(ipc_client);
        }
    }

    /// Replaces or inserts a single status entry in the cached list.
    fn replace_status(&mut self, updated: AuxiliaryServiceStatus) {
        if let Some(existing) = self
            .statuses
            .iter_mut()
            .find(|s| s.service_id == updated.service_id)
        {
            *existing = updated;
        } else {
            self.statuses.push(updated);
        }
        self.inputs_dirty = true;
    }

    /// Loads persisted config for `service_id` from SQLite, falling back to defaults.
    fn load_config(&self, service_id: AuxiliaryServiceId) -> AuxiliaryServiceConfig {
        self.db_path
            .as_deref()
            .and_then(|path| ProjectRegistry::open(path).ok())
            .and_then(|reg| reg.get_auxiliary_service_config(service_id).ok())
            .unwrap_or_else(|| service_id.default_config())
    }

    /// Persists `config` into SQLite.
    fn save_config(&self, config: &AuxiliaryServiceConfig) -> Result<(), String> {
        let Some(db_path) = self.db_path.as_deref() else {
            return Err("SQLite registry path is unavailable.".to_string());
        };

        let registry = ProjectRegistry::open(db_path).map_err(|err| err.to_string())?;
        registry
            .upsert_auxiliary_service_config(config)
            .map(|_| ())
            .map_err(|err| err.to_string())
    }
}

/// Builds offline status snapshots from SQLite configs when `phloxd` is disconnected.
fn load_offline_statuses(db_path: Option<&std::path::Path>) -> Vec<AuxiliaryServiceStatus> {
    let registry = db_path.and_then(|path| ProjectRegistry::open(path).ok());

    AuxiliaryServiceId::ALL
        .iter()
        .copied()
        .map(|service_id| {
            let cfg = registry
                .as_ref()
                .and_then(|reg| reg.get_auxiliary_service_config(service_id).ok())
                .unwrap_or_else(|| service_id.default_config());

            match service_id {
                AuxiliaryServiceId::Mailpit => {
                    let http_port = cfg.http_port();
                    AuxiliaryServiceStatus {
                        service_id,
                        state: AuxiliaryServiceState::Stopped,
                        version: None,
                        pid: None,
                        primary_port: cfg.smtp_port(),
                        secondary_port: Some(http_port),
                        web_ui_url: Some(format!("http://127.0.0.1:{http_port}")),
                        https_url: None,
                        expose_https: cfg.expose_https,
                        enabled: cfg.enabled,
                        autostart: cfg.autostart,
                        memory_mb: None,
                        memory_bytes: None,
                        last_error: None,
                    }
                }
                AuxiliaryServiceId::Valkey => AuxiliaryServiceStatus {
                    service_id,
                    state: AuxiliaryServiceState::Stopped,
                    version: None,
                    pid: None,
                    primary_port: cfg.valkey_port(),
                    secondary_port: None,
                    web_ui_url: None,
                    https_url: None,
                    expose_https: false,
                    enabled: cfg.enabled,
                    autostart: cfg.autostart,
                    memory_mb: None,
                    memory_bytes: None,
                    last_error: None,
                },
                AuxiliaryServiceId::Memcached => AuxiliaryServiceStatus {
                    service_id,
                    state: AuxiliaryServiceState::Stopped,
                    version: None,
                    pid: None,
                    primary_port: cfg.memcached_port(),
                    secondary_port: None,
                    web_ui_url: None,
                    https_url: None,
                    expose_https: false,
                    enabled: cfg.enabled,
                    autostart: cfg.autostart,
                    memory_mb: Some(cfg.memcached_memory_mb()),
                    memory_bytes: None,
                    last_error: None,
                },
            }
        })
        .collect()
}

/// Parses and validates a distinct `(smtp_port, http_port)` pair for Mailpit.
fn validate_mailpit_port_pair(raw_smtp: &str, raw_http: &str) -> Result<(u16, u16), String> {
    let smtp_port = parse_port(raw_smtp, "SMTP")?;
    let http_port = parse_port(raw_http, "HTTP UI")?;

    if smtp_port == http_port {
        return Err("SMTP port and HTTP UI port must be different.".to_string());
    }

    Ok((smtp_port, http_port))
}

/// Probes candidate Mailpit ports, skipping any port currently owned by Phlox's running Mailpit.
fn check_mailpit_port_availability(
    smtp_port: u16,
    http_port: u16,
    active_ports: &[u16],
) -> Option<String> {
    if !active_ports.contains(&smtp_port) {
        if let Some(conflict) = probe_port_conflict("Mailpit SMTP", "127.0.0.1", smtp_port, true) {
            return Some(conflict.summary());
        }
    }

    if !active_ports.contains(&http_port) {
        if let Some(conflict) =
            probe_port_conflict("Mailpit HTTP UI", "127.0.0.1", http_port, true)
        {
            return Some(conflict.summary());
        }
    }

    None
}

/// Parses a TCP port string with a descriptive error message.
fn parse_port(raw: &str, label: &str) -> Result<u16, String> {
    let trimmed = raw.trim();
    let port = trimmed
        .parse::<u16>()
        .map_err(|_| format!("Invalid {label} port `{trimmed}`. Enter a number between 1 and 65535."))?;

    if port == 0 {
        return Err(format!(
            "Invalid {label} port `0`. Enter a number between 1 and 65535."
        ));
    }

    Ok(port)
}

/// Parses a positive Memcached memory limit in MB (`1..=65536`).
fn parse_memory_mb(raw: &str) -> Result<u32, String> {
    let trimmed = raw.trim();
    let limit = trimmed.parse::<u32>().map_err(|_| {
        format!("Invalid Memcached memory limit `{trimmed}`. Enter a number between 1 and 65536 MB.")
    })?;

    if limit == 0 || limit > 65536 {
        return Err(format!(
            "Invalid Memcached memory limit `{limit}`. Enter a number between 1 and 65536 MB."
        ));
    }

    Ok(limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn temp_db_path(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .expect("time")
            .as_nanos();
        let dir = std::env::temp_dir().join(format!("phlox-services-panel-{label}-{nanos}"));
        std::fs::create_dir_all(&dir).expect("create temp dir");
        dir.join("phlox.db")
    }

    #[test]
    fn validates_ports_and_skips_active_ports_on_swap() {
        assert!(validate_mailpit_port_pair("0", "8025").is_err());
        assert!(validate_mailpit_port_pair("abc", "8025").is_err());
        assert!(validate_mailpit_port_pair("8025", "8025").is_err());
        assert_eq!(
            validate_mailpit_port_pair("1025", "8025").unwrap(),
            (1025, 8025)
        );

        let listener_a = TcpListener::bind("127.0.0.1:0").expect("bind a");
        let listener_b = TcpListener::bind("127.0.0.1:0").expect("bind b");
        let port_a = listener_a.local_addr().unwrap().port();
        let port_b = listener_b.local_addr().unwrap().port();

        // When neither port is owned by Mailpit, conflict is reported.
        assert!(check_mailpit_port_availability(port_a, port_b, &[]).is_some());

        // When swapping Mailpit's own active ports, probing is skipped.
        assert!(check_mailpit_port_availability(port_b, port_a, &[port_a, port_b]).is_none());
    }

    #[test]
    fn persists_ports_autostart_and_https_offline() {
        let db_path = temp_db_path("persist");
        let mut panel = ServicesPanel::with_db_path(Some(db_path.clone()));
        panel.refresh(None);

        let initial = panel
            .status_for(AuxiliaryServiceId::Mailpit)
            .expect("offline Mailpit status");
        assert_eq!(initial.state, AuxiliaryServiceState::Stopped);
        assert_eq!(initial.primary_port, 1025);
        assert_eq!(initial.secondary_port, Some(8025));

        panel.toggle_autostart(AuxiliaryServiceId::Mailpit, None);
        panel.toggle_https(AuxiliaryServiceId::Mailpit, None);

        let smtp = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let http = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        panel.apply_mailpit_ports(&smtp.to_string(), &http.to_string(), None);

        let updated = panel
            .status_for(AuxiliaryServiceId::Mailpit)
            .expect("updated status");
        assert!(updated.autostart);
        assert!(updated.expose_https);
        assert_eq!(updated.primary_port, smtp);
        assert_eq!(updated.secondary_port, Some(http));

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[test]
    fn dismisses_service_errors_independently() {
        let mut panel = ServicesPanel::with_db_path(None);
        panel.dismiss_service_error(AuxiliaryServiceId::Mailpit, "mailpit err".to_string());

        assert!(!panel.should_show_service_error(AuxiliaryServiceId::Mailpit, "mailpit err"));
        assert!(panel.should_show_service_error(AuxiliaryServiceId::Valkey, "valkey err"));

        panel.dismiss_service_error(AuxiliaryServiceId::Valkey, "valkey err".to_string());

        assert!(!panel.should_show_service_error(AuxiliaryServiceId::Mailpit, "mailpit err"));
        assert!(!panel.should_show_service_error(AuxiliaryServiceId::Valkey, "valkey err"));
        assert!(panel.should_show_service_error(AuxiliaryServiceId::Valkey, "new err"));
    }

    #[test]
    fn apply_valkey_port_validates_conflicts_reserved_and_persists_offline() {
        let db_path = temp_db_path("valkey-port");
        let mut panel = ServicesPanel::with_db_path(Some(db_path.clone()));
        panel.refresh(None);

        // Reject invalid input, reserved infrastructure port, and Mailpit's configured port.
        panel.apply_valkey_port("0", None);
        assert!(matches!(panel.feedback(), Some(Err(_))));

        panel.apply_valkey_port("80", None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains("reserved")));

        panel.apply_valkey_port("8025", None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains("reserved")));

        // Custom Mailpit port collision is also rejected even when not in the static list.
        let custom_smtp = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        let custom_http = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        panel.apply_mailpit_ports(&custom_smtp.to_string(), &custom_http.to_string(), None);
        panel.apply_valkey_port(&custom_http.to_string(), None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains("Mailpit")));

        // Reject an occupied port.
        let blocker = TcpListener::bind("127.0.0.1:0").expect("bind blocker");
        let occupied = blocker.local_addr().unwrap().port();
        panel.apply_valkey_port(&occupied.to_string(), None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains(&occupied.to_string())));
        drop(blocker);

        // Persist free port and autostart offline.
        let free_port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        panel.apply_valkey_port(&free_port.to_string(), None);
        panel.toggle_autostart(AuxiliaryServiceId::Valkey, None);

        let updated = panel
            .status_for(AuxiliaryServiceId::Valkey)
            .expect("updated valkey status");
        assert_eq!(updated.primary_port, free_port);
        assert!(updated.autostart);

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[test]
    fn apply_memcached_settings_validates_and_persists_offline() {
        let db_path = temp_db_path("memcached-settings");
        let mut panel = ServicesPanel::with_db_path(Some(db_path.clone()));
        panel.refresh(None);

        panel.apply_memcached_settings("0", "64", None);
        assert!(matches!(panel.feedback(), Some(Err(_))));

        panel.apply_memcached_settings("11211", "0", None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains("memory")));

        panel.apply_memcached_settings("6379", "64", None);
        assert!(matches!(panel.feedback(), Some(Err(msg)) if msg.contains("reserved")));

        let free_port = TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().port();
        panel.apply_memcached_settings(&free_port.to_string(), "128", None);
        panel.toggle_autostart(AuxiliaryServiceId::Memcached, None);

        let updated = panel
            .status_for(AuxiliaryServiceId::Memcached)
            .expect("updated memcached status");
        assert_eq!(updated.primary_port, free_port);
        assert_eq!(updated.memory_mb, Some(128));
        assert!(updated.autostart);

        let _ = std::fs::remove_dir_all(db_path.parent().unwrap());
    }

    #[test]
    fn with_paths_loads_php_memcached_statuses_on_refresh() {
        use std::os::unix::fs::PermissionsExt;

        let db_path = temp_db_path("memcached-php-ext");
        let root = db_path.parent().unwrap();
        let runtimes_dir = root.join("runtimes");
        let php_bin_dir = runtimes_dir.join("php/8.4.1/bin");
        std::fs::create_dir_all(&php_bin_dir).expect("create fake php dir");
        let php_bin = php_bin_dir.join("php");
        std::fs::write(&php_bin, "#!/bin/sh\necho memcached\n").expect("write fake php");
        let mut perms = std::fs::metadata(&php_bin).unwrap().permissions();
        perms.set_mode(0o755);
        std::fs::set_permissions(&php_bin, perms).unwrap();

        let mut panel = ServicesPanel::with_paths(Some(db_path.clone()), Some(runtimes_dir));
        assert!(panel.php_memcached_statuses().is_empty());

        panel.refresh(None);
        assert_eq!(panel.php_memcached_statuses().len(), 1);
        assert_eq!(panel.php_memcached_statuses()[0].version, "8.4.1");
        assert!(panel.php_memcached_statuses()[0].has_extension);

        let _ = std::fs::remove_dir_all(root);
    }
}
