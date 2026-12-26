//! Configuration: command line, environment, and dotenv config file.
//!
//! Every setting is one clap argument. Its environment name is derived from
//! the flag (`--upload-access` <-> `ALMOND_UPLOAD_ACCESS`, via `env_name`),
//! so the two can never drift apart. Precedence, highest first:
//! command line > process environment > config file > built-in default.
//!
//! Startup order in `main`: [`load_env_file`] (config file and deprecated
//! pre-0.5 names into the process environment, before any thread exists),
//! then [`Config::load`] (parse + cross-field validation).

use std::{ffi::OsString, net::SocketAddr, path::PathBuf, str::FromStr, time::Duration};

use clap::{builder::BoolishValueParser, ArgAction, CommandFactory, FromArgMatches, Parser};
use nostr_sdk::prelude::{FromBech32, PublicKey, ToBech32};

use crate::models::{FeatureMode, ReportAction, UpstreamMode};
use crate::services::cashu::PaidOperation;

/// A configuration error — unreadable config file or cross-field violation.
#[derive(Debug, Clone)]
pub struct ConfigError {
    pub message: String,
}

impl ConfigError {
    fn new(msg: impl Into<String>) -> Self {
        Self {
            message: msg.into(),
        }
    }
}

impl std::fmt::Display for ConfigError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for ConfigError {}

impl ConfigError {
    /// Render the error in clap's command-line style for startup failures.
    #[must_use]
    pub fn cli_message(&self) -> String {
        format!(
            "error: {}\n\nUsage: almond [OPTIONS]\n\nFor more information, try '--help'.",
            self.message
        )
    }
}

const ENV_PREFIX: &str = "ALMOND_";

/// `upload-access` -> `ALMOND_UPLOAD_ACCESS`.
pub(crate) fn env_name(long: &str) -> String {
    format!(
        "{ENV_PREFIX}{}",
        long.to_ascii_uppercase().replace('-', "_")
    )
}

/// `--help` sections: first flag of each group, in declaration order.
const HELP_HEADINGS: &[(&str, &str)] = &[
    ("bind-addr", "Network"),
    ("storage-path", "Storage and retention"),
    ("upload-access", "Access"),
    ("chunk-max-size", "Uploads"),
    ("upstream-servers", "Upstream"),
    ("metrics-token", "Metrics and static files"),
    ("cashu-paid", "Cashu payments (BUD-07)"),
    ("server-list-cache-ttl", "Nostr discovery and filters"),
    ("check-config", "Diagnostics"),
];

const AFTER_HELP: &str = "\
Every option can also be set as environment variable ALMOND_<OPTION>
(e.g. --upload-access = ALMOND_UPLOAD_ACCESS) or in the --config file.
Precedence: command line > environment > config file > managed settings > default.

Durations: 0, 30s, 5m, 24h, 7d.  Sizes: 0, 512KiB, 100MiB, 2GiB.
Booleans: true/false, yes/no, on/off, 1/0; a bare flag (--tls-enabled) means true.
Lists: comma-separated, or repeat the flag.
Logging: RUST_LOG=warn or RUST_LOG=almond=debug (default: info).

Access modes:
  off     disabled
  public  any valid Nostr signature; with --allowed-npubs, only those npubs
  wot     allowlisted npubs plus their 2-hop follow graph (built-in relays)
  dvm     allowlisted npubs plus DVMs announcing --dvm-kinds
          (upload and mirror only; --dvm-relays replaces the built-in relays)

Configuration diagnostics:
  almond --check-config    validate configuration and exit
  almond --print-config    print effective values and their sources (secrets masked)

Examples:
  Public server behind a TLS reverse proxy:
    almond --public-url https://blossom.example.com --storage-path /var/lib/almond
  Private server, only the listed npubs may upload and mirror:
    almond --public-url https://blossom.example.com --allowed-npubs npub1...,npub1...

Glossary: BUD-xx are Blossom upgrade documents; HLS is HTTP Live Streaming;
a server tag is a Nostr 'server' tag naming this host; a custom upstream origin
is a client-supplied ?origin/?xs source; transparent caching is ALMOND_UPSTREAM_MODE=proxy.

Terms (Blossom, BUD-xx, WoT, DVM, Cashu) and every setting in detail:
https://flox1an.github.io/almond/";

/// Every Almond setting, parsed and validated.
#[derive(Parser, Debug, Clone, PartialEq, serde::Serialize)]
#[command(
    name = "almond",
    version,
    about = "Almond — a Blossom media server",
    after_help = AFTER_HELP
)]
pub struct Config {
    /// dotenv file with ALMOND_* settings; defaults to ./.env in the working directory if present
    #[arg(long, value_name = "FILE")]
    pub config: Option<PathBuf>,

    /// Enable the /admin web UI, admin REST API, and managed config.json (false = headless CLI/env mode)
    #[arg(long, value_name = "BOOL", default_value_t = true, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub admin_enabled: bool,
    /// Deployment-owned administrator Nostr public keys
    #[arg(long, value_name = "NPUB", value_delimiter = ',', value_parser = parse_npub)]
    pub admin_npubs: Vec<PublicKey>,
    /// Managed settings JSON file (defaults to <storage-path>/config.json in standalone mode; set to 'none' to disable)
    #[arg(long, value_name = "FILE")]
    pub managed_config: Option<PathBuf>,

    // ── Network ────────────────────────────────────────────────────────────
    /// Listen address (literal IP:port)
    #[arg(long, value_name = "IP:PORT", default_value = "127.0.0.1:3000")]
    pub bind_addr: SocketAddr,
    /// Public origin used in blob descriptors, no trailing slash;
    /// defaults to http://127.0.0.1:3000 (https:// with --tls-enabled), independent of --bind-addr
    #[arg(long, value_name = "URL")]
    pub public_url: Option<String>,
    /// Exact origins allowed to read /metrics, /_wot and /_upstream cross-origin; * is not a wildcard
    #[arg(long, value_name = "ORIGIN", value_delimiter = ',', value_parser = trimmed::<String>)]
    pub cors_origins: Vec<String>,
    /// Terminate TLS in Almond itself (leave off behind a TLS proxy)
    #[arg(long, value_name = "BOOL", default_value_t = false, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub tls_enabled: bool,
    /// TLS certificate path
    #[arg(long, value_name = "PATH", default_value = "./cert.pem")]
    pub tls_cert: PathBuf,
    /// TLS private key path
    #[arg(long, value_name = "PATH", default_value = "./key.pem")]
    pub tls_key: PathBuf,
    /// Generate a self-signed pair when cert/key are missing (development only)
    #[arg(long, value_name = "BOOL", default_value_t = false, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub tls_self_signed: bool,

