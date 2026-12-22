//! Pure configuration generators for `php-fpm`, Apache `httpd`, Nginx, and Caddy.

use std::fmt::Write as _;
use std::fs::OpenOptions;
use std::io::{ErrorKind, Write as _};
use std::path::{Path, PathBuf};

use serde_json::{json, Map, Value};

use crate::error::CoreError;
use crate::paths::{ensure_parent_dir, php_ini_path_from_phlox_dir};

/// Default HTTP port served by Caddy.
pub const DEFAULT_HTTP_PORT: u16 = 80;

/// Default HTTPS port served by Caddy.
pub const DEFAULT_HTTPS_PORT: u16 = 443;

/// Default Caddy local Admin API listen address.
pub const DEFAULT_CADDY_ADMIN_ADDR: &str = "127.0.0.1:2019";

/// Default internal loopback port bound by the managed Apache `httpd` backend.
pub const DEFAULT_APACHE_PORT: u16 = 18080;

/// Default internal loopback port bound by the managed Nginx backend.
pub const DEFAULT_NGINX_PORT: u16 = 18081;

/// Ordered list of Apache shared modules to load when present in `<ServerRoot>/modules`.
const APACHE_MODULES: &[(&str, &str)] = &[
    ("mpm_event_module", "modules/mod_mpm_event.so"),
    ("unixd_module", "modules/mod_unixd.so"),
    ("authz_core_module", "modules/mod_authz_core.so"),
    ("authz_host_module", "modules/mod_authz_host.so"),
    ("access_compat_module", "modules/mod_access_compat.so"),
    ("dir_module", "modules/mod_dir.so"),
    ("mime_module", "modules/mod_mime.so"),
    ("env_module", "modules/mod_env.so"),
    ("setenvif_module", "modules/mod_setenvif.so"),
    ("headers_module", "modules/mod_headers.so"),
    ("alias_module", "modules/mod_alias.so"),
    ("log_config_module", "modules/mod_log_config.so"),
    ("rewrite_module", "modules/mod_rewrite.so"),
    ("proxy_module", "modules/mod_proxy.so"),
    ("proxy_fcgi_module", "modules/mod_proxy_fcgi.so"),
];

/// Input parameters for rendering a `php-fpm` pool configuration file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PhpFpmConfig {
    /// PHP version string (e.g. `"8.4.23"`), used in comments and pool naming.
    pub php_version: String,
    /// Unix domain socket path for FastCGI connections (e.g. `~/.phlox/run/php-fpm-8.4.23.sock`).
    pub socket_path: PathBuf,
    /// PID file path for this `php-fpm` master process.
    pub pid_path: PathBuf,
    /// Error log file path for this `php-fpm` master process.
    pub error_log_path: PathBuf,
}

/// Per-project virtual host specification rendered into Apache `httpd.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApacheVhostConfig {
    /// Project slug used for naming per-project log files.
    pub slug: String,
    /// Domain matched by Apache `ServerName` (e.g. `"myapp.test"`).
    pub domain: String,
    /// Absolute filesystem path to the project's effective document root.
    pub document_root: PathBuf,
    /// Unix domain socket path of the shared `php-fpm` master for this project's PHP version.
    pub php_fpm_socket: PathBuf,
    /// Optional MySQL/MariaDB Unix socket path bound via FastCGI `PHP_VALUE` so `localhost`
    /// connections target this project's configured database version even when PHP is shared.
    pub mysql_socket: Option<PathBuf>,
    /// Optional per-project PHP error log path (`~/.phlox/logs/projects/<slug>.log`) passed via
    /// FastCGI `PHP_VALUE` (`log_errors=On` + `error_log=...`).
    pub php_error_log: Option<PathBuf>,
}

/// Input parameters for rendering the managed Apache `httpd.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ApacheHttpdConfig {
    /// Installation directory of the relocatable Apache `httpd` runtime (`ServerRoot`).
    pub server_root: PathBuf,
    /// Internal loopback TCP port on `127.0.0.1` that Apache listens on.
    pub listen_port: u16,
    /// PID file path (`~/.phlox/run/httpd.pid`).
    pub pid_path: PathBuf,
    /// Runtime directory for Apache internal state and mutexes (`~/.phlox/run`).
    pub run_dir: PathBuf,
    /// Directory for Apache error logs (`~/.phlox/logs`).
    pub logs_dir: PathBuf,
    /// Active project virtual hosts to serve.
    pub vhosts: Vec<ApacheVhostConfig>,
    /// Optional explicit list of `(module_name, relative_so_path)` entries to load.
    ///
    /// When `None`, modules are auto-detected from `<server_root>/modules` if that directory
    /// exists, or defaulted to [`APACHE_MODULES`] otherwise.
    pub modules: Option<Vec<(String, String)>>,
}

/// Per-project server block specification rendered into Nginx `nginx.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxServerConfig {
    /// Domain matched by Nginx `server_name` (e.g. `"myapp.test"`).
    pub domain: String,
    /// Absolute filesystem path to the project's effective document root.
    pub document_root: PathBuf,
    /// Unix domain socket path of the shared `php-fpm` master for this project's PHP version.
    pub php_fpm_socket: PathBuf,
    /// Optional MySQL/MariaDB Unix socket path bound via FastCGI `PHP_VALUE`.
    pub mysql_socket: Option<PathBuf>,
    /// Optional per-project PHP error log path (`~/.phlox/logs/projects/<slug>.log`).
    pub php_error_log: Option<PathBuf>,
}

/// Input parameters for rendering the managed Nginx `nginx.conf`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NginxConfig {
    /// Internal loopback TCP port on `127.0.0.1` that Nginx listens on.
    pub listen_port: u16,
    /// PID file path (`~/.phlox/run/nginx/nginx.pid`).
    pub pid_path: PathBuf,
    /// Isolated runtime prefix directory (`~/.phlox/run/nginx`) for temp files and locks.
    pub run_dir: PathBuf,
    /// Directory for Nginx error logs (`~/.phlox/logs/services`).
    pub logs_dir: PathBuf,
    /// Active project server blocks to serve.
    pub servers: Vec<NginxServerConfig>,
}

/// Per-project reverse proxy route rendered into Caddy's JSON configuration.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaddyRouteConfig {
    /// Hostname matched by Caddy (e.g. `"myapp.test"`).
    pub domain: String,
    /// Site protocol (`"http"` or `"https"`).
    pub protocol: String,
    /// Upstream `host:port` address (e.g. `"127.0.0.1:18080"` for Apache or `"127.0.0.1:18081"` for Nginx).
    pub upstream: String,
}

