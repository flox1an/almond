//! Administrative authentication, first-run Nostr onboarding, and managed configuration.
use crate::{models::AppState, Config};
use axum::{
    body::{to_bytes, Body},
    extract::{Extension, State},
    http::{header, Method, Request, StatusCode},
    middleware::Next,
    response::{IntoResponse, Response},
    Json,
};
use clap::{CommandFactory, FromArgMatches};
use nostr_sdk::prelude::{Kind, PublicKey};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, LazyLock, OnceLock,
    },
    time::{Duration, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{Mutex, Notify, RwLock};

type Env = BTreeMap<String, String>;
static PROCESS_ENV: OnceLock<Env> = OnceLock::new();
static DOTENV_ENV: OnceLock<Env> = OnceLock::new();
static EXTERNAL_ENV: OnceLock<Env> = OnceLock::new();
static MANAGED_KEYS: OnceLock<BTreeSet<String>> = OnceLock::new();
/// `ALMOND_*` names whose value came from a deprecated pre-0.5 variable.
static TRANSLATED: OnceLock<BTreeSet<String>> = OnceLock::new();

fn env_snapshot() -> Env {
    std::env::vars().filter(|(_, v)| !v.is_empty()).collect()
}
fn translated_snapshot() -> Env {
    let mut env = env_snapshot();
    let (legacy, _) = crate::config::translate_legacy(|key| env.get(key).cloned());
    for (key, value) in legacy {
        env.entry(key).or_insert(value);
    }
    env
}
pub(crate) fn capture_environment() {
    let _ = PROCESS_ENV.set(translated_snapshot());
}
pub(crate) fn capture_dotenv() {
    let _ = DOTENV_ENV.set(translated_snapshot());
}
pub(crate) fn capture_external() {
    let _ = EXTERNAL_ENV.set(env_snapshot());
}

pub(crate) fn capture_translated(names: BTreeSet<String>) {
    let _ = TRANSLATED.set(names);
}

/// Default of a packaged build, such as the Docker image. Unlike `ALMOND_<NAME>`
/// it ranks below `config.json` and therefore does not lock the setting.
fn image_default(name: &str) -> Option<String> {
    std::env::var(format!("ALMOND_DEFAULT_{}", name.to_ascii_uppercase()))
        .ok()
        .filter(|v| !v.is_empty())
}

/// Hand image defaults to clap for every setting nothing else has set.
/// Runs last, so they never count as set by the deployment.
pub(crate) fn install_image_defaults() {
    for (name, _) in schema() {
        let key = field_name(&name);
        if let Some(value) = image_default(&name) {
            if std::env::var_os(&key).is_none() {
                std::env::set_var(key, value);
            }
        }
    }
}

fn cli_values() -> Env {
    let mut out = Env::new();
    let mut args = std::env::args().skip(1).peekable();
    while let Some(arg) = args.next() {
        if let Some(flag) = arg.strip_prefix("--") {
            let (key, value) = if let Some((k, v)) = flag.split_once('=') {
                (k.to_string(), v.to_string())
            } else {
                (
                    flag.to_string(),
                    if args.peek().is_some_and(|s| !s.starts_with("--")) {
                        args.next().unwrap_or_default()
                    } else {
                        "true".into()
                    },
                )
            };
            let key = key.replace('-', "_");
            if matches!(
                key.as_str(),
                "admin_npubs"
                    | "allowed_npubs"
                    | "cors_origins"
                    | "upstream_servers"
                    | "cashu_paid"
                    | "dvm_kinds"
                    | "dvm_relays"
            ) {
                out.entry(key)
                    .and_modify(|v: &mut String| {
                        v.push(',');
                        v.push_str(&value);
                    })
                    .or_insert(value);
            } else {
                out.insert(key, value);
            }
        }
    }
    out
}

fn field_name(name: &str) -> String {
    format!("ALMOND_{}", name.to_ascii_uppercase())
}

/// `FEATURE_PAID_*=false` turns payments off but has no `ALMOND_CASHU_PAID`
/// value to translate to. It still has to win over a saved price.
fn payments_off(name: &str) -> bool {
    let key = field_name(name);
    name == "cashu_paid"
        && EXTERNAL_ENV.get().is_some_and(|m| !m.contains_key(&key))
        && !crate::config::legacy_names_in_use(&key).is_empty()
}

fn source(name: &str) -> &'static str {
    let key = field_name(name);
    if cli_values().contains_key(name) {
        "cli"
    } else if PROCESS_ENV.get().is_some_and(|m| m.contains_key(&key)) {
        "environment"
    } else if DOTENV_ENV.get().is_some_and(|m| m.contains_key(&key)) {
        "dotenv"
    } else if EXTERNAL_ENV.get().is_some_and(|m| m.contains_key(&key)) || payments_off(name) {
        "environment"
    } else {
        "default"
    }
}

