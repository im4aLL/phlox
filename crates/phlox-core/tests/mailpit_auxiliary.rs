//! Integration tests for Mailpit runtime catalog, auxiliary service config, routing, and PHP wiring.

use std::net::TcpListener;
use std::path::PathBuf;

use phlox_core::{
    apply_sendmail_path_to_ini, build_caddy_config, check_mailpit_ports, is_reserved_domain,
    list_log_sources, render_default_php_ini, AuxiliaryServiceConfig, AuxiliaryServiceId,
    AuxiliaryServiceState, AuxiliaryServiceStatus, CaddyConfig, CaddyRouteConfig, IpcRequest,
    IpcResponse, ProjectRegistry, RuntimeCatalog, RuntimeKind, DEFAULT_MAILPIT_HTTP_PORT,
    DEFAULT_MAILPIT_SMTP_PORT, MAILPIT_DOMAIN,
};

#[test]
fn mailpit_catalog_resolves_all_four_targets_with_sha256() {
    let catalog = RuntimeCatalog::embedded().expect("embedded catalog loads");
    let targets = [
        "linux-x86_64",
        "linux-aarch64",
        "macos-x86_64",
        "macos-aarch64",
    ];

    for target in targets {
        let versions = catalog.available_versions(RuntimeKind::Mailpit, target);
        assert!(
            versions.contains(&"1.35.1".to_string()),
            "missing Mailpit 1.35.1 for {target}"
        );

        let plan = catalog
            .resolve_download_plan(RuntimeKind::Mailpit, "1.35.1", target)
            .expect("resolve Mailpit download plan");
        assert_eq!(plan.artifacts.len(), 1);
        assert_eq!(plan.expected_binaries(), vec!["mailpit".to_string()]);
        let sha = plan.artifacts[0]
            .sha256
            .as_deref()
            .expect("Mailpit artifact must include SHA-256");
        assert_eq!(sha.len(), 64, "SHA-256 must be 64 hex chars");
    }
}

#[test]
fn mailpit_domain_and_ports_are_reserved_and_persisted() {
    assert!(is_reserved_domain(MAILPIT_DOMAIN));

    let registry = ProjectRegistry::open_in_memory().expect("in-memory registry");
    let default_cfg = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Mailpit)
        .expect("load default Mailpit config");
    assert_eq!(default_cfg.smtp_port(), DEFAULT_MAILPIT_SMTP_PORT);
    assert_eq!(default_cfg.http_port(), DEFAULT_MAILPIT_HTTP_PORT);
    assert!(!default_cfg.enabled);
    assert!(!default_cfg.autostart);
    assert!(!default_cfg.expose_https);

    let updated = AuxiliaryServiceConfig {
        service_id: AuxiliaryServiceId::Mailpit,
        enabled: true,
        autostart: true,
        primary_port: 2025,
        secondary_port: Some(9025),
        expose_https: true,
        memory_mb: None,
    };
    registry
        .upsert_auxiliary_service_config(&updated)
        .expect("save Mailpit config");

    let reloaded = registry
        .get_auxiliary_service_config(AuxiliaryServiceId::Mailpit)
        .expect("reload Mailpit config");
    assert_eq!(reloaded, updated);
}

#[test]
fn sendmail_path_toggle_preserves_user_php_ini_edits() {
    let base = format!(
        "{}\nmemory_limit = 512M\n",
        render_default_php_ini("8.4.23")
    );
    let enabled = apply_sendmail_path_to_ini(
        &base,
        Some("/tmp/.phlox/runtimes/mailpit/1.35.1/mailpit sendmail --smtp-addr 127.0.0.1:1025"),
    );

    assert!(enabled.contains("memory_limit = 512M"));
    assert!(enabled.contains("sendmail_path = \"/tmp/.phlox/runtimes/mailpit/1.35.1/mailpit sendmail --smtp-addr 127.0.0.1:1025\""));

    let updated = apply_sendmail_path_to_ini(
        &enabled,
        Some("/tmp/.phlox/runtimes/mailpit/1.35.1/mailpit sendmail --smtp-addr 127.0.0.1:2025"),
    );
    assert_eq!(updated.matches("sendmail_path =").count(), 1);
    assert!(updated.contains("127.0.0.1:2025"));

    let disabled = apply_sendmail_path_to_ini(&updated, None);
    assert!(disabled.contains("memory_limit = 512M"));
    assert!(!disabled.contains("sendmail_path ="));
}