/// Input parameters for building Caddy's full JSON configuration for `/load`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CaddyConfig {
    /// Listen address for Caddy's local Admin API (e.g. `"127.0.0.1:2019"`).
    pub admin_addr: String,
    /// HTTP port listened on by Caddy (default `80`).
    pub http_port: u16,
    /// HTTPS port listened on by Caddy (default `443`).
    pub https_port: u16,
    /// Active project routes to expose through Caddy.
    pub routes: Vec<CaddyRouteConfig>,
    /// When `true`, HTTPS projects also receive a 308 HTTP->HTTPS redirect route on `http_port`.
    pub redirect_http_to_https: bool,
    /// Optional explicit Caddy file-system storage root (e.g. `~/.phlox/caddy`) so Caddy always
    /// stores its local PKI root CA at `<storage_dir>/pki/authorities/local/root.crt`.
    pub storage_dir: Option<PathBuf>,
}

/// Renders a sensible default shared `php.ini` file for local development with `php_version`.
///
/// The generated file is intended to be edited by the user and shared across all projects using
/// `php_version` (both `php-fpm` and CLI shims).
pub fn render_default_php_ini(php_version: &str) -> String {
    let mut out = String::new();

    let _ = writeln!(out, "; Phlox shared php.ini for PHP {php_version}");
    let _ = writeln!(
        out,
        "; Edits apply to all projects using PHP {php_version}."
    );
    let _ = writeln!(
        out,
        "; Click \"Reload PHP\" in Phlox to apply changes to the running php-fpm pool."
    );
    let _ = writeln!(out);
    let _ = writeln!(out, "[PHP]");
    let _ = writeln!(out, "memory_limit = 256M");
    let _ = writeln!(out, "upload_max_filesize = 64M");
    let _ = writeln!(out, "post_max_size = 64M");
    let _ = writeln!(out, "max_execution_time = 60");
    let _ = writeln!(out, "max_input_time = 60");
    let _ = writeln!(out, "max_input_vars = 3000");
    let _ = writeln!(out, "display_errors = On");
    let _ = writeln!(out, "display_startup_errors = On");
    let _ = writeln!(out, "error_reporting = E_ALL");
    let _ = writeln!(out, "log_errors = On");
    let _ = writeln!(out, "date.timezone = UTC");

    out
}

/// Ensures the shared `php.ini` for `php_version` exists under `phlox_dir`, creating a default
/// file only when missing so existing user edits are never overwritten.
///
/// # Errors
///
/// Returns [`CoreError`] if creating parent directories or writing the default `php.ini` fails.
pub fn ensure_php_ini(phlox_dir: &Path, php_version: &str) -> Result<PathBuf, CoreError> {
    let path = php_ini_path_from_phlox_dir(phlox_dir, php_version);

    ensure_php_ini_at(&path, php_version)
}

/// Ensures a `php.ini` file exists at `path`, writing [`render_default_php_ini`] atomically with
/// `create_new(true)` only when the file does not already exist.
///
/// # Errors
///
/// Returns [`CoreError`] if creating parent directories or writing the default file fails.
pub fn ensure_php_ini_at(path: &Path, php_version: &str) -> Result<PathBuf, CoreError> {
    ensure_parent_dir(path)?;

    match OpenOptions::new().write(true).create_new(true).open(path) {
        Ok(mut file) => {
            let defaults = render_default_php_ini(php_version);

            file.write_all(defaults.as_bytes())
                .map_err(|source| CoreError::WriteFile {
                    path: path.to_path_buf(),
                    source,
                })?;

            file.flush().map_err(|source| CoreError::WriteFile {
                path: path.to_path_buf(),
                source,
            })?;

            Ok(path.to_path_buf())
        }
        Err(err) if err.kind() == ErrorKind::AlreadyExists => Ok(path.to_path_buf()),
        Err(source) => Err(CoreError::WriteFile {
            path: path.to_path_buf(),
            source,
        }),
    }
}

/// Updates or removes the managed `sendmail_path` directive inside a shared `php.ini` file.
///
/// Creates the default `php.ini` first if missing, preserves all other user edits, and replaces
/// only the `sendmail_path` line immediately following `; phlox-managed-sendmail`.
///
/// # Errors
///
/// Returns [`CoreError`] if reading or writing `php.ini` fails.
pub fn sync_php_ini_sendmail(
    phlox_dir: &Path,
    php_version: &str,
    sendmail_path: Option<&str>,
) -> Result<PathBuf, CoreError> {
    let path = ensure_php_ini(phlox_dir, php_version)?;
    let content = std::fs::read_to_string(&path).map_err(|source| CoreError::ReadFile {
        path: path.clone(),
        source,
    })?;

    let updated = apply_sendmail_path_to_ini(&content, sendmail_path);

    if updated != content {
        std::fs::write(&path, updated).map_err(|source| CoreError::WriteFile {
            path: path.clone(),
            source,
        })?;
    }

    Ok(path)
}

/// Applies or removes the managed `sendmail_path` directive in an in-memory `php.ini` string.
pub fn apply_sendmail_path_to_ini(content: &str, sendmail_path: Option<&str>) -> String {
    const MARKER: &str = "; phlox-managed-sendmail";

    let mut lines: Vec<String> = Vec::new();
    let mut skip_next_sendmail = false;

    for line in content.lines() {
        let trimmed = line.trim();

        if trimmed == MARKER {
            skip_next_sendmail = true;
            continue;
        }

        if skip_next_sendmail {
            skip_next_sendmail = false;
            if trimmed.starts_with("sendmail_path") {
                continue;
            }
        }

        lines.push(line.to_string());
    }

    if let Some(cmd) = sendmail_path.map(str::trim).filter(|c| !c.is_empty()) {
        let escaped = cmd.replace('\\', "\\\\").replace('"', "\\\"");
        lines.push(MARKER.to_string());
        lines.push(format!("sendmail_path = \"{escaped}\""));
    }

    let mut out = lines.join("\n");
    out.push('\n');

    out
}

/// Renders a foreground `php-fpm` configuration file for one shared PHP version master.
///
/// The generated configuration sets `daemonize = no` so `phloxd` supervises the master process
/// directly, binds the Unix socket at `config.socket_path`, and uses `pm = ondemand` so idle
/// worker processes consume minimal resources.
pub fn render_php_fpm_conf(config: &PhpFpmConfig) -> String {
    let mut out = String::new();

    let _ = writeln!(out, "; Generated by Phlox for PHP {}", config.php_version);
    let _ = writeln!(out, "[global]");
    let _ = writeln!(out, "pid = {}", config.pid_path.display());
    let _ = writeln!(out, "error_log = {}", config.error_log_path.display());
    let _ = writeln!(out, "daemonize = no");
    let _ = writeln!(out);
    let _ = writeln!(out, "[www]");
    let _ = writeln!(out, "listen = {}", config.socket_path.display());
    let _ = writeln!(out, "listen.mode = 0660");
    let _ = writeln!(out, "pm = ondemand");
    let _ = writeln!(out, "pm.max_children = 10");
    let _ = writeln!(out, "pm.process_idle_timeout = 10s");
    let _ = writeln!(out, "clear_env = no");
    let _ = writeln!(out, "catch_workers_output = yes");

    out
}