/// Every flag and variable that sets `name` from outside, as the operator wrote
/// it. All of them have to go before the managed value takes over.
fn set_by(name: &str) -> Vec<String> {
    if source(name) == "default" {
        return Vec::new();
    }
    let key = field_name(name);
    let mut found = Vec::new();
    if cli_values().contains_key(name) {
        found.push(format!("--{}", name.replace('_', "-")));
    }
    let outside = |names: &OnceLock<Env>| names.get().is_some_and(|m| m.contains_key(&key));
    if outside(&EXTERNAL_ENV) && !TRANSLATED.get().is_some_and(|names| names.contains(&key)) {
        found.push(key.clone());
    }
    let legacy = crate::config::legacy_names_in_use(&key);
    found.extend(legacy.into_iter().map(ToOwned::to_owned));
    found
}

/// Whether the copy of an outside value could keep the server from starting
/// once the variables are gone: HTTPS needs certificate paths, and those are
/// never stored in the managed file.
fn needs_outside_paths(name: &str, resolved: &BTreeMap<String, Value>) -> bool {
    name == "tls_enabled"
        && ["tls_cert", "tls_key"]
            .iter()
            .any(|path| source(path) != "default")
        && !resolved
            .get("tls_self_signed")
            .and_then(|v| scalar(v).ok())
            .is_some_and(|v| !v.is_empty() && !is_false_boolish(&v))
}

/// Source label for the effective configuration report (`--print-config`).
/// Unlike the admin API source, `dotenv` is shown as "config file" and a
/// value installed from the managed file is reported as "managed".
pub(crate) fn effective_source(name: &str) -> &'static str {
    match source(name) {
        "dotenv" => "config file",
        "default" if MANAGED_KEYS.get().is_some_and(|keys| keys.contains(name)) => "managed",
        other => other,
    }
}

/// Settings that remain owned by the deployment / process bootstrap and cannot
/// be modified from the browser UI.
fn infrastructure(name: &str) -> bool {
    matches!(
        name,
        "config"
            | "managed_config"
            | "admin_enabled"
            | "admin_npubs"
            | "bind_addr"
            | "storage_path"
            | "tls_cert"
            | "tls_key"
            | "cashu_wallet_path"
            | "serve_files_path"
            | "serve_files_manifest_dir"
            | "check_config"
            | "print_config"
    )
}

fn secret(name: &str) -> bool {
    matches!(
        name,
        "s3_access_key_id" | "s3_secret_access_key" | "metrics_token"
    )
}

fn schema() -> Vec<(String, Option<String>)> {
    Config::command()
        .get_arguments()
        .filter_map(|arg| {
            let long = arg.get_long()?;
            if matches!(long, "check-config" | "print-config") {
                return None;
            }
            let name = long.replace('-', "_");
            let default = image_default(&name).or_else(|| {
                arg.get_default_values()
                    .first()
                    .map(|s| s.to_string_lossy().into_owned())
            });
            Some((name, default))
        })
        .collect()
}

fn scalar(value: &Value) -> Result<String, String> {
    match value {
        Value::String(s) => Ok(s.clone()),
        Value::Bool(b) => Ok(b.to_string()),
        Value::Number(n) => Ok(n.to_string()),
        Value::Array(a) => a
            .iter()
            .map(scalar)
            .collect::<Result<Vec<_>, _>>()
            .map(|v| v.join(",")),
        _ => Err("Expected a string, boolean, number or list".into()),
    }
}

fn resolved_values(managed: &BTreeMap<String, Value>) -> BTreeMap<String, Value> {
    let cli = cli_values();
    let external = EXTERNAL_ENV.get();
    schema()
        .into_iter()
        .map(|(name, default)| {
            let value = cli
                .get(&name)
                .cloned()
                .or_else(|| external.and_then(|e| e.get(&field_name(&name)).cloned()))
                .map(Value::String)
                .or_else(|| {
                    // An empty value means "default", as it does for clap.
                    let kept = managed.get(&name).filter(|_| !payments_off(&name))?;
                    (default.is_none() || kept != "").then(|| kept.clone())
                })
                .or_else(|| default.map(Value::String))
                .unwrap_or(Value::Null);
            (name, value)
        })
        .collect()
}

fn parse_config_from_resolved(resolved: &BTreeMap<String, Value>) -> Result<Config, String> {
    let mut args = vec!["almond".to_owned()];
    for (name, value) in resolved {
        if value.is_null() {
            continue;
        }
        let value = scalar(value)?;
        if value.is_empty() {
            continue;
        }
        args.push(format!("--{}={value}", name.replace('_', "-")));
    }
    let matches = Config::command().try_get_matches_from(args).map_err(|e| {
        // Drop clap's terminal framing ("error: …", usage and --help hints).
        let message = e.to_string();
        let message = message.split("\n\n").next().unwrap_or_default();
        message
            .strip_prefix("error: ")
            .unwrap_or(message)
            .to_owned()
    })?;
    Config::from_arg_matches(&matches)
        .map_err(|e| e.to_string())?
        .validate()
        .map_err(|e| e.to_string())
}