    // ── Storage and retention ──────────────────────────────────────────────
    /// Storage root (uploads/, upstream-cache/, temp/, quarantine/, reports/)
    #[arg(long, value_name = "PATH", default_value = "./files")]
    pub storage_path: PathBuf,
    /// Total size limit across uploads and upstream cache, 0 = unlimited
    #[arg(long, value_name = "SIZE", default_value = "0", value_parser = parse_size)]
    pub storage_max_size: u64,
    /// Total number of completed blobs, 0 = unlimited
    #[arg(long, value_name = "COUNT", default_value_t = 0)]
    pub storage_max_files: usize,
    /// Refuse writes (HTTP 507) below this much free disk space
    #[arg(long, value_name = "SIZE", default_value = "256MiB", value_parser = parse_size)]
    pub storage_min_free: u64,
    /// Absolute size limit for one blob
    #[arg(long, value_name = "SIZE", default_value = "500MiB", value_parser = parse_size)]
    pub blob_max_size: u64,
    /// Expiry and capacity cleanup cadence (> 0)
    #[arg(long, value_name = "DURATION", default_value = "30s", value_parser = parse_duration)]
    pub cleanup_interval: Duration,
    /// Maximum age of uploaded blobs, 0 = keep forever
    #[arg(long, value_name = "DURATION", default_value = "0", value_parser = parse_duration)]
    pub upload_max_age: Duration,
    /// Lifetime of transparent upstream cache entries, 0 = no TTL
    #[arg(long, value_name = "DURATION", default_value = "1d", value_parser = parse_duration)]
    pub upstream_cache_ttl: Duration,
    /// S3-compatible endpoint (set all four S3 options or none)
    #[arg(long, value_name = "URL")]
    pub s3_endpoint: Option<String>,
    /// S3 bucket
    #[arg(long, value_name = "NAME")]
    pub s3_bucket: Option<String>,
    /// S3 access key id (prefer env/config file: arguments are visible in ps)
    #[arg(long, value_name = "SECRET")]
    pub s3_access_key_id: Option<String>,
    /// S3 secret access key (prefer env/config file: arguments are visible in ps)
    #[arg(long, value_name = "SECRET")]
    pub s3_secret_access_key: Option<String>,
    /// S3 region used for SigV4 signing ("auto" suits Cloudflare R2)
    #[arg(long, value_name = "REGION", default_value = "auto")]
    pub s3_region: String,
    /// Address buckets as <endpoint>/<bucket> (MinIO, Garage) instead of <bucket>.<endpoint>
    #[arg(long, value_name = "BOOL", default_value_t = false, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub s3_force_path_style: bool,

    // ── Access ─────────────────────────────────────────────────────────────
    /// Who may upload: off, public, wot or dvm
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        ignore_case = true,
        hide_possible_values = true,
        default_value = "public"
    )]
    pub upload_access: FeatureMode,
    /// Who may mirror: off, public, wot or dvm
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        ignore_case = true,
        hide_possible_values = true,
        default_value = "public"
    )]
    pub mirror_access: FeatureMode,
    /// Who may supply client upstream hints (?origin, ?xs, ?server): off, public or wot
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        ignore_case = true,
        hide_possible_values = true,
        default_value = "off"
    )]
    pub custom_origin_access: FeatureMode,
    /// Who may file BUD-09 reports: off, public or wot
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        ignore_case = true,
        hide_possible_values = true,
        default_value = "off"
    )]
    pub report_access: FeatureMode,
    /// What a report does to a local blob
    #[arg(
        long,
        value_name = "ACTION",
        value_enum,
        ignore_case = true,
        default_value = "quarantine"
    )]
    pub report_action: ReportAction,
    /// Serve /list
    #[arg(long, value_name = "BOOL", default_value_t = true, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub list_enabled: bool,
    /// Serve the homepage
    #[arg(long, value_name = "BOOL", default_value_t = true, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub homepage_enabled: bool,
    /// Allowlisted npubs; strict whitelist with public mode, WoT roots, required for delete
    #[arg(long, value_name = "NPUB", value_delimiter = ',', value_parser = parse_npub)]
    pub allowed_npubs: Vec<PublicKey>,
    /// Longest accepted authorization token lifetime (> 0)
    #[arg(long, value_name = "DURATION", default_value = "24h", value_parser = parse_duration)]
    pub auth_max_ttl: Duration,
    /// Tolerated clock skew for authorization events
    #[arg(long, value_name = "DURATION", default_value = "30s", value_parser = parse_duration)]
    pub auth_clock_skew: Duration,
    /// Require a matching server tag in authorization events
    #[arg(long, value_name = "BOOL", default_value_t = false, num_args = 0..=1, default_missing_value = "true", action = ArgAction::Set, value_parser = BoolishValueParser::new())]
    pub auth_require_server_tag: bool,

    // ── Uploads ────────────────────────────────────────────────────────────
    /// Size limit for one resumable-upload chunk (<= --blob-max-size)
    #[arg(long, value_name = "SIZE", default_value = "100MiB", value_parser = parse_size)]
    pub chunk_max_size: u64,
    /// Abandoned resumable uploads are removed after this long
    #[arg(long, value_name = "DURATION", default_value = "30m", value_parser = parse_duration)]
    pub chunk_session_timeout: Duration,
    /// Concurrent resumable upload sessions
    #[arg(long, value_name = "COUNT", default_value_t = 128)]
    pub chunk_max_sessions: usize,
    /// Concurrent resumable upload sessions per pubkey
    #[arg(long, value_name = "COUNT", default_value_t = 8)]
    pub chunk_max_sessions_per_pubkey: usize,
    /// Parallel segment fetches for an explicit HLS mirror
    #[arg(long, value_name = "COUNT", default_value_t = 4)]
    pub hls_mirror_concurrency: usize,

    // ── Upstream ───────────────────────────────────────────────────────────
    /// Trusted upstream Blossom origins
    #[arg(long, value_name = "URL", value_delimiter = ',', value_parser = trimmed::<String>)]
    pub upstream_servers: Vec<String>,
    /// How upstream blobs are delivered
    #[arg(
        long,
        value_name = "MODE",
        value_enum,
        ignore_case = true,
        default_value = "proxy"
    )]
    pub upstream_mode: UpstreamMode,
    /// Largest upstream blob that is cached (larger ones are only proxied)
    #[arg(long, value_name = "SIZE", default_value = "100MiB", value_parser = parse_size)]
    pub upstream_max_download_size: u64,

    // ── Metrics and static files ───────────────────────────────────────────
    /// Bearer token for /metrics; /metrics is disabled while unset
    #[arg(long, value_name = "SECRET")]
    pub metrics_token: Option<String>,
    /// Directory of static files served at /<sha256>; the manifest is not served
    #[arg(long, value_name = "PATH")]
    pub serve_files_path: Option<PathBuf>,
    /// Manifest fallback directory when --serve-files-path is not writable; defaults to --storage-path
    #[arg(long, value_name = "PATH")]
    pub serve_files_manifest_dir: Option<PathBuf>,
    /// Manifest file name
    #[arg(long, value_name = "NAME", default_value = "manifest-sha256.txt")]
    pub serve_files_manifest_name: String,
    /// Manifest rebuild interval; 0 disables periodic refresh
    #[arg(long, value_name = "DURATION", default_value = "1h", value_parser = parse_duration)]
    pub serve_files_refresh_interval: Duration,

    // ── Cashu payments (BUD-07) ────────────────────────────────────────────
    /// Operations that require payment
    #[arg(
        long,
        value_name = "OP",
        value_enum,
        ignore_case = true,
        value_delimiter = ','
    )]
    pub cashu_paid: Vec<PaidOperation>,
    /// Price in sats per MiB
    #[arg(long, value_name = "SATS", default_value_t = 1)]
    pub cashu_price_per_mib: u64,
    /// The one accepted mint; required when --cashu-paid is set
    #[arg(long, value_name = "URL")]
    pub cashu_mint: Option<String>,
    /// Wallet database path
    #[arg(long, value_name = "PATH", default_value = "./cashu_wallet.db")]
    pub cashu_wallet_path: PathBuf,

    // ── Nostr discovery and filters ────────────────────────────────────────
    /// Cache lifetime of an author's Blossom server list
    #[arg(long, value_name = "DURATION", default_value = "24h", value_parser = parse_duration)]
    pub server_list_cache_ttl: Duration,
    /// Event kinds admitted in dvm mode (e.g. 5207); required when upload or mirror access is dvm
    #[arg(long, value_name = "KIND", value_delimiter = ',', value_parser = trimmed::<u16>)]
    pub dvm_kinds: Vec<u16>,
    /// WebSocket relays queried for DVM announcements; empty uses built-in seed relays
    #[arg(long, value_name = "URL", value_delimiter = ',', value_parser = trimmed::<String>)]
    pub dvm_relays: Vec<String>,
    /// DVM announcement refresh interval (> 0)
    #[arg(long, value_name = "DURATION", default_value = "5m", value_parser = parse_duration)]
    pub dvm_refresh_interval: Duration,

    // ── Diagnostics ────────────────────────────────────────────────────────
    /// Validate configuration and exit without starting the server
    #[arg(long, action = ArgAction::SetTrue, conflicts_with = "print_config")]
    #[serde(skip)]
    pub check_config: bool,
    /// Print effective configuration with sources (secrets masked) and exit
    #[arg(long, action = ArgAction::SetTrue)]
    #[serde(skip)]
    pub print_config: bool,
}