/// Renders the managed Apache `httpd.conf` connecting active virtual hosts to `php-fpm`.
///
/// Each virtual host enables `AllowOverride All` for full `.htaccess` rewrite compatibility and
/// forwards `*.php` requests via `mod_proxy_fcgi` to the project's shared `php-fpm` Unix socket.
pub fn render_httpd_conf(config: &ApacheHttpdConfig) -> String {
    let mut out = String::new();
    let modules = resolve_apache_modules(config);
    let error_log = config.logs_dir.join("httpd.log");

    let _ = writeln!(out, "# Generated by Phlox - do not edit manually");
    let _ = writeln!(out, "ServerRoot {}", quote_apache_path(&config.server_root));
    let _ = writeln!(
        out,
        "DefaultRuntimeDir {}",
        quote_apache_path(&config.run_dir)
    );
    let _ = writeln!(out, "PidFile {}", quote_apache_path(&config.pid_path));
    let _ = writeln!(out, "Listen 127.0.0.1:{}", config.listen_port);
    let _ = writeln!(out, "ServerName localhost");
    let _ = writeln!(out, "ErrorLog {}", quote_apache_path(&error_log));
    let _ = writeln!(out, "LogLevel warn");
    let _ = writeln!(
        out,
        "Mutex \"file:{}\"",
        escape_apache_value(&config.run_dir.display().to_string())
    );
    let _ = writeln!(out);

    for (module_name, module_path) in &modules {
        let _ = writeln!(out, "LoadModule {module_name} {module_path}");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "<IfModule dir_module>");
    let _ = writeln!(out, "    DirectoryIndex index.php index.html index.htm");
    let _ = writeln!(out, "</IfModule>");
    let _ = writeln!(out);
    let _ = writeln!(out, "<IfModule mime_module>");
    let _ = writeln!(out, "    AddType text/html .html .htm");
    let _ = writeln!(out, "    AddType text/css .css");
    let _ = writeln!(out, "    AddType application/javascript .js .mjs");
    let _ = writeln!(out, "    AddType application/json .json");
    let _ = writeln!(out, "    AddType image/svg+xml .svg");
    let _ = writeln!(out, "    AddType image/png .png");
    let _ = writeln!(out, "    AddType image/jpeg .jpg .jpeg");
    let _ = writeln!(out, "    AddType image/webp .webp");
    let _ = writeln!(out, "    AddType font/woff2 .woff2");
    let _ = writeln!(out, "</IfModule>");
    let _ = writeln!(out);
    let _ = writeln!(out, "<Directory />");
    let _ = writeln!(out, "    AllowOverride none");
    let _ = writeln!(out, "    Require all denied");
    let _ = writeln!(out, "</Directory>");

    for vhost in &config.vhosts {
        let doc_root = quote_apache_path(&vhost.document_root);
        let fcgi_handler = format!(
            "\"proxy:unix:{}|fcgi://localhost/\"",
            escape_apache_value(&vhost.php_fpm_socket.display().to_string())
        );
        let php_value = build_vhost_php_value(vhost);

        let _ = writeln!(out);
        let _ = writeln!(out, "<VirtualHost 127.0.0.1:{}>", config.listen_port);
        let _ = writeln!(out, "    ServerName {}", vhost.domain);
        let _ = writeln!(out, "    DocumentRoot {doc_root}");
        let _ = writeln!(out, "    <Directory {doc_root}>");
        let _ = writeln!(out, "        Options Indexes FollowSymLinks");
        let _ = writeln!(out, "        AllowOverride All");
        let _ = writeln!(out, "        Require all granted");
        let _ = writeln!(out, "    </Directory>");
        let _ = writeln!(out, "    <FilesMatch \\.php$>");
        let _ = writeln!(out, "        SetHandler {fcgi_handler}");

        if let Some(php_value) = php_value {
            let _ = writeln!(
                out,
                "        ProxyFCGISetEnvIf \"true\" PHP_VALUE \"{php_value}\""
            );
        }

        let _ = writeln!(out, "    </FilesMatch>");
        let _ = writeln!(out, "    ErrorLog {}", quote_apache_path(&error_log));
        let _ = writeln!(out, "</VirtualHost>");
    }

    out
}