fn validate_settings(settings: &BTreeMap<String, Value>) -> Result<(), String> {
    let fields = schema();
    for (name, value) in settings {
        if !fields.iter().any(|(n, _)| n == name) || infrastructure(name) {
            return Err(format!("Setting {name} is not manageable"));
        }
        scalar(value)?;
    }
    let resolved = resolved_values(settings);
    parse_config_from_resolved(&resolved).map(|_| ())
}

/// Admin signatures must name the public URL exactly as browsers spell the
/// origin; anything else would lock every administrator out of the console.
fn check_public_url(value: &Value) -> Result<(), String> {
    let value = scalar(value)?;
    let value = value.trim_end_matches('/');
    if value.is_empty() {
        return Ok(());
    }
    let origin = reqwest::Url::parse(value)
        .ok()
        .filter(|url| matches!(url.scheme(), "http" | "https"))
        .map(|url| url.origin().ascii_serialization());
    if origin.as_deref() == Some(value) {
        return Ok(());
    }
    Err(match origin {
        Some(origin) => format!("Public URL must be an address without a path, such as {origin}"),
        None => "Public URL must start with https:// or http://".to_owned(),
    })
}

/// The spellings clap's boolish parser reads as false.
fn is_false_boolish(value: &str) -> bool {
    matches!(
        value.trim().to_ascii_lowercase().as_str(),
        "false" | "f" | "no" | "n" | "off" | "0"
    )
}

fn is_none_path(path: &Path) -> bool {
    let s = path.to_string_lossy();
    s.trim().is_empty() || s.trim().eq_ignore_ascii_case("none")
}

/// Resolve the effective managed config path for a loaded `Config`.
///
/// - Disabled when `admin_enabled` is false.
/// - Explicit `--managed-config=none` disables it even when admin is enabled.
/// - In standalone mode (when `load_env_file` ran), defaults to
///   `<storage_path>/config.json`.
/// - In embedded library mode, stays disabled unless the host sets `managed_config`.
pub fn effective_managed_path(cfg: &Config) -> Option<PathBuf> {
    if !cfg.admin_enabled {
        return None;
    }
    if let Some(path) = &cfg.managed_config {
        if is_none_path(path) {
            return None;
        }
        return Some(path.clone());
    }
    if PROCESS_ENV.get().is_some() {
        return Some(cfg.storage_path.join("config.json"));
    }
    None
}

fn resolve_bootstrap_managed_path() -> Option<PathBuf> {
    let cli = cli_values();
    let admin_enabled = cli
        .get("admin_enabled")
        .cloned()
        .or_else(|| std::env::var("ALMOND_ADMIN_ENABLED").ok());
    if admin_enabled.as_deref().is_some_and(is_false_boolish) {
        return None;
    }
    if let Some(explicit) = cli
        .get("managed_config")
        .cloned()
        .or_else(|| std::env::var("ALMOND_MANAGED_CONFIG").ok())
    {
        let path = PathBuf::from(explicit);
        if is_none_path(&path) {
            return None;
        }
        return Some(path);
    }
    let storage_path = cli
        .get("storage_path")
        .cloned()
        .or_else(|| std::env::var("ALMOND_STORAGE_PATH").ok())
        .unwrap_or_else(|| "./files".to_owned());
    Some(PathBuf::from(storage_path).join("config.json"))
}

pub(crate) fn install_managed() -> Result<(), crate::ConfigError> {
    let Some(path) = resolve_bootstrap_managed_path() else {
        return Ok(());
    };
    let (doc, _) = read_managed(Some(&path)).map_err(|message| crate::ConfigError { message })?;
    validate_settings(&doc.settings).map_err(|message| {
        let saved: Vec<&str> = doc
            .settings
            .keys()
            .filter(|name| source(name) == "default")
            .map(String::as_str)
            .collect();
        crate::ConfigError {
            message: if saved.is_empty() {
                message
            } else {
                format!(
                    "{message}\nThese settings come from {}: {}",
                    path.display(),
                    saved.join(", ")
                )
            },
        }
    })?;
    let mut installed = BTreeSet::new();
    for (name, value) in doc.settings {
        if source(&name) == "default" {
            let value = scalar(&value).map_err(|message| crate::ConfigError { message })?;
            if !value.is_empty() {
                std::env::set_var(field_name(&name), value);
                installed.insert(name);
            }
        }
    }
    let _ = MANAGED_KEYS.set(installed);
    Ok(())
}