#[test]
fn caddy_config_uses_direct_upstream_for_mailpit_https() {
    let config = build_caddy_config(&CaddyConfig {
        admin_addr: "127.0.0.1:2019".to_string(),
        http_port: 80,
        https_port: 443,
        apache_upstream: "127.0.0.1:18080".to_string(),
        routes: vec![CaddyRouteConfig {
            domain: MAILPIT_DOMAIN.to_string(),
            protocol: "https".to_string(),
            upstream: Some("127.0.0.1:8025".to_string()),
        }],
        redirect_http_to_https: true,
        storage_dir: None,
    });

    let dial = &config["apps"]["http"]["servers"]["phlox_https"]["routes"][0]["handle"][0]
        ["upstreams"][0]["dial"];
    assert_eq!(dial, "127.0.0.1:8025");
}

#[test]
fn mailpit_port_conflicts_and_baseline_log_source_work() {
    let smtp = TcpListener::bind("127.0.0.1:0").expect("bind smtp port");
    let http = TcpListener::bind("127.0.0.1:0").expect("bind http port");
    let smtp_port = smtp.local_addr().unwrap().port();
    let http_port = http.local_addr().unwrap().port();

    let conflicts = check_mailpit_ports(smtp_port, http_port);
    assert_eq!(conflicts.len(), 2);
    assert!(conflicts[0].guidance.contains("Settings"));

    let sources = list_log_sources(&PathBuf::from("/tmp/phlox-nonexistent-logs-test"), &[]);
    assert!(sources.iter().any(|s| s.id == "mailpit"));
}

#[test]
fn auxiliary_service_ipc_round_trips() {
    let requests = [
        IpcRequest::StartAuxiliaryService {
            service: AuxiliaryServiceId::Mailpit,
        },
        IpcRequest::StopAuxiliaryService {
            service: AuxiliaryServiceId::Mailpit,
        },
        IpcRequest::RestartAuxiliaryService {
            service: AuxiliaryServiceId::Mailpit,
        },
        IpcRequest::ListAuxiliaryServiceStates,
    ];

    for request in requests {
        let encoded = serde_json::to_string(&request).expect("serialize");
        let decoded: IpcRequest = serde_json::from_str(&encoded).expect("deserialize");
        assert_eq!(decoded, request);
    }

    let status = AuxiliaryServiceStatus {
        service_id: AuxiliaryServiceId::Mailpit,
        state: AuxiliaryServiceState::Running,
        version: Some("1.35.1".to_string()),
        pid: Some(12345),
        primary_port: 1025,
        secondary_port: Some(8025),
        web_ui_url: Some("http://127.0.0.1:8025".to_string()),
        https_url: Some("https://mailpit.test".to_string()),
        expose_https: true,
        enabled: true,
        autostart: false,
        memory_mb: None,
        memory_bytes: Some(1024 * 1024),
        last_error: None,
    };

    let response = IpcResponse::AuxiliaryServiceState(status.clone());
    let encoded = serde_json::to_string(&response).expect("serialize");
    let decoded: IpcResponse = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded, response);

    let list_response = IpcResponse::AuxiliaryServiceStates {
        services: vec![status],
    };
    let encoded = serde_json::to_string(&list_response).expect("serialize");
    let decoded: IpcResponse = serde_json::from_str(&encoded).expect("deserialize");
    assert_eq!(decoded, list_response);
}