/// Renders the managed Nginx `nginx.conf` connecting active server blocks to `php-fpm`.
pub fn render_nginx_conf(config: &NginxConfig) -> String {
    let mut out = String::new();
    let error_log = config.logs_dir.join("nginx.log");
    let client_body_temp = config.run_dir.join("client_body");
    let proxy_temp = config.run_dir.join("proxy");
    let fastcgi_temp = config.run_dir.join("fastcgi");
    let uwsgi_temp = config.run_dir.join("uwsgi");
    let scgi_temp = config.run_dir.join("scgi");

    let _ = writeln!(out, "# Generated by Phlox - do not edit manually");
    let _ = writeln!(out, "worker_processes auto;");
    let _ = writeln!(out, "pid {};", quote_nginx_path(&config.pid_path));
    let _ = writeln!(out, "error_log {} warn;", quote_nginx_path(&error_log));
    let _ = writeln!(out);
    let _ = writeln!(out, "events {{");
    let _ = writeln!(out, "    worker_connections 512;");
    let _ = writeln!(out, "}}");
    let _ = writeln!(out);
    let _ = writeln!(out, "http {{");
    let _ = writeln!(out, "    default_type application/octet-stream;");
    let _ = writeln!(out, "    access_log off;");
    let _ = writeln!(out, "    sendfile on;");
    let _ = writeln!(out, "    keepalive_timeout 65;");
    let _ = writeln!(out, "    gzip on;");
    let _ = writeln!(
        out,
        "    gzip_types text/plain text/css application/json application/javascript text/xml application/xml image/svg+xml;"
    );
    let _ = writeln!(out, "    client_max_body_size 64m;");
    let _ = writeln!(out);
    let _ = writeln!(out, "    types {{");
    let _ = writeln!(out, "        text/html html htm;");
    let _ = writeln!(out, "        text/plain txt;");
    let _ = writeln!(out, "        text/css css;");
    let _ = writeln!(out, "        text/xml xml;");
    let _ = writeln!(out, "        application/javascript js mjs;");
    let _ = writeln!(out, "        application/json json;");
    let _ = writeln!(out, "        application/pdf pdf;");
    let _ = writeln!(out, "        application/wasm wasm;");
    let _ = writeln!(out, "        image/svg+xml svg;");
    let _ = writeln!(out, "        image/png png;");
    let _ = writeln!(out, "        image/jpeg jpg jpeg;");
    let _ = writeln!(out, "        image/gif gif;");
    let _ = writeln!(out, "        image/webp webp;");
    let _ = writeln!(out, "        image/avif avif;");
    let _ = writeln!(out, "        image/x-icon ico;");
    let _ = writeln!(out, "        font/woff2 woff2;");
    let _ = writeln!(out, "        font/woff woff;");
    let _ = writeln!(out, "        font/ttf ttf;");
    let _ = writeln!(out, "        font/otf otf;");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(
        out,
        "    client_body_temp_path {};",
        quote_nginx_path(&client_body_temp)
    );
    let _ = writeln!(out, "    proxy_temp_path {};", quote_nginx_path(&proxy_temp));
    let _ = writeln!(
        out,
        "    fastcgi_temp_path {};",
        quote_nginx_path(&fastcgi_temp)
    );
    let _ = writeln!(out, "    uwsgi_temp_path {};", quote_nginx_path(&uwsgi_temp));
    let _ = writeln!(out, "    scgi_temp_path {};", quote_nginx_path(&scgi_temp));

    for server in &config.servers {
        let php_value = build_php_value_pairs(server.php_error_log.as_deref(), server.mysql_socket.as_deref());

        let _ = writeln!(out);
        let _ = writeln!(out, "    server {{");
        let _ = writeln!(out, "        listen 127.0.0.1:{};", config.listen_port);
        let _ = writeln!(out, "        server_name {};", server.domain);
        let _ = writeln!(out, "        root {};", quote_nginx_path(&server.document_root));
        let _ = writeln!(out, "        index index.php index.html index.htm;");
        let _ = writeln!(out);
        let _ = writeln!(out, "        location / {{");
        let _ = writeln!(
            out,
            "            try_files $uri $uri/ /index.php?$query_string;"
        );
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out);
        let _ = writeln!(out, "        location ~ \\.php$ {{");
        let _ = writeln!(out, "            try_files $uri =404;");
        let _ = writeln!(out, "            fastcgi_split_path_info ^(.+\\.php)(/.+)$;");
        let _ = writeln!(
            out,
            "            fastcgi_pass \"unix:{}\";",
            escape_nginx_value(&server.php_fpm_socket.display().to_string())
        );
        let _ = writeln!(out, "            fastcgi_index index.php;");
        let _ = writeln!(
            out,
            "            fastcgi_param SCRIPT_FILENAME $document_root$fastcgi_script_name;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param PATH_INFO $fastcgi_path_info;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param QUERY_STRING $query_string;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param REQUEST_METHOD $request_method;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param CONTENT_TYPE $content_type;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param CONTENT_LENGTH $content_length;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param SCRIPT_NAME $fastcgi_script_name;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param REQUEST_URI $request_uri;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param DOCUMENT_URI $document_uri;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param DOCUMENT_ROOT $document_root;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param SERVER_PROTOCOL $server_protocol;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param REQUEST_SCHEME $http_x_forwarded_proto;"
        );
        let _ = writeln!(out, "            fastcgi_param GATEWAY_INTERFACE CGI/1.1;");
        let _ = writeln!(
            out,
            "            fastcgi_param SERVER_SOFTWARE nginx/$nginx_version;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param REMOTE_ADDR $remote_addr;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param REMOTE_PORT $remote_port;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param SERVER_ADDR $server_addr;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param SERVER_PORT $phlox_server_port;"
        );
        let _ = writeln!(
            out,
            "            fastcgi_param SERVER_NAME $server_name;"
        );
        let _ = writeln!(out, "            fastcgi_param HTTP_HOST $host;");
        let _ = writeln!(out, "            fastcgi_param HTTPS $phlox_https if_not_empty;");
        let _ = writeln!(out, "            fastcgi_param REDIRECT_STATUS 200;");

        if let Some(php_value) = php_value {
            let _ = writeln!(
                out,
                "            fastcgi_param PHP_VALUE \"{php_value}\";"
            );
        }

        let _ = writeln!(out, "        }}");
        let _ = writeln!(out);
        let _ = writeln!(out, "        location ~ /\\.ht {{");
        let _ = writeln!(out, "            deny all;");
        let _ = writeln!(out, "        }}");
        let _ = writeln!(out, "    }}");
    }

    let _ = writeln!(out);
    let _ = writeln!(out, "    map $http_x_forwarded_proto $phlox_https {{");
    let _ = writeln!(out, "        https on;");
    let _ = writeln!(out, "        default \"\";");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out);
    let _ = writeln!(out, "    map $http_x_forwarded_proto $phlox_server_port {{");
    let _ = writeln!(out, "        https 443;");
    let _ = writeln!(out, "        http 80;");
    let _ = writeln!(out, "        default $server_port;");
    let _ = writeln!(out, "    }}");
    let _ = writeln!(out, "}}");

    out
}

/// Builds the minimal bootstrap JSON passed to `caddy run --config` on startup.
///
/// Binds Caddy's Admin API to `admin_addr` with no active HTTP servers until routes are pushed
/// via `/load`.
pub fn build_caddy_bootstrap_config(admin_addr: &str) -> Value {
    build_caddy_bootstrap_config_with_storage(admin_addr, None)
}

/// Builds the minimal bootstrap JSON passed to `caddy run --config` on startup, optionally pinning
/// Caddy's file-system storage root to `storage_dir` (e.g. `~/.phlox/caddy`).
pub fn build_caddy_bootstrap_config_with_storage(
    admin_addr: &str,
    storage_dir: Option<&Path>,
) -> Value {
    let mut root = Map::new();

    root.insert(
        "admin".to_string(),
        json!({
            "listen": admin_addr
        }),
    );

    if let Some(dir) = storage_dir {
        root.insert(
            "storage".to_string(),
            json!({
                "module": "file_system",
                "root": dir.display().to_string()
            }),
        );
    }

    Value::Object(root)
}