/// Rebuild a validated [`Config`] from CLI > env > dotenv > managed `config.json` > defaults
/// without mutating process environment variables. Used for in-process reloads.
pub fn reload_config(current: &Config) -> Result<Config, crate::ConfigError> {
    let path = effective_managed_path(current);
    let (doc, _) =
        read_managed(path.as_deref()).map_err(|message| crate::ConfigError { message })?;
    validate_settings(&doc.settings).map_err(|message| crate::ConfigError { message })?;
    let resolved = resolved_values(&doc.settings);
    parse_config_from_resolved(&resolved).map_err(|message| crate::ConfigError { message })
}

#[derive(Default, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Managed {
    version: u8,
    #[serde(default)]
    settings: BTreeMap<String, Value>,
    #[serde(default)]
    root_admins: Vec<String>,
    #[serde(default)]
    collaborators: Vec<String>,
}

pub struct AdminState {
    roots: Vec<PublicKey>,
    claimed_roots: RwLock<Vec<PublicKey>>,
    collaborators: RwLock<Vec<PublicKey>>,
    setup_token: RwLock<Option<String>>,
    challenge: String,
    replay: Mutex<HashMap<String, u64>>,
    path: Option<PathBuf>,
    writes: Mutex<()>,
    running: BTreeMap<String, Value>,
    running_managed: BTreeMap<String, Value>,
    reload: Arc<Notify>,
    auto_reload: AtomicBool,
}

impl AdminState {
    pub fn new(cfg: &Config) -> Result<Self, Box<dyn std::error::Error + Send + Sync>> {
        let path = effective_managed_path(cfg);
        let managed = read_managed(path.as_deref())?.0;
        let claimed_roots = parse_keys(&managed.root_admins)?;
        let collaborators = parse_keys(&managed.collaborators)?;
        let setup_token = if cfg.admin_enabled
            && path.is_some()
            && cfg.admin_npubs.is_empty()
            && claimed_roots.is_empty()
        {
            Some(uuid::Uuid::new_v4().simple().to_string())
        } else {
            None
        };
        let running = if PROCESS_ENV.get().is_some() {
            resolved_values(&managed.settings)
        } else {
            serde_json::to_value(cfg)?
                .as_object()
                .expect("Config serializes as object")
                .iter()
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect()
        };
        Ok(Self {
            roots: cfg.admin_npubs.clone(),
            claimed_roots: RwLock::new(claimed_roots),
            collaborators: RwLock::new(collaborators),
            setup_token: RwLock::new(setup_token),
            challenge: uuid::Uuid::new_v4().to_string(),
            replay: Mutex::new(HashMap::new()),
            path,
            writes: Mutex::new(()),
            running,
            running_managed: managed.settings,
            reload: Arc::new(Notify::new()),
            auto_reload: AtomicBool::new(false),
        })
    }

    /// Enable automatic in-process reload when managed settings are updated.
    pub fn enable_auto_reload(&self) {
        self.auto_reload.store(true, Ordering::Relaxed);
    }

    /// Notifier triggered after managed settings are saved when auto-reload is enabled.
    #[must_use]
    pub fn reload_notifier(&self) -> Arc<Notify> {
        Arc::clone(&self.reload)
    }

    /// Returns the one-time first-run setup token if setup has not been claimed yet.
    pub async fn setup_token(&self) -> Option<String> {
        self.setup_token.read().await.clone()
    }

    /// Whether first-run administrator claim is currently required.
    pub async fn is_setup_required(&self) -> bool {
        self.setup_token.read().await.is_some()
    }

    /// Put the settings this instance runs with back into the managed file,
    /// undoing a saved change that a reload could not start with.
    /// Administrators and collaborators in the file are kept.
    ///
    /// # Errors
    ///
    /// When the managed file cannot be read or written.
    pub async fn restore_running_settings(&self) -> Result<(), String> {
        let Some(path) = self.path.as_deref() else {
            return Ok(());
        };
        let _guard = self.writes.lock().await;
        let (mut doc, _) = read_managed(Some(path))?;
        doc.settings.clone_from(&self.running_managed);
        save(path, &doc).map(|_| ())
    }

    /// Copy every setting given from outside (flags, environment, dotenv) into
    /// the managed file. Outside values keep winning; the copy takes over once
    /// the operator removes them there. Returns the names that were updated.
    ///
    /// Call only after a successful start: a value the server cannot start with
    /// must stay removable from outside.
    ///
    /// # Errors
    ///
    /// When the managed file cannot be read or written.
    pub async fn adopt_deployment_settings(&self) -> Result<Vec<String>, String> {
        let (Some(path), Some(external)) = (self.path.as_deref(), EXTERNAL_ENV.get()) else {
            return Ok(Vec::new());
        };
        let cli = cli_values();
        let _guard = self.writes.lock().await;
        let (mut doc, _) = read_managed(Some(path))?;
        let resolved = resolved_values(&doc.settings);
        let mut adopted = Vec::new();
        if !cli.contains_key("cashu_paid")
            && payments_off("cashu_paid")
            && doc.settings.remove("cashu_paid").is_some()
        {
            adopted.push("cashu_paid".to_owned());
        }
        for (name, _) in schema() {
            let value = cli
                .get(&name)
                .or_else(|| external.get(&field_name(&name)))
                .filter(|_| !infrastructure(&name) && !needs_outside_paths(&name, &resolved));
            let Some(value) = value else { continue };
            let known = doc.settings.get(&name).map(scalar).transpose()?;
            if known.as_ref() != Some(value) {
                doc.settings
                    .insert(name.clone(), Value::String(value.clone()));
                adopted.push(name);
            }
        }
        if !adopted.is_empty() {
            save(path, &doc)?;
        }
        Ok(adopted)
    }

