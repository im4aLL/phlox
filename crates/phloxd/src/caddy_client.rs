//! HTTP client for Caddy's local Admin API (`/config/`, `/load`).

use std::time::Duration;

use serde_json::Value;
use thiserror::Error;

/// Connect timeout for local Caddy Admin API calls.
const ADMIN_CONNECT_TIMEOUT: Duration = Duration::from_millis(500);

/// Read timeout for local Caddy Admin API calls.
const ADMIN_READ_TIMEOUT: Duration = Duration::from_secs(5);

/// Errors returned while communicating with Caddy's local Admin API.
#[derive(Debug, Error)]
pub enum CaddyApiError {
    /// Sending an HTTP request to Caddy's Admin API failed.
    #[error("Caddy Admin API request to {url} failed: {message}")]
    Request {
        /// Admin API URL that failed.
        url: String,
        /// Human-readable error or HTTP status detail.
        message: String,
    },

    /// Serializing the Caddy JSON payload failed.
    #[error("failed to serialize Caddy config JSON: {0}")]
    Serialize(#[from] serde_json::Error),
}

/// Thin HTTP client targeting a managed Caddy instance's local Admin API.
#[derive(Debug, Clone)]
pub struct CaddyAdminClient {
    base_url: String,
    agent: ureq::Agent,
}

impl CaddyAdminClient {
    /// Creates a new [`CaddyAdminClient`] targeting `admin_addr` (e.g. `"127.0.0.1:2019"`).
    pub fn new(admin_addr: &str) -> Self {
        let normalized = admin_addr
            .trim()
            .trim_start_matches("http://")
            .trim_end_matches('/');

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(ADMIN_CONNECT_TIMEOUT)
            .timeout_read(ADMIN_READ_TIMEOUT)
            .build();

        Self {
            base_url: format!("http://{normalized}"),
            agent,
        }
    }

    /// Returns `true` if Caddy's Admin API responds with HTTP `200 OK` on `GET /config/`.
    pub fn is_ready(&self) -> bool {
        let url = format!("{}/config/", self.base_url);

        self.agent
            .get(&url)
            .call()
            .is_ok_and(|response| response.status() == 200)
    }

    /// Pushes a complete Caddy JSON configuration to `POST /load` for zero-downtime route updates.
    ///
    /// # Errors
    ///
    /// Returns [`CaddyApiError`] if serialization fails or Caddy rejects the configuration.
    pub fn load_config(&self, config: &Value) -> Result<(), CaddyApiError> {
        let url = format!("{}/load", self.base_url);
        let body = serde_json::to_string(config)?;

        let result = self
            .agent
            .post(&url)
            .set("Content-Type", "application/json")
            .send_string(&body);

        match result {
            Ok(_) => Ok(()),
            Err(ureq::Error::Status(code, response)) => {
                let detail = response.into_string().unwrap_or_default();
                Err(CaddyApiError::Request {
                    url,
                    message: format!("HTTP {code}: {}", detail.trim()),
                })
            }
            Err(ureq::Error::Transport(transport)) => Err(CaddyApiError::Request {
                url,
                message: transport.to_string(),
            }),
        }
    }
}