/// Builds the full Caddy JSON configuration for zero-downtime route updates via `/load`.
///
/// Active HTTP projects are served on `config.http_port` with automatic HTTPS disabled so
/// non-privileged test ports work without certificate provisioning. Active HTTPS projects are
/// served on `config.https_port` with Caddy's local internal TLS issuer, and optionally receive
/// an explicit 308 HTTP->HTTPS redirect on `config.http_port` when `config.redirect_http_to_https`
/// is enabled.
pub fn build_caddy_config(config: &CaddyConfig) -> Value {
    let mut http_routes = Vec::new();
    let mut https_routes = Vec::new();
    let mut https_domains = Vec::new();

    for route in &config.routes {
        let proxy_route = build_caddy_proxy_route(&route.domain, &route.upstream);

        if route.protocol.eq_ignore_ascii_case("https") {
            https_routes.push(proxy_route);
            https_domains.push(route.domain.clone());

            if config.redirect_http_to_https {
                http_routes.push(build_caddy_https_redirect_route(
                    &route.domain,
                    config.https_port,
                ));
            }
        } else {
            http_routes.push(proxy_route);
        }
    }

    let mut servers = Map::new();

    if !http_routes.is_empty() {
        servers.insert(
            "phlox_http".to_string(),
            json!({
                "listen": [format!(":{}", config.http_port)],
                "automatic_https": {
                    "disable": true
                },
                "routes": http_routes
            }),
        );
    }

    if !https_routes.is_empty() {
        servers.insert(
            "phlox_https".to_string(),
            json!({
                "listen": [format!(":{}", config.https_port)],
                "automatic_https": {
                    "disable_redirects": true
                },
                "routes": https_routes
            }),
        );
    }

    let mut apps = Map::new();

    if !servers.is_empty() {
        apps.insert("http".to_string(), json!({ "servers": servers }));
    }

    if !https_domains.is_empty() {
        apps.insert(
            "tls".to_string(),
            json!({
                "automation": {
                    "policies": [
                        {
                            "subjects": https_domains,
                            "issuers": [
                                { "module": "internal" }
                            ]
                        }
                    ]
                }
            }),
        );
    }

    if apps.is_empty() {
        return build_caddy_bootstrap_config_with_storage(
            &config.admin_addr,
            config.storage_dir.as_deref(),
        );
    }

    let mut root = Map::new();

    root.insert(
        "admin".to_string(),
        json!({
            "listen": config.admin_addr
        }),
    );

    if let Some(dir) = &config.storage_dir {
        root.insert(
            "storage".to_string(),
            json!({
                "module": "file_system",
                "root": dir.display().to_string()
            }),
        );
    }

    root.insert("apps".to_string(), Value::Object(apps));

    Value::Object(root)
}

/// Formats the user-facing URL for a running project, omitting standard default ports (`80`/`443`).
pub fn project_url(protocol: &str, domain: &str, http_port: u16, https_port: u16) -> String {
    if protocol.eq_ignore_ascii_case("https") {
        if https_port == DEFAULT_HTTPS_PORT {
            return format!("https://{domain}");
        }

        return format!("https://{domain}:{https_port}");
    }

    if http_port == DEFAULT_HTTP_PORT {
        return format!("http://{domain}");
    }

    format!("http://{domain}:{http_port}")
}

/// Builds a single Caddy reverse-proxy route matching `domain` and forwarding to `upstream`.
fn build_caddy_proxy_route(domain: &str, upstream: &str) -> Value {
    json!({
        "match": [
            { "host": [domain] }
        ],
        "handle": [
            {
                "handler": "reverse_proxy",
                "upstreams": [
                    { "dial": upstream }
                ],
                "headers": {
                    "request": {
                        "set": {
                            "Host": [domain],
                            "X-Forwarded-Proto": ["{http.request.scheme}"]
                        }
                    }
                }
            }
        ],
        "terminal": true
    })
}

/// Builds a 308 Permanent Redirect route on the HTTP listener forwarding `domain` to HTTPS.
fn build_caddy_https_redirect_route(domain: &str, https_port: u16) -> Value {
    let location = if https_port == DEFAULT_HTTPS_PORT {
        format!("https://{domain}{{http.request.uri}}")
    } else {
        format!("https://{domain}:{https_port}{{http.request.uri}}")
    };

    json!({
        "match": [
            { "host": [domain] }
        ],
        "handle": [
            {
                "handler": "static_response",
                "status_code": 308,
                "headers": {
                    "Location": [location]
                }
            }
        ],
        "terminal": true
    })
}

/// Resolves the ordered list of Apache `LoadModule` entries for `config`.
fn resolve_apache_modules(config: &ApacheHttpdConfig) -> Vec<(String, String)> {
    if let Some(explicit) = &config.modules {
        return explicit.clone();
    }

    let modules_dir = config.server_root.join("modules");

    if modules_dir.is_dir() {
        return APACHE_MODULES
            .iter()
            .filter(|(_name, rel_path)| config.server_root.join(rel_path).is_file())
            .map(|(name, rel_path)| ((*name).to_string(), (*rel_path).to_string()))
            .collect();
    }

    APACHE_MODULES
        .iter()
        .map(|(name, rel_path)| ((*name).to_string(), (*rel_path).to_string()))
        .collect()
}

/// Builds the newline-delimited FastCGI `PHP_VALUE` payload for `vhost`, combining per-project
/// PHP error logging (`log_errors=On`, `error_log=...`) with optional MySQL/MariaDB socket bindings.
fn build_vhost_php_value(vhost: &ApacheVhostConfig) -> Option<String> {
    build_php_value_pairs(vhost.php_error_log.as_deref(), vhost.mysql_socket.as_deref())
}

/// Builds the newline-delimited FastCGI `PHP_VALUE` string for error log and MySQL socket overrides.
fn build_php_value_pairs(
    php_error_log: Option<&Path>,
    mysql_socket: Option<&Path>,
) -> Option<String> {
    let mut entries = Vec::new();

    if let Some(error_log) = php_error_log {
        let escaped_log = escape_apache_value(&error_log.display().to_string());
        entries.push("log_errors=On".to_string());
        entries.push(format!("error_log={escaped_log}"));
    }

    if let Some(mysql_socket) = mysql_socket {
        let escaped_socket = escape_apache_value(&mysql_socket.display().to_string());
        entries.push(format!("mysqli.default_socket={escaped_socket}"));
        entries.push(format!("pdo_mysql.default_socket={escaped_socket}"));
    }

    if entries.is_empty() {
        return None;
    }

    Some(entries.join("\\n"))
}

/// Input parameters for rendering the managed Valkey configuration file (`valkey.conf`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValkeyConfig {
    /// Loopback TCP port Valkey listens on (default `6379`).
    pub port: u16,
    /// Isolated data directory for RDB/AOF persistence (`~/.phlox/data/valkey`).
    pub data_dir: PathBuf,
    /// PID file path (`~/.phlox/run/valkey.pid`).
    pub pid_path: PathBuf,
    /// Whether to enable safe local RDB snapshot persistence (saved cleanly on `SIGTERM`).
    pub persistence: bool,
}

/// Renders a local-only, isolated `valkey.conf` bound to `127.0.0.1`.
pub fn render_valkey_conf(config: &ValkeyConfig) -> String {
    let mut out = String::new();
    let _ = writeln!(out, "# Generated by Phlox - do not edit manually.");
    let _ = writeln!(out, "bind 127.0.0.1 -::1");
    let _ = writeln!(out, "protected-mode yes");
    let _ = writeln!(out, "port {}", config.port);
    let _ = writeln!(out, "daemonize no");
    let _ = writeln!(out, "supervised no");
    let _ = writeln!(out, "pidfile {}", quote_valkey_value(&config.pid_path));
    let _ = writeln!(out, "dir {}", quote_valkey_value(&config.data_dir));
    let _ = writeln!(out, "loglevel notice");
    let _ = writeln!(out, "logfile \"\"");
    let _ = writeln!(out, "appendonly no");

    if config.persistence {
        let _ = writeln!(out, "dbfilename dump.rdb");
        let _ = writeln!(out, "save 900 1");
        let _ = writeln!(out, "save 300 10");
        let _ = writeln!(out, "save 60 10000");
    } else {
        let _ = writeln!(out, "save \"\"");
    }

    out
}