    /// Effective managed config path, if enabled.
    #[must_use]
    pub fn managed_path(&self) -> Option<&Path> {
        self.path.as_deref()
    }
}

fn parse_keys(keys: &[String]) -> Result<Vec<PublicKey>, String> {
    keys.iter()
        .map(|k| PublicKey::parse(k).map_err(|e| e.to_string()))
        .collect()
}

fn read_managed(path: Option<&Path>) -> Result<(Managed, String), String> {
    let bytes = match path {
        None => None,
        Some(path) => match std::fs::read(path) {
            Ok(b) => Some(b),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => {
                return Err(format!(
                    "Cannot read managed settings {}: {e}",
                    path.display()
                ))
            }
        },
    };
    let doc = if let Some(bytes) = &bytes {
        let doc: Managed =
            serde_json::from_slice(bytes).map_err(|e| format!("Invalid managed settings: {e}"))?;
        if doc.version != 1 {
            return Err("Unsupported managed settings version".into());
        }
        doc
    } else {
        Managed {
            version: 1,
            ..Default::default()
        }
    };
    Ok((doc, hex::encode(Sha256::digest(bytes.unwrap_or_default()))))
}

fn save(path: &Path, doc: &Managed) -> Result<String, String> {
    use std::io::Write;
    let bytes = serde_json::to_vec_pretty(doc).map_err(|e| e.to_string())?;
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    std::fs::create_dir_all(parent)
        .map_err(|e| format!("Cannot create directory {}: {e}", parent.display()))?;
    let temp = parent.join(format!(".almond-{}.tmp", uuid::Uuid::new_v4()));
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    let result = (|| {
        let mut file = options.open(&temp)?;
        file.write_all(&bytes)?;
        file.sync_all()?;
        std::fs::rename(&temp, path)?;
        std::fs::File::open(parent)?.sync_all()?;
        Ok::<_, std::io::Error>(())
    })();
    if let Err(e) = result {
        let _ = std::fs::remove_file(&temp);
        return Err(format!("Cannot atomically save managed settings: {e}"));
    }
    Ok(hex::encode(Sha256::digest(&bytes)))
}

fn error(status: StatusCode, message: impl ToString) -> Response {
    (
        status,
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"error": message.to_string()})),
    )
        .into_response()
}

fn tag<'a>(event: &'a nostr_sdk::prelude::Event, name: &str) -> Option<&'a str> {
    let mut tags = event.tags.iter().filter(|t| t.kind() == name);
    let value = tags.next()?.content()?;
    if tags.next().is_some() {
        None
    } else {
        Some(value)
    }
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter()
        .zip(b.iter())
        .fold(0u8, |acc, (x, y)| acc | (x ^ y))
        == 0
}

async fn verify_nip98(
    state: &AppState,
    parts: &axum::http::request::Parts,
    body: Body,
) -> Result<(PublicKey, bytes::Bytes), Response> {
    let Some(event) = parts
        .headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| crate::services::auth::parse_auth_header(v).ok())
    else {
        return Err(error(
            StatusCode::UNAUTHORIZED,
            "NIP-98 authorization required",
        ));
    };
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let created = event.created_at.as_secs();
    let url = format!(
        "{}{}",
        state.public_url.trim_end_matches('/'),
        parts.uri.path_and_query().map_or("/", |p| p.as_str())
    );
    if event.verify().is_err()
        || event.kind != Kind::from(27235)
        || created.abs_diff(now) > 60
        || tag(&event, "u") != Some(url.as_str())
        || tag(&event, "method") != Some(parts.method.as_str())
    {
        return Err(error(StatusCode::UNAUTHORIZED, "Invalid NIP-98 event"));
    }
    let bytes = match to_bytes(body, 1024 * 1024).await {
        Ok(b) => b,
        Err(_) => {
            return Err(error(
                StatusCode::PAYLOAD_TOO_LARGE,
                "Admin request body too large",
            ))
        }
    };
    if !bytes.is_empty()
        && tag(&event, "payload") != Some(hex::encode(Sha256::digest(&bytes)).as_str())
    {
        return Err(error(StatusCode::UNAUTHORIZED, "Payload hash mismatch"));
    }
    if parts.method != Method::GET && parts.method != Method::HEAD {
        if tag(&event, "challenge") != Some(state.admin.challenge.as_str()) {
            return Err(error(StatusCode::UNAUTHORIZED, "Invalid restart challenge"));
        }
        let mut replay = state.admin.replay.lock().await;
        replay.retain(|_, expiry| *expiry >= now);
        if replay.len() >= 100_000 {
            return Err(error(StatusCode::SERVICE_UNAVAILABLE, "Replay cache full"));
        }
        if replay.contains_key(&event.id.to_string()) {
            return Err(error(StatusCode::UNAUTHORIZED, "Replayed event"));
        }
        replay.insert(event.id.to_string(), created.saturating_add(60));
    }
    Ok((event.pubkey, bytes))
}