impl Config {
    /// Parse the real command line and process environment.
    ///
    /// Prints help/version or a clap usage error and exits on its own;
    /// returns `Err` only for cross-field violations.
    pub fn load() -> Result<Self, ConfigError> {
        let matches = Self::command_with_env().get_matches();
        Self::from_arg_matches(&matches)
            .map_err(|e| ConfigError::new(e.to_string()))?
            .validate()
    }

    /// Built-in defaults only: reads neither argv nor the process
    /// environment. Override fields, then pass to [`crate::build_state`],
    /// which checks them, or call [`Config::validate`] for normalization.
    #[must_use]
    pub fn defaults() -> Self {
        Self::try_parse_from(["almond"]).expect("built-in defaults parse")
    }

    /// The clap command with every argument bound to its `ALMOND_*` variable.
    pub(crate) fn command_with_env() -> clap::Command {
        let mut heading = None;
        Self::command().mut_args(move |arg| {
            let Some(long) = arg.get_long() else {
                return arg;
            };
            if let Some((_, h)) = HELP_HEADINGS.iter().find(|(first, _)| *first == long) {
                heading = Some(*h);
            }
            if matches!(long, "check-config" | "print-config") {
                arg.action(ArgAction::SetTrue).help_heading(heading)
            } else {
                let name = env_name(long);
                arg.env(name).hide_env_values(true).help_heading(heading)
            }
        })
    }

    /// The default `public_url` depends on `tls_enabled` and does not follow
    /// `bind_addr` (the public origin may be a proxy URL).
    #[must_use]
    pub fn public_url(&self) -> String {
        self.public_url.clone().unwrap_or_else(|| {
            let scheme = if self.tls_enabled { "https" } else { "http" };
            format!("{scheme}://127.0.0.1:3000")
        })
    }

    /// Fallback directory for serve-files manifests when the served directory
    /// is not writable. Defaults to the persistent storage root, not `/tmp`.
    #[must_use]
    pub fn serve_files_manifest_dir(&self) -> PathBuf {
        self.serve_files_manifest_dir
            .clone()
            .unwrap_or_else(|| self.storage_path.clone())
    }

    /// Cross-field validation; also normalizes a blank `metrics_token`.
    pub fn validate(mut self) -> Result<Self, ConfigError> {
        self.check()?;
        // A blank token would enable /metrics behind an empty secret.
        self.metrics_token = self.metrics_token.filter(|t| !t.trim().is_empty());
        Ok(self)
    }

    pub(crate) fn check(&self) -> Result<(), ConfigError> {
        fn flag_env(long: &str) -> String {
            format!("--{long} / {}", env_name(long))
        }

        let s3 = [
            ("s3-endpoint", &self.s3_endpoint),
            ("s3-bucket", &self.s3_bucket),
            ("s3-access-key-id", &self.s3_access_key_id),
            ("s3-secret-access-key", &self.s3_secret_access_key),
        ];
        let s3_set = s3.iter().filter(|(_, o)| o.is_some()).count();
        if s3_set != 0 && s3_set != s3.len() {
            let names = s3
                .iter()
                .map(|(flag, _)| flag_env(flag))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(ConfigError::new(format!(
                "Incomplete S3 configuration: {names} must be set together"
            )));
        }
        if self.s3_region.is_empty()
            || !self
                .s3_region
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(ConfigError::new(format!(
                "invalid value for {}: must be a region name such as auto or us-east-1",
                flag_env("s3-region")
            )));
        }
        if self.cleanup_interval.is_zero() {
            return Err(ConfigError::new(format!(
                "invalid value for {}: must be greater than zero",
                flag_env("cleanup-interval")
            )));
        }
        if self.auth_max_ttl.is_zero() {
            return Err(ConfigError::new(format!(
                "invalid value for {}: must be greater than zero",
                flag_env("auth-max-ttl")
            )));
        }
        if self.dvm_refresh_interval.is_zero() {
            return Err(ConfigError::new(format!(
                "invalid value for {}: must be greater than zero",
                flag_env("dvm-refresh-interval")
            )));
        }
        if self.chunk_max_size > self.blob_max_size {
            return Err(ConfigError::new(format!(
                "{} must not exceed {}",
                flag_env("chunk-max-size"),
                flag_env("blob-max-size")
            )));
        }
        if cfg!(not(feature = "cashu")) && !self.cashu_paid.is_empty() {
            return Err(ConfigError::new(format!(
                "{} is set but almond was built without the cashu feature",
                flag_env("cashu-paid")
            )));
        }
        if !self.cashu_paid.is_empty()
            && !self.cashu_mint.as_deref().is_some_and(|m| !m.contains(','))
        {
            return Err(ConfigError::new(format!(
                "{} requires exactly one {}",
                flag_env("cashu-paid"),
                flag_env("cashu-mint")
            )));
        }
        if self.report_access.requires_dvm() {
            return Err(ConfigError::new(format!(
                "invalid value for {}: dvm is only supported for --upload-access and --mirror-access",
                flag_env("report-access")
            )));
        }
        if self.custom_origin_access.requires_dvm() {
            return Err(ConfigError::new(format!(
                "invalid value for {}: dvm is only supported for --upload-access and --mirror-access",
                flag_env("custom-origin-access")
            )));
        }
        if (self.upload_access.requires_dvm() || self.mirror_access.requires_dvm())
            && self.dvm_kinds.is_empty()
        {
            return Err(ConfigError::new(format!(
                "{} must be set when {} or {} is dvm",
                flag_env("dvm-kinds"),
                flag_env("upload-access"),
                flag_env("mirror-access")
            )));
        }
        Ok(())
    }

    /// Parse from `ALMOND_*` pairs without touching the process environment.
    /// Empty values count as unset, exactly as for real env vars.
    #[cfg(test)]
    pub fn from_map(map: &std::collections::HashMap<String, String>) -> Result<Self, ConfigError> {
        let mut argv = vec![OsString::from("almond")];
        for (name, value) in map.iter().filter(|(_, v)| !v.is_empty()) {
            let flag = name
                .strip_prefix(ENV_PREFIX)
                .ok_or_else(|| ConfigError::new(format!("not an ALMOND_ name: {name}")))?
                .to_ascii_lowercase()
                .replace('_', "-");
            if matches!(flag.as_str(), "check-config" | "print-config") {
                continue;
            }
            argv.push(format!("--{flag}={value}").into());
        }
        let matches = Self::command()
            .try_get_matches_from(argv)
            .map_err(|e| ConfigError::new(e.to_string()))?;
        Self::from_arg_matches(&matches)
            .map_err(|e| ConfigError::new(e.to_string()))?
            .validate()
    }
}