/// Wraps a filesystem path in double quotes with Valkey-safe escaping.
fn quote_valkey_value(path: &Path) -> String {
    let escaped = path
        .display()
        .to_string()
        .replace('\\', "\\\\")
        .replace('"', "\\\"");
    format!("\"{escaped}\"")
}

/// Wraps a filesystem path in double quotes with Apache-safe escaping.
fn quote_apache_path(path: &Path) -> String {
    format!("\"{}\"", escape_apache_value(&path.display().to_string()))
}

/// Escapes backslashes and double quotes for Apache directive string values.
fn escape_apache_value(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

/// Wraps a filesystem path in double quotes with Nginx-safe escaping.
fn quote_nginx_path(path: &Path) -> String {
    format!("\"{}\"", escape_nginx_value(&path.display().to_string()))
}

/// Escapes backslashes and double quotes for Nginx directive string values.
fn escape_nginx_value(raw: &str) -> String {
    raw.replace('\\', "\\\\").replace('"', "\\\"")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_php_fpm_conf_in_foreground_with_unix_socket() {
        let conf = render_php_fpm_conf(&PhpFpmConfig {
            php_version: "8.4.23".to_string(),
            socket_path: PathBuf::from("/tmp/phlox/run/php-fpm-8.4.23.sock"),
            pid_path: PathBuf::from("/tmp/phlox/run/php-fpm-8.4.23.pid"),
            error_log_path: PathBuf::from("/tmp/phlox/logs/php-fpm-8.4.23.log"),
        });

        assert!(conf.contains("daemonize = no"));
        assert!(conf.contains("pid = /tmp/phlox/run/php-fpm-8.4.23.pid"));
        assert!(conf.contains("error_log = /tmp/phlox/logs/php-fpm-8.4.23.log"));
        assert!(conf.contains("listen = /tmp/phlox/run/php-fpm-8.4.23.sock"));
        assert!(conf.contains("pm = ondemand"));
    }

    #[test]
    fn renders_httpd_conf_with_allow_override_all_and_fcgi_sockets() {
        let conf = render_httpd_conf(&ApacheHttpdConfig {
            server_root: PathBuf::from("/opt/phlox/runtimes/httpd/2.4.43"),
            listen_port: 18080,
            pid_path: PathBuf::from("/tmp/phlox/run/httpd.pid"),
            run_dir: PathBuf::from("/tmp/phlox/run"),
            logs_dir: PathBuf::from("/tmp/phlox/logs"),
            vhosts: vec![
                ApacheVhostConfig {
                    slug: "blog".to_string(),
                    domain: "blog.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/blog/public"),
                    php_fpm_socket: PathBuf::from("/tmp/phlox/run/php-fpm-8.4.23.sock"),
                    mysql_socket: None,
                    php_error_log: None,
                },
                ApacheVhostConfig {
                    slug: "legacy".to_string(),
                    domain: "legacy.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/legacy"),
                    php_fpm_socket: PathBuf::from("/tmp/phlox/run/php-fpm-8.2.32.sock"),
                    mysql_socket: None,
                    php_error_log: None,
                },
            ],
            modules: None,
        });

        assert!(conf.contains("Listen 127.0.0.1:18080"));
        assert!(conf.contains("Mutex \"file:/tmp/phlox/run\""));
        assert!(!conf.contains("Mutex file:\""));
        assert!(conf.contains("LoadModule proxy_fcgi_module modules/mod_proxy_fcgi.so"));
        assert!(conf.contains("LoadModule rewrite_module modules/mod_rewrite.so"));
        assert!(conf.contains("ServerName blog.test"));
        assert!(conf.contains("DocumentRoot \"/Users/dev/sites/blog/public\""));
        assert!(conf.contains("AllowOverride All"));
        assert!(conf.contains(
            "SetHandler \"proxy:unix:/tmp/phlox/run/php-fpm-8.4.23.sock|fcgi://localhost/\""
        ));
        assert!(conf.contains("ServerName legacy.test"));
        assert!(conf.contains(
            "SetHandler \"proxy:unix:/tmp/phlox/run/php-fpm-8.2.32.sock|fcgi://localhost/\""
        ));
        assert!(!conf.contains("PHP_VALUE"));
    }

    #[test]
    fn renders_per_project_fastcgi_php_value_mysql_socket_on_shared_php() {
        let shared_php_socket = PathBuf::from("/tmp/phlox/run/php-fpm-8.4.23.sock");
        let conf = render_httpd_conf(&ApacheHttpdConfig {
            server_root: PathBuf::from("/opt/phlox/runtimes/httpd/2.4.43"),
            listen_port: 18080,
            pid_path: PathBuf::from("/tmp/phlox/run/httpd.pid"),
            run_dir: PathBuf::from("/tmp/phlox/run"),
            logs_dir: PathBuf::from("/tmp/phlox/logs"),
            vhosts: vec![
                ApacheVhostConfig {
                    slug: "app-mysql84".to_string(),
                    domain: "app84.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/app84/public"),
                    php_fpm_socket: shared_php_socket.clone(),
                    mysql_socket: Some(PathBuf::from("/tmp/phlox/run/mysql-8.4.13.1.sock")),
                    php_error_log: Some(PathBuf::from("/tmp/phlox/logs/projects/app-mysql84.log")),
                },
                ApacheVhostConfig {
                    slug: "app-mysql80".to_string(),
                    domain: "app80.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/app80/public"),
                    php_fpm_socket: shared_php_socket.clone(),
                    mysql_socket: Some(PathBuf::from("/tmp/phlox/run/mysql-8.0.46.sock")),
                    php_error_log: None,
                },
                ApacheVhostConfig {
                    slug: "app-sqlite".to_string(),
                    domain: "sqlite.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/sqlite"),
                    php_fpm_socket: shared_php_socket,
                    mysql_socket: None,
                    php_error_log: Some(PathBuf::from("/tmp/phlox/logs/projects/app-sqlite.log")),
                },
            ],
            modules: None,
        });

        let vhosts: Vec<&str> = conf
            .split("<VirtualHost 127.0.0.1:18080>")
            .skip(1)
            .collect();
        assert_eq!(vhosts.len(), 3);

        assert!(vhosts[0].contains("ServerName app84.test"));
        assert!(vhosts[0].contains(
            "ProxyFCGISetEnvIf \"true\" PHP_VALUE \"log_errors=On\\nerror_log=/tmp/phlox/logs/projects/app-mysql84.log\\nmysqli.default_socket=/tmp/phlox/run/mysql-8.4.13.1.sock\\npdo_mysql.default_socket=/tmp/phlox/run/mysql-8.4.13.1.sock\""
        ));

        assert!(vhosts[1].contains("ServerName app80.test"));
        assert!(vhosts[1].contains(
            "ProxyFCGISetEnvIf \"true\" PHP_VALUE \"mysqli.default_socket=/tmp/phlox/run/mysql-8.0.46.sock\\npdo_mysql.default_socket=/tmp/phlox/run/mysql-8.0.46.sock\""
        ));

        assert!(vhosts[2].contains("ServerName sqlite.test"));
        assert!(vhosts[2].contains(
            "ProxyFCGISetEnvIf \"true\" PHP_VALUE \"log_errors=On\\nerror_log=/tmp/phlox/logs/projects/app-sqlite.log\""
        ));
        assert!(!vhosts[2].contains("mysqli.default_socket"));
        assert!(conf.contains("ErrorLog \"/tmp/phlox/logs/httpd.log\""));
    }

    #[test]
    fn builds_caddy_json_with_http_and_https_routes_and_admin_api() {
        let config = build_caddy_config(&CaddyConfig {
            admin_addr: "127.0.0.1:12019".to_string(),
            http_port: 18000,
            https_port: 18443,
            routes: vec![
                CaddyRouteConfig {
                    domain: "app.test".to_string(),
                    protocol: "http".to_string(),
                    upstream: "127.0.0.1:18080".to_string(),
                },
                CaddyRouteConfig {
                    domain: "secure.test".to_string(),
                    protocol: "https".to_string(),
                    upstream: "127.0.0.1:18081".to_string(),
                },
            ],
            redirect_http_to_https: true,
            storage_dir: Some(PathBuf::from("/tmp/phlox/caddy")),
        });

        assert_eq!(config["admin"]["listen"], "127.0.0.1:12019");
        assert_eq!(config["storage"]["module"], "file_system");
        assert_eq!(config["storage"]["root"], "/tmp/phlox/caddy");
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["listen"],
            json!([":18000"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["automatic_https"]["disable"],
            json!(true)
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["match"][0]["host"],
            json!(["app.test"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["handle"][0]["upstreams"]
                [0]["dial"],
            json!("127.0.0.1:18080")
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_https"]["routes"][0]["handle"][0]["upstreams"]
                [0]["dial"],
            json!("127.0.0.1:18081")
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][1]["match"][0]["host"],
            json!(["secure.test"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][1]["handle"][0]["handler"],
            json!("static_response")
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][1]["handle"][0]
                ["status_code"],
            json!(308)
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_http"]["routes"][1]["handle"][0]["headers"]
                ["Location"],
            json!(["https://secure.test:18443{http.request.uri}"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_https"]["listen"],
            json!([":18443"])
        );
        assert_eq!(
            config["apps"]["http"]["servers"]["phlox_https"]["automatic_https"]
                ["disable_redirects"],
            json!(true)
        );
        assert_eq!(
            config["apps"]["tls"]["automation"]["policies"][0]["subjects"],
            json!(["secure.test"])
        );
        assert_eq!(
            config["apps"]["tls"]["automation"]["policies"][0]["issuers"],
            json!([{ "module": "internal" }])
        );
    }

    #[test]
    fn renders_nginx_conf_with_isolated_dirs_try_files_and_php_value() {
        let conf = render_nginx_conf(&NginxConfig {
            listen_port: DEFAULT_NGINX_PORT,
            pid_path: PathBuf::from("/tmp/phlox/run/nginx/nginx.pid"),
            run_dir: PathBuf::from("/tmp/phlox/run/nginx"),
            logs_dir: PathBuf::from("/tmp/phlox/logs/services"),
            servers: vec![
                NginxServerConfig {
                    domain: "api.test".to_string(),
                    document_root: PathBuf::from("/Users/dev/sites/api/public"),
                    php_fpm_socket: PathBuf::from("/tmp/phlox/run/php-fpm-8.4.23.sock"),
                    mysql_socket: Some(PathBuf::from("/tmp/phlox/run/mysql-8.4.13.1.sock")),
                    php_error_log: Some(PathBuf::from("/tmp/phlox/logs/projects/api.log")),
                },
                NginxServerConfig {
                    domain: "static.test".to_string(),
                    document_root: PathBuf::from("/Users/Jane Doe/sites/static"),
                    php_fpm_socket: PathBuf::from("/Users/Jane Doe/.phlox/run/php-fpm-8.3.32.sock"),
                    mysql_socket: None,
                    php_error_log: None,
                },
            ],
        });

        assert!(conf.contains("pid \"/tmp/phlox/run/nginx/nginx.pid\";"));
        assert!(conf.contains("error_log \"/tmp/phlox/logs/services/nginx.log\" warn;"));
        assert!(conf.contains("client_body_temp_path \"/tmp/phlox/run/nginx/client_body\";"));
        assert!(conf.contains("fastcgi_temp_path \"/tmp/phlox/run/nginx/fastcgi\";"));
        assert!(conf.contains("image/gif gif;"));
        assert!(conf.contains("text/plain txt;"));
        assert!(conf.contains("text/xml xml;"));
        assert!(conf.contains("application/pdf pdf;"));
        assert!(conf.contains("image/avif avif;"));
        assert!(conf.contains("font/ttf ttf;"));
        assert!(conf.contains("font/otf otf;"));
        assert!(conf.contains("application/wasm wasm;"));
        assert!(conf.contains("listen 127.0.0.1:18081;"));
        assert!(conf.contains("server_name api.test;"));
        assert!(conf.contains("root \"/Users/dev/sites/api/public\";"));
        assert!(conf.contains("try_files $uri $uri/ /index.php?$query_string;"));
        assert!(conf.contains("fastcgi_pass \"unix:/tmp/phlox/run/php-fpm-8.4.23.sock\";"));
        assert!(conf.contains("fastcgi_param SERVER_PORT $phlox_server_port;"));
        assert!(conf.contains("map $http_x_forwarded_proto $phlox_server_port"));
        assert!(conf.contains(
            "fastcgi_param PHP_VALUE \"log_errors=On\\nerror_log=/tmp/phlox/logs/projects/api.log\\nmysqli.default_socket=/tmp/phlox/run/mysql-8.4.13.1.sock\\npdo_mysql.default_socket=/tmp/phlox/run/mysql-8.4.13.1.sock\";"
        ));
        assert!(conf.contains("server_name static.test;"));
        assert!(conf.contains("root \"/Users/Jane Doe/sites/static\";"));
        assert!(conf.contains("fastcgi_pass \"unix:/Users/Jane Doe/.phlox/run/php-fpm-8.3.32.sock\";"));
        assert!(conf.contains("location ~ /\\.ht {"));
    }

    #[test]
    fn builds_https_redirect_without_port_on_default_443_and_can_disable_redirect() {
        let with_redirect = build_caddy_config(&CaddyConfig {
            admin_addr: "127.0.0.1:2019".to_string(),
            http_port: DEFAULT_HTTP_PORT,
            https_port: DEFAULT_HTTPS_PORT,
            routes: vec![CaddyRouteConfig {
                domain: "secure.test".to_string(),
                protocol: "https".to_string(),
                upstream: "127.0.0.1:18080".to_string(),
            }],
            redirect_http_to_https: true,
            storage_dir: None,
        });

        assert_eq!(
            with_redirect["apps"]["http"]["servers"]["phlox_http"]["routes"][0]["handle"][0]
                ["headers"]["Location"],
            json!(["https://secure.test{http.request.uri}"])
        );
        assert!(with_redirect.get("storage").is_none());

        let without_redirect = build_caddy_config(&CaddyConfig {
            admin_addr: "127.0.0.1:2019".to_string(),
            http_port: DEFAULT_HTTP_PORT,
            https_port: DEFAULT_HTTPS_PORT,
            routes: vec![CaddyRouteConfig {
                domain: "secure.test".to_string(),
                protocol: "https".to_string(),
                upstream: "127.0.0.1:18080".to_string(),
            }],
            redirect_http_to_https: false,
            storage_dir: None,
        });

        assert!(without_redirect["apps"]["http"]["servers"]
            .get("phlox_http")
            .is_none());
        assert!(without_redirect["apps"]["http"]["servers"]
            .get("phlox_https")
            .is_some());
    }

    #[test]
    fn builds_minimal_caddy_config_when_no_routes_active() {
        let config = build_caddy_config(&CaddyConfig {
            admin_addr: "127.0.0.1:2019".to_string(),
            http_port: 80,
            https_port: 443,
            routes: Vec::new(),
            redirect_http_to_https: true,
            storage_dir: None,
        });

        assert_eq!(config, build_caddy_bootstrap_config("127.0.0.1:2019"));
    }

    #[test]
    fn formats_project_urls_with_and_without_default_ports() {
        assert_eq!(
            project_url("http", "blog.test", 80, 443),
            "http://blog.test"
        );
        assert_eq!(
            project_url("http", "blog.test", 8080, 8443),
            "http://blog.test:8080"
        );
        assert_eq!(
            project_url("https", "blog.test", 80, 443),
            "https://blog.test"
        );
        assert_eq!(
            project_url("https", "blog.test", 8080, 8443),
            "https://blog.test:8443"
        );
    }

    #[test]
    fn provisions_default_php_ini_without_clobbering_user_edits() {
        let dir = std::env::temp_dir().join(format!("phlox-php-ini-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);

        let created = ensure_php_ini(&dir, "8.4.23").expect("provision default php.ini");
        assert_eq!(created, dir.join("config/php/8.4.23/php.ini"));

        let initial = std::fs::read_to_string(&created).expect("read default php.ini");
        assert!(initial.contains("PHP 8.4.23"));
        assert!(initial.contains("memory_limit = 256M"));
        assert!(initial.contains("date.timezone = UTC"));

        // Simulate a user editing memory_limit in their editor.
        let custom = "; custom user config\nmemory_limit = 512M\n";
        std::fs::write(&created, custom).expect("write user edits");

        // Re-running ensure_php_ini must preserve user edits verbatim.
        let second = ensure_php_ini(&dir, "8.4.23").expect("ensure existing php.ini");
        assert_eq!(second, created);

        let after = std::fs::read_to_string(&second).expect("read preserved php.ini");
        assert_eq!(after, custom);

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn renders_configs_safely_with_spaces_quotes_and_special_chars_in_paths() {
        let server_root = PathBuf::from("/Users/Jane Doe/Phlox Runtimes/httpd 2.4");
        let doc_root = PathBuf::from("/Users/Jane Doe/My \"PHP\" Sites/client & co/public");
        let fpm_sock = PathBuf::from("/Users/Jane Doe/.phlox/run/php-fpm-8.4.23.sock");
        let mysql_sock = PathBuf::from("/Users/Jane Doe/.phlox/run/mysql-8.4.13.1.sock");
        let error_log = PathBuf::from("/Users/Jane Doe/.phlox/logs/projects/client\"co\\app.log");

        let fpm_conf = render_php_fpm_conf(&PhpFpmConfig {
            php_version: "8.4.23".to_string(),
            socket_path: fpm_sock.clone(),
            pid_path: PathBuf::from("/Users/Jane Doe/.phlox/run/php-fpm-8.4.23.pid"),
            error_log_path: PathBuf::from("/Users/Jane Doe/.phlox/logs/php-fpm-8.4.23.log"),
        });
        assert!(fpm_conf.contains("listen = /Users/Jane Doe/.phlox/run/php-fpm-8.4.23.sock"));
        assert!(fpm_conf.contains("pid = /Users/Jane Doe/.phlox/run/php-fpm-8.4.23.pid"));

        let httpd_conf = render_httpd_conf(&ApacheHttpdConfig {
            server_root: server_root.clone(),
            listen_port: 18080,
            pid_path: PathBuf::from("/Users/Jane Doe/.phlox/run/httpd.pid"),
            run_dir: PathBuf::from("/Users/Jane Doe/.phlox/run"),
            logs_dir: PathBuf::from("/Users/Jane Doe/.phlox/logs"),
            vhosts: vec![ApacheVhostConfig {
                slug: "client-co".to_string(),
                domain: "client-co.test".to_string(),
                document_root: doc_root,
                php_fpm_socket: fpm_sock,
                mysql_socket: Some(mysql_sock),
                php_error_log: Some(error_log),
            }],
            modules: None,
        });

        assert!(httpd_conf.contains("ServerRoot \"/Users/Jane Doe/Phlox Runtimes/httpd 2.4\""));
        assert!(httpd_conf
            .contains("DocumentRoot \"/Users/Jane Doe/My \\\"PHP\\\" Sites/client & co/public\""));
        assert!(httpd_conf
            .contains("<Directory \"/Users/Jane Doe/My \\\"PHP\\\" Sites/client & co/public\">"));
        assert!(httpd_conf
            .contains("error_log=/Users/Jane Doe/.phlox/logs/projects/client\\\"co\\\\app.log"));
        assert!(httpd_conf
            .contains("mysqli.default_socket=/Users/Jane Doe/.phlox/run/mysql-8.4.13.1.sock"));

        let caddy_json = build_caddy_config(&CaddyConfig {
            admin_addr: "127.0.0.1:2019".to_string(),
            http_port: 80,
            https_port: 443,
            routes: vec![CaddyRouteConfig {
                domain: "client-co.test".to_string(),
                protocol: "https".to_string(),
                upstream: "127.0.0.1:18080".to_string(),
            }],
            redirect_http_to_https: true,
            storage_dir: Some(PathBuf::from("/Users/Jane Doe/.phlox/caddy \"data\"")),
        });
        assert_eq!(
            caddy_json["storage"]["root"],
            "/Users/Jane Doe/.phlox/caddy \"data\""
        );
    }
}