/// How long one signed login lets the console read without further signatures.
const SESSION_SECS: u64 = 8 * 60 * 60;

/// Hashed session token -> administrator and expiry (Unix seconds). Process-wide
/// on purpose: saving settings rebuilds `AdminState`, and that must not sign
/// administrators out.
static SESSIONS: LazyLock<std::sync::Mutex<HashMap<String, (PublicKey, u64)>>> =
    LazyLock::new(Default::default);

fn unix_now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

fn sessions() -> std::sync::MutexGuard<'static, HashMap<String, (PublicKey, u64)>> {
    SESSIONS
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn session_key(token: &str) -> String {
    hex::encode(Sha256::digest(token.as_bytes()))
}

fn open_session(pubkey: PublicKey) -> Value {
    let now = unix_now();
    let expires_at = now + SESSION_SECS;
    let token = format!(
        "{}{}",
        uuid::Uuid::new_v4().simple(),
        uuid::Uuid::new_v4().simple()
    );
    let mut sessions = sessions();
    sessions.retain(|_, (_, expiry)| *expiry > now);
    sessions.insert(session_key(&token), (pubkey, expires_at));
    json!({"token": token, "expires_at": expires_at})
}

fn bearer(headers: &axum::http::HeaderMap) -> Option<&str> {
    headers
        .get(header::AUTHORIZATION)?
        .to_str()
        .ok()?
        .strip_prefix("Bearer ")
}

/// A session only reads. Changes need their own signature, and so does looking
/// up a withdrawal, because the answer contains spendable ecash.
fn session_may(method: &Method, path: &str) -> bool {
    match *method {
        Method::GET | Method::HEAD => !path.starts_with("/admin/withdraw"),
        Method::DELETE => path == "/admin/api/session",
        _ => false,
    }
}

pub async fn create_session(Extension(pubkey): Extension<PublicKey>) -> Json<Value> {
    Json(open_session(pubkey))
}

pub async fn end_session(headers: axum::http::HeaderMap) -> StatusCode {
    if let Some(token) = bearer(&headers) {
        sessions().remove(&session_key(token));
    }
    StatusCode::NO_CONTENT
}

pub async fn admin_auth(State(state): State<AppState>, req: Request<Body>, next: Next) -> Response {
    let (mut parts, body) = req.into_parts();
    let (pubkey, bytes) = if let Some(token) = bearer(&parts.headers) {
        if !session_may(&parts.method, parts.uri.path()) {
            return error(StatusCode::UNAUTHORIZED, "This request must be signed");
        }
        let known = sessions().get(&session_key(token)).copied();
        match known {
            Some((pubkey, expiry)) if expiry > unix_now() => (pubkey, bytes::Bytes::new()),
            _ => return error(StatusCode::UNAUTHORIZED, "Session expired"),
        }
    } else {
        match verify_nip98(&state, &parts, body).await {
            Ok(v) => v,
            Err(resp) => return resp,
        }
    };
    let is_deployment_root = state.admin.roots.contains(&pubkey);
    let is_claimed_root = state.admin.claimed_roots.read().await.contains(&pubkey);
    let is_collaborator = state.admin.collaborators.read().await.contains(&pubkey);
    if !is_deployment_root && !is_claimed_root && !is_collaborator {
        return error(StatusCode::FORBIDDEN, "Administrator key not authorized");
    }
    parts.extensions.insert(pubkey);
    let mut response = next
        .run(Request::from_parts(parts, Body::from(bytes)))
        .await;
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        axum::http::HeaderValue::from_static("no-store"),
    );
    response
}

pub async fn challenge(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({"challenge": state.admin.challenge})),
    )
}

pub async fn setup_status(State(state): State<AppState>) -> impl IntoResponse {
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "setup_required": state.admin.is_setup_required().await,
            // Signatures are bound to this origin; the UI warns when it was
            // opened under a different one.
            "public_url": state.public_url,
        })),
    )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ClaimRequest {
    token: String,
}