// ---------------------------------------------------------------------------
// Effective configuration report (--print-config)
// ---------------------------------------------------------------------------

trait ConfigValue {
    fn is_unset(&self) -> bool {
        false
    }
    fn render(&self) -> String;
}

impl ConfigValue for bool {
    fn render(&self) -> String {
        self.to_string()
    }
}
impl ConfigValue for u64 {
    fn render(&self) -> String {
        self.to_string()
    }
}
impl ConfigValue for u16 {
    fn render(&self) -> String {
        self.to_string()
    }
}
impl ConfigValue for usize {
    fn render(&self) -> String {
        self.to_string()
    }
}
impl ConfigValue for String {
    fn render(&self) -> String {
        self.clone()
    }
}
impl ConfigValue for PathBuf {
    fn render(&self) -> String {
        self.display().to_string()
    }
}
impl ConfigValue for SocketAddr {
    fn render(&self) -> String {
        self.to_string()
    }
}
impl ConfigValue for Duration {
    fn render(&self) -> String {
        let secs = self.as_secs();
        if secs == 0 {
            "0".to_owned()
        } else if secs.is_multiple_of(86_400) {
            format!("{}d", secs / 86_400)
        } else if secs.is_multiple_of(3_600) {
            format!("{}h", secs / 3_600)
        } else if secs.is_multiple_of(60) {
            format!("{}m", secs / 60)
        } else {
            format!("{secs}s")
        }
    }
}
impl ConfigValue for PublicKey {
    fn render(&self) -> String {
        self.to_bech32().unwrap_or_else(|_| self.to_hex())
    }
}
impl ConfigValue for FeatureMode {
    fn render(&self) -> String {
        self.as_str().to_owned()
    }
}
impl ConfigValue for UpstreamMode {
    fn render(&self) -> String {
        self.as_str().to_owned()
    }
}
impl ConfigValue for ReportAction {
    fn render(&self) -> String {
        self.as_str().to_owned()
    }
}
impl ConfigValue for PaidOperation {
    fn render(&self) -> String {
        self.as_str().to_owned()
    }
}
impl<T: ConfigValue> ConfigValue for Option<T> {
    fn is_unset(&self) -> bool {
        self.is_none()
    }
    fn render(&self) -> String {
        self.as_ref()
            .map_or_else(|| "<unset>".to_owned(), ConfigValue::render)
    }
}
impl<T: ConfigValue> ConfigValue for Vec<T> {
    fn is_unset(&self) -> bool {
        self.is_empty()
    }
    fn render(&self) -> String {
        if self.is_empty() {
            "<unset>".to_owned()
        } else {
            self.iter()
                .map(ConfigValue::render)
                .collect::<Vec<_>>()
                .join(",")
        }
    }
}

fn config_env_name(field: &str) -> String {
    format!("ALMOND_{}", field.to_ascii_uppercase())
}

fn secret_field(field: &str) -> bool {
    matches!(
        field,
        "s3_access_key_id" | "s3_secret_access_key" | "metrics_token"
    )
}

fn render_config_value<T: ConfigValue>(value: &T, secret: bool) -> String {
    if secret && !value.is_unset() {
        "<masked>".to_owned()
    } else {
        value.render()
    }
}

impl Config {
    /// Render the effective configuration with one line per `ALMOND_*`
    /// setting and its source. Secret values are masked.
    #[must_use]
    pub fn render_effective_config(&self) -> String {
        self.render_effective_config_with(crate::admin::effective_source)
    }

    fn render_effective_config_with<F>(&self, source_of: F) -> String
    where
        F: Fn(&str) -> &'static str,
    {
        macro_rules! row {
            ($cfg:expr, $field:ident) => {{
                let name = stringify!($field);
                format!(
                    "{}={}  # {}\n",
                    config_env_name(name),
                    render_config_value(&$cfg.$field, secret_field(name)),
                    source_of(name)
                )
            }};
            ($cfg:expr, $field:ident => $value:expr) => {{
                let name = stringify!($field);
                format!(
                    "{}={}  # {}\n",
                    config_env_name(name),
                    render_config_value(&$value, secret_field(name)),
                    source_of(name)
                )
            }};
        }

        let mut out = String::from(
            "# Effective Almond configuration (secrets masked)\n\
             # Format: ALMOND_NAME=value  # source (cli, environment, config file, managed, default)\n",
        );
        out.push_str(&row!(self, config));
        out.push_str(&row!(self, admin_enabled));
        out.push_str(&row!(self, admin_npubs));
        out.push_str(&row!(self, managed_config => crate::admin::effective_managed_path(self)));
        out.push_str(&row!(self, bind_addr));
        out.push_str(&row!(self, public_url => self.public_url()));
        out.push_str(&row!(self, cors_origins));
        out.push_str(&row!(self, tls_enabled));
        out.push_str(&row!(self, tls_cert));
        out.push_str(&row!(self, tls_key));
        out.push_str(&row!(self, tls_self_signed));
        out.push_str(&row!(self, storage_path));
        out.push_str(&row!(self, storage_max_size));
        out.push_str(&row!(self, storage_max_files));
        out.push_str(&row!(self, storage_min_free));
        out.push_str(&row!(self, blob_max_size));
        out.push_str(&row!(self, cleanup_interval));
        out.push_str(&row!(self, upload_max_age));
        out.push_str(&row!(self, upstream_cache_ttl));
        out.push_str(&row!(self, s3_endpoint));
        out.push_str(&row!(self, s3_bucket));
        out.push_str(&row!(self, s3_access_key_id));
        out.push_str(&row!(self, s3_secret_access_key));
        out.push_str(&row!(self, s3_region));
        out.push_str(&row!(self, s3_force_path_style));
        out.push_str(&row!(self, upload_access));
        out.push_str(&row!(self, mirror_access));
        out.push_str(&row!(self, custom_origin_access));
        out.push_str(&row!(self, report_access));
        out.push_str(&row!(self, report_action));
        out.push_str(&row!(self, list_enabled));
        out.push_str(&row!(self, homepage_enabled));
        out.push_str(&row!(self, allowed_npubs));
        out.push_str(&row!(self, auth_max_ttl));
        out.push_str(&row!(self, auth_clock_skew));
        out.push_str(&row!(self, auth_require_server_tag));
        out.push_str(&row!(self, chunk_max_size));
        out.push_str(&row!(self, chunk_session_timeout));
        out.push_str(&row!(self, chunk_max_sessions));
        out.push_str(&row!(self, chunk_max_sessions_per_pubkey));
        out.push_str(&row!(self, hls_mirror_concurrency));
        out.push_str(&row!(self, upstream_servers));
        out.push_str(&row!(self, upstream_mode));
        out.push_str(&row!(self, upstream_max_download_size));
        out.push_str(&row!(self, metrics_token));
        out.push_str(&row!(self, serve_files_path));
        out.push_str(&row!(self, serve_files_manifest_dir => self.serve_files_manifest_dir()));
        out.push_str(&row!(self, serve_files_manifest_name));
        out.push_str(&row!(self, serve_files_refresh_interval));
        out.push_str(&row!(self, cashu_paid));
        out.push_str(&row!(self, cashu_price_per_mib));
        out.push_str(&row!(self, cashu_mint));
        out.push_str(&row!(self, cashu_wallet_path));
        out.push_str(&row!(self, server_list_cache_ttl));
        out.push_str(&row!(self, dvm_kinds));
        out.push_str(&row!(self, dvm_relays));
        out.push_str(&row!(self, dvm_refresh_interval));
        out
    }
}