pub async fn claim_setup(State(state): State<AppState>, req: Request<Body>) -> Response {
    let (parts, body) = req.into_parts();
    let (pubkey, bytes) = match verify_nip98(&state, &parts, body).await {
        Ok(v) => v,
        Err(resp) => return resp,
    };
    let input: ClaimRequest = match serde_json::from_slice(&bytes) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::BAD_REQUEST, format!("Invalid claim body: {e}")),
    };
    let Some(path) = state.admin.path.as_deref() else {
        return error(StatusCode::CONFLICT, "Managed configuration is disabled");
    };
    let _guard = state.admin.writes.lock().await;
    let mut token_guard = state.admin.setup_token.write().await;
    let Some(expected) = token_guard.as_deref() else {
        return error(StatusCode::CONFLICT, "Administrator is already configured");
    };
    if !constant_time_eq(input.token.trim().as_bytes(), expected.as_bytes()) {
        return error(StatusCode::UNAUTHORIZED, "Invalid setup token");
    }
    let (mut doc, _) = match read_managed(Some(path)) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    doc.root_admins = vec![pubkey.to_hex()];
    if let Err(e) = save(path, &doc) {
        return error(StatusCode::INTERNAL_SERVER_ERROR, e);
    }
    *state.admin.claimed_roots.write().await = vec![pubkey];
    *token_guard = None;
    (
        [(header::CACHE_CONTROL, "no-store")],
        Json(json!({
            "pubkey": pubkey.to_string(),
            "claimed": true,
            "session": open_session(pubkey),
        })),
    )
        .into_response()
}