// ---------------------------------------------------------------------------
// Config file and deprecated names
// ---------------------------------------------------------------------------

/// Load the config file into the process environment, then translate
/// deprecated pre-0.5 names. Real env vars always win over the file;
/// an empty `ALMOND_*` value counts as unset everywhere.
///
/// Must run before any other thread exists (it calls `set_var`).
/// Returns deprecation warnings to log once tracing is up.
pub fn load_env_file() -> Result<Vec<String>, ConfigError> {
    crate::admin::capture_environment();
    remove_empty_almond_vars();
    let path = config_path_from_args(std::env::args_os())
        .or_else(|| std::env::var_os(env_name("config")).map(PathBuf::from))
        .or_else(|| Some(PathBuf::from(".env")).filter(|p| p.exists()));
    if let Some(path) = path {
        dotenvy::from_path(&path).map_err(|e| {
            ConfigError::new(format!("Cannot load config file {}: {e}", path.display()))
        })?;
    }
    crate::admin::capture_dotenv();
    remove_empty_almond_vars();

    let (translated, warnings) = translate_legacy(|name| std::env::var(name).ok());
    crate::admin::capture_translated(translated.iter().map(|(name, _)| name.clone()).collect());
    for (name, value) in translated {
        std::env::set_var(name, value);
    }
    crate::admin::capture_external();
    crate::admin::install_managed()?;
    crate::admin::install_image_defaults();
    Ok(warnings)
}

/// clap would reject `ALMOND_X=` as "value required"; treat it as unset.
fn remove_empty_almond_vars() {
    for (name, value) in std::env::vars_os() {
        if value.is_empty() && name.to_str().is_some_and(|n| n.starts_with(ENV_PREFIX)) {
            std::env::remove_var(name);
        }
    }
}

/// `--config FILE` / `--config=FILE`, found before clap runs because the
/// file has to be in the environment by then.
fn config_path_from_args(args: impl IntoIterator<Item = OsString>) -> Option<PathBuf> {
    let mut args = args.into_iter();
    while let Some(arg) = args.next() {
        if arg == "--config" {
            return args.next().map(PathBuf::from);
        }
        if let Some(path) = arg.to_str().and_then(|a| a.strip_prefix("--config=")) {
            return Some(PathBuf::from(path));
        }
    }
    None
}

enum Legacy {
    /// Same value under the new name.
    Same,
    /// Old value was a bare number in this unit; append it.
    Unit(&'static str),
    /// Old feature switch also accepted true/false.
    Mode,
}

// ponytail: deprecated aliases for pre-0.5 deployments; delete this table
// and `translate_legacy` once those are migrated.
const LEGACY: &[(&str, &str, Legacy)] = &[
    ("BIND_ADDR", "BIND_ADDR", Legacy::Same),
    ("PUBLIC_URL", "PUBLIC_URL", Legacy::Same),
    ("CORS_ALLOWED_ORIGINS", "CORS_ORIGINS", Legacy::Same),
    ("ENABLE_HTTPS", "TLS_ENABLED", Legacy::Same),
    ("TLS_CERT_PATH", "TLS_CERT", Legacy::Same),
    ("TLS_KEY_PATH", "TLS_KEY", Legacy::Same),
    ("TLS_AUTO_GENERATE", "TLS_SELF_SIGNED", Legacy::Same),
    ("STORAGE_PATH", "STORAGE_PATH", Legacy::Same),
    ("MAX_TOTAL_SIZE", "STORAGE_MAX_SIZE", Legacy::Unit("MiB")),
    ("MAX_TOTAL_FILES", "STORAGE_MAX_FILES", Legacy::Same),
    ("MIN_FREE_DISK_MB", "STORAGE_MIN_FREE", Legacy::Unit("MiB")),
    ("MAX_BLOB_SIZE_MB", "BLOB_MAX_SIZE", Legacy::Unit("MiB")),
    (
        "CLEANUP_INTERVAL_SECS",
        "CLEANUP_INTERVAL",
        Legacy::Unit("s"),
    ),
    ("MAX_FILE_AGE_DAYS", "UPLOAD_MAX_AGE", Legacy::Unit("d")),
    (
        "MAX_UPSTREAM_CACHE_TTL_DAYS",
        "UPSTREAM_CACHE_TTL",
        Legacy::Unit("d"),
    ),
    ("FEATURE_UPLOAD_ENABLED", "UPLOAD_ACCESS", Legacy::Mode),
    ("FEATURE_MIRROR_ENABLED", "MIRROR_ACCESS", Legacy::Mode),
    (
        "FEATURE_CUSTOM_UPSTREAM_ORIGIN_ENABLED",
        "CUSTOM_ORIGIN_ACCESS",
        Legacy::Mode,
    ),
    ("FEATURE_REPORT_ENABLED", "REPORT_ACCESS", Legacy::Mode),
    ("REPORT_ACTION", "REPORT_ACTION", Legacy::Same),
    ("FEATURE_LIST_ENABLED", "LIST_ENABLED", Legacy::Same),
    ("FEATURE_HOMEPAGE_ENABLED", "HOMEPAGE_ENABLED", Legacy::Same),
    ("ALLOWED_NPUBS", "ALLOWED_NPUBS", Legacy::Same),
    ("AUTH_MAX_TTL_SECS", "AUTH_MAX_TTL", Legacy::Unit("s")),
    ("AUTH_CLOCK_SKEW_SECS", "AUTH_CLOCK_SKEW", Legacy::Unit("s")),
    (
        "AUTH_REQUIRE_SERVER_TAG",
        "AUTH_REQUIRE_SERVER_TAG",
        Legacy::Same,
    ),
    ("MAX_CHUNK_SIZE_MB", "CHUNK_MAX_SIZE", Legacy::Unit("MiB")),
    (
        "CHUNK_CLEANUP_TIMEOUT_MINUTES",
        "CHUNK_SESSION_TIMEOUT",
        Legacy::Unit("m"),
    ),
    (
        "MAX_CHUNK_UPLOAD_SESSIONS",
        "CHUNK_MAX_SESSIONS",
        Legacy::Same,
    ),
    (
        "MAX_CHUNK_UPLOAD_SESSIONS_PER_PUBKEY",
        "CHUNK_MAX_SESSIONS_PER_PUBKEY",
        Legacy::Same,
    ),
    (
        "HLS_MIRROR_CONCURRENCY",
        "HLS_MIRROR_CONCURRENCY",
        Legacy::Same,
    ),
    ("UPSTREAM_SERVERS", "UPSTREAM_SERVERS", Legacy::Same),
    ("UPSTREAM_MODE", "UPSTREAM_MODE", Legacy::Same),
    (
        "MAX_UPSTREAM_DOWNLOAD_SIZE_MB",
        "UPSTREAM_MAX_DOWNLOAD_SIZE",
        Legacy::Unit("MiB"),
    ),
    ("METRICS_BEARER_TOKEN", "METRICS_TOKEN", Legacy::Same),
    ("SERVE_FILES_PATH", "SERVE_FILES_PATH", Legacy::Same),
    (
        "SERVE_FILES_MANIFEST_DIR",
        "SERVE_FILES_MANIFEST_DIR",
        Legacy::Same,
    ),
    (
        "SERVE_FILES_MANIFEST_NAME",
        "SERVE_FILES_MANIFEST_NAME",
        Legacy::Same,
    ),
    (
        "SERVE_FILES_REFRESH_INTERVAL_SECS",
        "SERVE_FILES_REFRESH_INTERVAL",
        Legacy::Unit("s"),
    ),
    ("CASHU_PRICE_PER_MB", "CASHU_PRICE_PER_MIB", Legacy::Same),
    ("CASHU_ACCEPTED_MINTS", "CASHU_MINT", Legacy::Same),
    ("CASHU_WALLET_PATH", "CASHU_WALLET_PATH", Legacy::Same),
    (
        "BLOSSOM_SERVER_LIST_CACHE_TTL_HOURS",
        "SERVER_LIST_CACHE_TTL",
        Legacy::Unit("h"),
    ),
    ("DVM_ALLOWED_KINDS", "DVM_KINDS", Legacy::Same),
    ("DVM_RELAYS", "DVM_RELAYS", Legacy::Same),
    (
        "DVM_REFRESH_INTERVAL_MINS",
        "DVM_REFRESH_INTERVAL",
        Legacy::Unit("m"),
    ),
];

const LEGACY_PAID: [(&str, &str); 3] = [
    ("FEATURE_PAID_UPLOAD", "upload"),
    ("FEATURE_PAID_MIRROR", "mirror"),
    ("FEATURE_PAID_DOWNLOAD", "download"),
];

/// Deprecated variables in the environment that also set `ALMOND_*` variable `new`.
pub(crate) fn legacy_names_in_use(new: &str) -> Vec<&'static str> {
    let paid = LEGACY_PAID
        .iter()
        .map(|(old, _)| (*old, "CASHU_PAID"))
        .chain(LEGACY.iter().map(|(old, name, _)| (*old, *name)));
    paid.filter(|(old, name)| {
        new.strip_prefix(ENV_PREFIX) == Some(*name)
            && std::env::var(old).is_ok_and(|v| !v.trim().is_empty())
    })
    .map(|(old, _)| old)
    .collect()
}