pub async fn me(
    State(state): State<AppState>,
    Extension(pubkey): Extension<PublicKey>,
) -> Json<Value> {
    let is_root = state.admin.roots.contains(&pubkey)
        || state.admin.claimed_roots.read().await.contains(&pubkey);
    Json(json!({
        "pubkey": pubkey.to_string(),
        "role": if is_root { "root" } else { "collaborator" },
    }))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CollaboratorChange {
    base_revision: String,
    collaborators: Vec<String>,
}

pub async fn collaborators(State(state): State<AppState>) -> Response {
    let claimed = state.admin.claimed_roots.read().await;
    let mut roots: Vec<String> = state.admin.roots.iter().map(ToString::to_string).collect();
    for key in claimed.iter() {
        let hex = key.to_string();
        if !roots.contains(&hex) {
            roots.push(hex);
        }
    }
    match read_managed(state.admin.path.as_deref()) {
        Ok((doc, revision)) => Json(json!({
            "revision": revision,
            "roots": roots,
            "collaborators": doc.collaborators,
            "writable": state.admin.path.is_some(),
        }))
        .into_response(),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

pub async fn update_collaborators(
    State(state): State<AppState>,
    Json(change): Json<CollaboratorChange>,
) -> Response {
    let Some(path) = state.admin.path.as_deref() else {
        return error(StatusCode::CONFLICT, "Managed configuration is disabled");
    };
    if change.collaborators.len() > 1000 {
        return error(StatusCode::UNPROCESSABLE_ENTITY, "Too many collaborators");
    }
    let keys = match parse_keys(&change.collaborators) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::UNPROCESSABLE_ENTITY, e),
    };
    let _guard = state.admin.writes.lock().await;
    let (mut doc, revision) = match read_managed(Some(path)) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if revision != change.base_revision {
        return error(StatusCode::PRECONDITION_FAILED, "Stale revision");
    }
    doc.collaborators = change.collaborators;
    match save(path, &doc) {
        Ok(revision) => {
            *state.admin.collaborators.write().await = keys;
            Json(json!({"revision": revision, "applied": true})).into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct SettingsChange {
    base_revision: String,
    #[serde(default)]
    set: BTreeMap<String, Value>,
    #[serde(default)]
    reset: Vec<String>,
}

pub async fn settings(State(state): State<AppState>) -> Response {
    let (doc, revision) = match read_managed(state.admin.path.as_deref()) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    let embedded = PROCESS_ENV.get().is_none();
    let saved = if embedded {
        state.admin.running.clone()
    } else {
        resolved_values(&doc.settings)
    };
    let mut fields = serde_json::Map::new();
    for (name, default) in schema() {
        let src = if embedded { "embedded" } else { source(&name) };
        let running = state
            .admin
            .running
            .get(&name)
            .cloned()
            .unwrap_or(Value::Null);
        let next = saved.get(&name).cloned().unwrap_or(Value::Null);
        let managed = doc.settings.get(&name).cloned();
        let running_source = if src == "default" && state.admin.running_managed.contains_key(&name)
        {
            "managed"
        } else {
            src
        };
        let saved_source = if src == "default" && managed.is_some() {
            "managed"
        } else {
            src
        };
        let redact = |v: Value| {
            if secret(&name) {
                json!({"configured": !v.is_null()})
            } else {
                v
            }
        };
        fields.insert(
            name.clone(),
            json!({
                "running": redact(running.clone()),
                "running_source": running_source,
                "saved": redact(next.clone()),
                "saved_source": saved_source,
                "managed": managed.map(redact),
                "default": default,
                "set_by": if embedded { Vec::new() } else { set_by(&name) },
                "editable": state.admin.path.is_some() && !infrastructure(&name) && src == "default",
                "reason": if infrastructure(&name) {
                    Some("deployment-owned")
                } else if src != "default" {
                    Some("set by deployment")
                } else if state.admin.path.is_none() {
                    Some("managed configuration disabled")
                } else {
                    None
                },
                "restart_required": running != next,
            }),
        );
    }
    Json(json!({
        "revision": revision,
        "writable": state.admin.path.is_some() && !embedded,
        "auto_reload": state.admin.auto_reload.load(Ordering::Relaxed),
        "settings": fields,
    }))
    .into_response()
}

pub async fn update_settings(
    State(state): State<AppState>,
    Json(change): Json<SettingsChange>,
) -> Response {
    let Some(path) = state.admin.path.as_deref() else {
        return error(StatusCode::CONFLICT, "Managed configuration is disabled");
    };
    if PROCESS_ENV.get().is_none() {
        return error(
            StatusCode::CONFLICT,
            "Embedded configuration is deployment-owned",
        );
    }
    let _guard = state.admin.writes.lock().await;
    let (mut doc, revision) = match read_managed(Some(path)) {
        Ok(v) => v,
        Err(e) => return error(StatusCode::INTERNAL_SERVER_ERROR, e),
    };
    if revision != change.base_revision {
        return error(StatusCode::PRECONDITION_FAILED, "Stale revision");
    }
    let fields = schema();
    for (name, value) in change.set {
        if !fields.iter().any(|(n, _)| n == &name)
            || infrastructure(&name)
            || source(&name) != "default"
        {
            return error(
                StatusCode::CONFLICT,
                format!("Setting {name} is deployment-owned or unknown"),
            );
        }
        if name == "public_url" {
            if let Err(e) = check_public_url(&value) {
                return error(StatusCode::UNPROCESSABLE_ENTITY, e);
            }
        }
        doc.settings.insert(name, value);
    }
    for name in change.reset {
        if !fields.iter().any(|(n, _)| n == &name) || infrastructure(&name) {
            return error(
                StatusCode::CONFLICT,
                format!("Setting {name} is deployment-owned or unknown"),
            );
        }
        doc.settings.remove(&name);
    }
    if let Err(e) = validate_settings(&doc.settings) {
        return error(StatusCode::UNPROCESSABLE_ENTITY, e);
    }
    let next_resolved = resolved_values(&doc.settings);
    let effective_changed = next_resolved != state.admin.running;
    match save(path, &doc) {
        Ok(revision) => {
            let auto_reload = state.admin.auto_reload.load(Ordering::Relaxed);
            let reloading = auto_reload && effective_changed;
            if reloading {
                let notify = Arc::clone(&state.admin.reload);
                tokio::spawn(async move {
                    tokio::time::sleep(Duration::from_millis(50)).await;
                    notify.notify_one();
                });
            }
            Json(json!({
                "revision": revision,
                "applied": !effective_changed || reloading,
                "restart_required": effective_changed && !reloading,
                "reloading": reloading,
            }))
            .into_response()
        }
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn console_describes_every_manageable_setting() {
        let source = include_str!("admin/source.js");
        for (name, _) in schema() {
            assert!(
                infrastructure(&name) || source.contains(&format!("  {name}: {{")),
                "src/admin/source.js has no SETTINGS entry for {name}"
            );
        }
    }

    #[test]
    fn public_url_must_be_a_browser_origin() {
        for good in [
            "",
            "https://a.example",
            "https://a.example/",
            "http://127.0.0.1:3000",
        ] {
            assert!(check_public_url(&json!(good)).is_ok(), "{good}");
        }
        for bad in [
            "a.example",
            "ftp://a.example",
            "https://a.example/almond",
            "https://A.example",
            "https://a.example:443",
        ] {
            assert!(check_public_url(&json!(bad)).is_err(), "{bad}");
        }
    }

    #[test]
    fn managed_file_revisions_and_corruption() {
        let dir = std::env::temp_dir().join(format!("almond-admin-test-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&dir).unwrap();
        let path = dir.join("settings.json");
        let (mut doc, empty) = read_managed(Some(&path)).unwrap();
        doc.settings.insert("upload_max_age".into(), json!("14d"));
        let revision = save(&path, &doc).unwrap();
        assert_ne!(revision, empty);
        assert_eq!(
            read_managed(Some(&path)).unwrap().0.settings["upload_max_age"],
            "14d"
        );
        std::fs::write(&path, b"").unwrap();
        assert!(read_managed(Some(&path)).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