/// New `(ALMOND_* name, value)` pairs for every set deprecated name whose
/// new name is unset, plus one warning per deprecated name seen.
pub(crate) fn translate_legacy(
    get: impl Fn(&str) -> Option<String>,
) -> (Vec<(String, String)>, Vec<String>) {
    let get = |name: &str| get(name).filter(|v| !v.trim().is_empty());

    // (old name, new name, translated value)
    let mut found: Vec<(&str, String, String)> = Vec::new();
    for (old, new, kind) in LEGACY {
        let Some(value) = get(old) else { continue };
        let value = value.trim();
        let mut value = match kind {
            Legacy::Same => value.to_owned(),
            Legacy::Unit(unit) => format!("{value}{unit}"),
            Legacy::Mode => match value.to_ascii_lowercase().as_str() {
                "true" => "public".to_owned(),
                "false" => "off".to_owned(),
                _ => value.to_owned(),
            },
        };
        if *new == "UPSTREAM_MODE" && value.eq_ignore_ascii_case("redirect_and_cache") {
            value = "redirect-and-cache".to_owned();
        }
        found.push((old, format!("{ENV_PREFIX}{new}"), value));
    }
    let paid: Vec<(&str, String)> = LEGACY_PAID
        .iter()
        .filter_map(|(old, op)| get(old).map(|v| (*op, v)))
        .collect();
    if !paid.is_empty() {
        let ops: Vec<&str> = paid
            .iter()
            .filter(|(_, v)| matches!(v.trim().to_ascii_lowercase().as_str(), "true" | "1" | "on"))
            .map(|(op, _)| *op)
            .collect();
        found.push(("FEATURE_PAID_*", env_name("cashu-paid"), ops.join(",")));
    }

    let mut out = Vec::new();
    let mut warnings = Vec::new();
    for (old, new, value) in found {
        if get(&new).is_some() {
            warnings.push(format!(
                "{old} is deprecated and ignored because {new} is set"
            ));
        } else if value.is_empty() {
            // Only possible for FEATURE_PAID_* that are all off.
            warnings.push(format!("{old} is deprecated, use {new}"));
        } else {
            warnings.push(format!("{old} is deprecated, use {new}={value}"));
            out.push((new, value));
        }
    }
    (out, warnings)
}

// ---------------------------------------------------------------------------
// Value parsers
// ---------------------------------------------------------------------------

/// List element: surrounding whitespace ignored, empty elements rejected.
fn trimmed<T: FromStr>(s: &str) -> Result<T, String>
where
    T::Err: std::fmt::Display,
{
    let s = s.trim();
    if s.is_empty() {
        return Err("empty list element".to_owned());
    }
    s.parse().map_err(|e: T::Err| e.to_string())
}

fn parse_npub(s: &str) -> Result<PublicKey, String> {
    PublicKey::from_bech32(s.trim()).map_err(|e| format!("invalid npub: {e}"))
}

/// `0` or `<digits><unit>`; returns the number times the unit's factor.
fn parse_with_unit(s: &str, units: &[(&str, u64)], example: &str) -> Result<u64, String> {
    let s = s.trim();
    if s == "0" {
        return Ok(0);
    }
    let unit_names = units.iter().map(|(u, _)| *u).collect::<Vec<_>>().join(", ");
    let split = s
        .find(|c: char| !c.is_ascii_digit())
        .ok_or_else(|| format!("missing unit ({unit_names}), e.g. {example}"))?;
    let (number, unit) = s.split_at(split);
    let number: u64 = number
        .parse()
        .map_err(|_| format!("expected <number><unit>, e.g. {example}"))?;
    let factor = units
        .iter()
        .find(|(u, _)| u.eq_ignore_ascii_case(unit))
        .map(|(_, f)| *f)
        .ok_or_else(|| format!("unknown unit '{unit}', use one of {unit_names}"))?;
    number
        .checked_mul(factor)
        .ok_or_else(|| "value too large".to_owned())
}

fn parse_duration(s: &str) -> Result<Duration, String> {
    const UNITS: &[(&str, u64)] = &[("s", 1), ("m", 60), ("h", 3600), ("d", 86_400)];
    // `5M` could mean months; only the lowercase spelling is accepted.
    if s.chars().any(|c| c.is_ascii_uppercase()) {
        return Err("duration units are lowercase: s, m, h, d".to_owned());
    }
    parse_with_unit(s, UNITS, "30s").map(Duration::from_secs)
}

fn parse_size(s: &str) -> Result<u64, String> {
    const UNITS: &[(&str, u64)] = &[
        ("B", 1),
        ("KiB", 1 << 10),
        ("MiB", 1 << 20),
        ("GiB", 1 << 30),
        ("TiB", 1 << 40),
    ];
    parse_with_unit(s, UNITS, "100MiB")
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;

    use super::*;
    use nostr_sdk::prelude::ToBech32;

    fn cfg(pairs: &[(&str, &str)]) -> Result<Config, ConfigError> {
        let map = pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect::<HashMap<_, _>>();
        Config::from_map(&map)
    }

    fn err(pairs: &[(&str, &str)]) -> String {
        cfg(pairs).unwrap_err().message
    }

    #[test]
    fn defaults_when_nothing_is_set() {
        let c = cfg(&[]).unwrap();
        assert_eq!(c.bind_addr.to_string(), "127.0.0.1:3000");
        assert_eq!(c.public_url(), "http://127.0.0.1:3000");
        assert_eq!(c.storage_max_size, 0);
        assert_eq!(c.blob_max_size, 500 << 20);
        assert_eq!(c.cleanup_interval, Duration::from_secs(30));
        assert_eq!(c.upload_max_age, Duration::ZERO);
        assert_eq!(c.upstream_cache_ttl, Duration::from_secs(86_400));
        assert_eq!(c.auth_max_ttl, Duration::from_secs(86_400));
        assert_eq!(c.upload_access, FeatureMode::Public);
        assert_eq!(c.custom_origin_access, FeatureMode::Off);
        assert_eq!(c.report_action, ReportAction::Quarantine);
        assert_eq!(c.upstream_mode, UpstreamMode::Proxy);
        assert!(c.list_enabled && c.homepage_enabled);
        assert!(!c.tls_enabled && !c.tls_self_signed);
        assert!(!c.check_config && !c.print_config);
        assert_eq!(c.serve_files_manifest_dir(), PathBuf::from("./files"));
        assert!(c.cashu_paid.is_empty());
    }

    #[test]
    fn cross_field_rules_are_startup_errors() {
        let chunk = err(&[("ALMOND_CHUNK_MAX_SIZE", "600MiB")]);
        assert!(chunk.contains("--chunk-max-size") && chunk.contains("ALMOND_CHUNK_MAX_SIZE"));
        assert!(chunk.contains("--blob-max-size") && chunk.contains("ALMOND_BLOB_MAX_SIZE"));
        let dvm = err(&[("ALMOND_UPLOAD_ACCESS", "dvm")]);
        assert!(dvm.contains("--dvm-kinds") && dvm.contains("ALMOND_DVM_KINDS"));
        let cleanup = err(&[("ALMOND_CLEANUP_INTERVAL", "0")]);
        assert!(
            cleanup.contains("--cleanup-interval") && cleanup.contains("ALMOND_CLEANUP_INTERVAL")
        );
        let ttl = err(&[("ALMOND_AUTH_MAX_TTL", "0")]);
        assert!(ttl.contains("--auth-max-ttl") && ttl.contains("ALMOND_AUTH_MAX_TTL"));
        let refresh = err(&[("ALMOND_DVM_REFRESH_INTERVAL", "0")]);
        assert!(
            refresh.contains("--dvm-refresh-interval")
                && refresh.contains("ALMOND_DVM_REFRESH_INTERVAL")
        );
        assert!(err(&[("ALMOND_S3_BUCKET", "b")]).contains("Incomplete S3"));
        assert!(err(&[("ALMOND_S3_REGION", "us east")]).contains("ALMOND_S3_REGION"));
        let report = err(&[("ALMOND_REPORT_ACCESS", "dvm")]);
        assert!(report.contains("--report-access") && report.contains("ALMOND_REPORT_ACCESS"));
        let custom = err(&[("ALMOND_CUSTOM_ORIGIN_ACCESS", "dvm")]);
        assert!(
            custom.contains("--custom-origin-access")
                && custom.contains("ALMOND_CUSTOM_ORIGIN_ACCESS")
        );
        assert!(err(&[("ALMOND_S3_FORCE_PATH_STYLE", "maybe")]).contains("s3-force-path-style"));
    }

    #[test]
    fn config_error_renders_clap_style_message() {
        let message = err(&[("ALMOND_CLEANUP_INTERVAL", "0")]);
        let error = ConfigError::new(message);
        let rendered = error.cli_message();
        assert!(rendered.starts_with("error: "));
        assert!(rendered.contains("Usage: almond [OPTIONS]"));
        assert!(rendered.contains("--cleanup-interval"));
        assert!(rendered.contains("ALMOND_CLEANUP_INTERVAL"));
    }

    #[test]
    fn print_config_shows_sources_and_masks_secrets() {
        let mut map = HashMap::new();
        map.insert("ALMOND_BIND_ADDR".to_owned(), "0.0.0.0:8080".to_owned());
        map.insert("ALMOND_METRICS_TOKEN".to_owned(), "super-secret".to_owned());
        map.insert(
            "ALMOND_UPSTREAM_MODE".to_owned(),
            "redirect_and_cache".to_owned(),
        );
        let cfg = Config::from_map(&map).unwrap();
        let rendered = cfg.render_effective_config_with(|name| match name {
            "bind_addr" | "metrics_token" | "upstream_mode" => "environment",
            "tls_self_signed" => "managed",
            "public_url" => "default",
            _ => "default",
        });
        assert!(rendered.contains("ALMOND_BIND_ADDR=0.0.0.0:8080  # environment"));
        assert!(rendered.contains("ALMOND_METRICS_TOKEN=<masked>  # environment"));
        assert!(rendered.contains("ALMOND_UPSTREAM_MODE=redirect-and-cache  # environment"));
        assert!(rendered.contains("ALMOND_PUBLIC_URL=http://127.0.0.1:3000  # default"));
        assert!(rendered.contains("ALMOND_TLS_SELF_SIGNED=false  # managed"));
        assert!(!rendered.contains("super-secret"));
    }

    #[test]
    fn diagnostic_flags_parse_and_conflict() {
        let ms =
            Config::command().try_get_matches_from(["almond", "--check-config", "--print-config"]);
        assert!(ms.is_err(), "the two diagnostic actions must conflict");
        let ms = Config::command()
            .try_get_matches_from(["almond", "--check-config"])
            .unwrap();
        let cfg = Config::from_arg_matches(&ms).unwrap();
        assert!(cfg.check_config && !cfg.print_config);
    }

    #[test]
    fn s3_region_and_path_style_default_and_parse() {
        let base = [
            ("ALMOND_S3_ENDPOINT", "https://s3.example.com"),
            ("ALMOND_S3_BUCKET", "b"),
            ("ALMOND_S3_ACCESS_KEY_ID", "k"),
            ("ALMOND_S3_SECRET_ACCESS_KEY", "s"),
        ];
        let defaults = cfg(&base).unwrap();
        assert_eq!(defaults.s3_region, "auto");
        assert!(!defaults.s3_force_path_style);

        let mut set = base.to_vec();
        set.push(("ALMOND_S3_REGION", "us-east-1"));
        set.push(("ALMOND_S3_FORCE_PATH_STYLE", "true"));
        let parsed = cfg(&set).unwrap();
        assert_eq!(parsed.s3_region, "us-east-1");
        assert!(parsed.s3_force_path_style);
    }

    #[cfg(feature = "cashu")]
    #[test]
    fn cashu_rules_are_startup_errors() {
        assert!(err(&[("ALMOND_CASHU_PAID", "upload")]).contains("ALMOND_CASHU_MINT"));
        assert!(err(&[
            ("ALMOND_CASHU_PAID", "upload"),
            ("ALMOND_CASHU_MINT", "a,b")
        ])
        .contains("exactly one"));
        assert!(cfg(&[
            ("ALMOND_CASHU_PAID", "upload,download"),
            ("ALMOND_CASHU_MINT", "https://m")
        ])
        .is_ok());
    }

    #[cfg(not(feature = "cashu"))]
    #[test]
    fn paid_operations_need_the_cashu_feature() {
        assert!(err(&[
            ("ALMOND_CASHU_PAID", "upload"),
            ("ALMOND_CASHU_MINT", "https://m")
        ])
        .contains("without the cashu feature"));
    }

    #[test]
    fn unknown_values_are_rejected_not_defaulted() {
        for (name, value) in [
            ("ALMOND_UPLOAD_ACCESS", "pubic"),
            ("ALMOND_UPSTREAM_MODE", "redirekt"),
            ("ALMOND_REPORT_ACTION", "nuke"),
            ("ALMOND_LIST_ENABLED", "flase"),
            ("ALMOND_ALLOWED_NPUBS", "not-an-npub"),
            ("ALMOND_BIND_ADDR", "localhost:3000"),
        ] {
            assert!(
                cfg(&[(name, value)]).is_err(),
                "{name}={value} was accepted"
            );
        }
    }

    #[test]
    fn durations_and_sizes() {
        assert_eq!(parse_duration("0"), Ok(Duration::ZERO));
        assert_eq!(parse_duration("90s"), Ok(Duration::from_secs(90)));
        assert_eq!(parse_duration("5m"), Ok(Duration::from_secs(300)));
        assert_eq!(parse_duration("7d"), Ok(Duration::from_secs(7 * 86_400)));
        assert!(parse_duration("30").is_err(), "bare number has no unit");
        assert!(parse_duration("1w").is_err());
        assert!(parse_duration("5M").is_err(), "minutes or months?");
        assert!(parse_duration("h").is_err());
        assert_eq!(parse_size("512KiB"), Ok(512 << 10));
        assert_eq!(parse_size("2gib"), Ok(2 << 30));
        assert!(parse_size("100MB").is_err(), "decimal units are ambiguous");
        assert!(parse_size("99999999999TiB").is_err());
    }

    #[test]
    fn lists_trim_and_parse_each_element() {
        let first = PublicKey::from_hex(&"11".repeat(32)).unwrap();
        let second = PublicKey::from_hex(&"22".repeat(32)).unwrap();
        let npubs = format!(
            "{}, {}",
            first.to_bech32().unwrap(),
            second.to_bech32().unwrap()
        );
        let c = cfg(&[
            ("ALMOND_ALLOWED_NPUBS", &npubs),
            ("ALMOND_UPSTREAM_SERVERS", "https://a.com, https://b.com"),
            ("ALMOND_DVM_KINDS", "5207, 5208"),
        ])
        .unwrap();
        assert_eq!(c.allowed_npubs, vec![first, second]);
        assert_eq!(c.upstream_servers, vec!["https://a.com", "https://b.com"]);
        assert_eq!(c.dvm_kinds, vec![5207, 5208]);
    }

    #[test]
    fn https_changes_public_url_default_and_blank_token_disables_metrics() {
        assert_eq!(
            cfg(&[("ALMOND_TLS_ENABLED", "true")]).unwrap().public_url(),
            "https://127.0.0.1:3000"
        );
        assert!(cfg(&[("ALMOND_METRICS_TOKEN", "  ")])
            .unwrap()
            .metrics_token
            .is_none());
    }

    #[test]
    fn config_path_is_found_in_both_flag_spellings() {
        let args = |v: &[&str]| v.iter().map(OsString::from).collect::<Vec<_>>();
        assert_eq!(
            config_path_from_args(args(&["almond", "--config", "a.env"])),
            Some("a.env".into())
        );
        assert_eq!(
            config_path_from_args(args(&["almond", "--config=b.env"])),
            Some("b.env".into())
        );
        assert_eq!(
            config_path_from_args(args(&["almond", "--bind-addr", "x"])),
            None
        );
    }

    #[test]
    fn legacy_names_translate_and_never_override_new_names() {
        let old: HashMap<&str, &str> = [
            ("MAX_BLOB_SIZE_MB", "42"),
            ("CLEANUP_INTERVAL_SECS", "10"),
            ("FEATURE_UPLOAD_ENABLED", "true"),
            ("FEATURE_PAID_UPLOAD", "on"),
            ("FEATURE_PAID_MIRROR", "off"),
            ("FEATURE_PAID_DOWNLOAD", "1"),
            ("UPSTREAM_MODE", "redirect"),
            ("ALMOND_UPSTREAM_MODE", "proxy"),
            ("DVM_RELAYS", ""),
        ]
        .into();
        let (out, warnings) = translate_legacy(|n| old.get(n).map(|v| (*v).to_owned()));
        let out: HashMap<String, String> = out.into_iter().collect();
        assert_eq!(out["ALMOND_BLOB_MAX_SIZE"], "42MiB");
        assert_eq!(out["ALMOND_CLEANUP_INTERVAL"], "10s");
        assert_eq!(out["ALMOND_UPLOAD_ACCESS"], "public");
        assert_eq!(out["ALMOND_CASHU_PAID"], "upload,download");
        assert!(!out.contains_key("ALMOND_UPSTREAM_MODE"), "new name wins");
        assert!(
            !out.contains_key("ALMOND_DVM_RELAYS"),
            "empty old value is unset"
        );
        assert!(warnings
            .iter()
            .any(|w| w.contains("UPSTREAM_MODE is deprecated and ignored")));
        assert_eq!(warnings.len(), 5);
    }

    #[test]
    fn legacy_upstream_mode_warning_uses_hyphenated_spelling() {
        let old: HashMap<&str, &str> = [("UPSTREAM_MODE", "redirect_and_cache")].into();
        let (out, warnings) = translate_legacy(|n| old.get(n).map(|v| (*v).to_owned()));
        assert_eq!(
            out,
            vec![("ALMOND_UPSTREAM_MODE".into(), "redirect-and-cache".into())]
        );
        assert!(warnings.iter().any(
            |w| w == "UPSTREAM_MODE is deprecated, use ALMOND_UPSTREAM_MODE=redirect-and-cache"
        ));
    }
}
