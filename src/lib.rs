//! Embeddable Blossom server with a separate standalone binary.
//!
//! Configure [`Config::defaults`], initialize [`build_state`], then serve
//! [`create_app`]. Keep [`spawn_background_tasks`]' returned set alive while
//! serving. [`standalone_extras`] adds Almond's own pages and diagnostics.
//!
// Crate-level lint overrides. Deliberate casting choices acknowledged;
// promote cast lints back to `deny` once all refactors are complete.
// `uninlined_format_args`: 500+ tracing calls with emoji prefixes — a bulk
// clippy --fix would produce a 2000-line diff with zero behavioural change.
#![allow(
    clippy::uninlined_format_args,
    clippy::let_underscore_must_use,
    clippy::too_many_arguments,
    clippy::too_many_lines,
    clippy::large_enum_variant,
    clippy::type_complexity,
    clippy::struct_excessive_bools,
    clippy::cast_possible_truncation,
    clippy::cast_possible_wrap,
    clippy::cast_sign_loss,
    clippy::cast_precision_loss,
    clippy::missing_errors_doc,
    clippy::missing_panics_doc,
    clippy::module_name_repetitions,
    clippy::implicit_hasher,
    clippy::needless_pass_by_value,
    clippy::significant_drop_tightening,
    clippy::significant_drop_in_scrutinee,
    clippy::doc_markdown,
    clippy::must_use_candidate
)]

pub mod admin;
pub mod config;
pub mod constants;
pub mod error;
pub mod handlers;
pub mod helpers;
pub mod metrics;
pub mod middleware;
pub mod models;
pub mod services;
pub mod tls;
pub mod trust_network;
pub mod utils;

pub use config::{Config, ConfigError};
pub use models::AppState;

use std::{collections::HashMap, path::PathBuf, sync::Arc, time::Duration};
use tokio::task::JoinSet;

use crate::error::AppError;
use crate::services::{authorization, cashu, file_storage, intake};
use crate::trust_network::{refresh_dvm_pubkeys, refresh_trust_network};
use crate::utils::{
    build_file_index, cleanup_abandoned_chunks, cleanup_expired_blossom_server_lists,
    cleanup_expired_failed_lookups, enforce_storage_limits, initialize_storage,
    migrate_legacy_blobs,
};
use axum::Router;
use tokio::fs;
use tokio::sync::RwLock;
use tracing::{error, info, warn};

const S3_RETRY_INITIAL: Duration = Duration::from_secs(1);
const S3_RETRY_MAX: Duration = Duration::from_secs(300);

use axum::{
    extract::State,
    http::{HeaderMap, StatusCode},
    middleware::from_fn_with_state,
    response::IntoResponse,
    routing::{delete, get, put},
};
use handlers::{
    delete_blob, get_filter, get_inventory, get_metrics, get_upstream, get_wot,
    handle_file_request, list_blobs, mirror_blob, patch_upload, report_blob, upload_file,
};
use middleware::cors_middleware;
use tower::limit::ConcurrencyLimitLayer;
use tower_http::limit::RequestBodyLimitLayer;
use tower_http::timeout::TimeoutLayer;

/// Evaluate the same admission policy as `PUT /upload` without accepting bytes.
///
/// BUD-06 defines this as a preflight only: a client may skip it, and any
/// Cashu token on this HEAD request is ignored rather than redeemed.
async fn head_upload(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<axum::response::Response<axum::body::Body>, AppError> {
    let sha256 = headers
        .get("X-SHA-256")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::BadRequest("Missing X-SHA-256 header".to_owned()))?;
    file_storage::validate_sha256_format(sha256)?;

    let _content_type = headers
        .get("X-Content-Type")
        .and_then(|value| value.to_str().ok())
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| AppError::BadRequest("Missing X-Content-Type header".to_owned()))?;
    let declared_size = headers
        .get("X-Content-Length")
        .and_then(|value| value.to_str().ok())
        .ok_or_else(|| AppError::LengthRequired("Missing X-Content-Length header".to_owned()))?
        .parse::<u64>()
        .map_err(|_| AppError::BadRequest("Invalid X-Content-Length header".to_owned()))?;

    let authorized =
        authorization::authorize(&headers, &state, authorization::Operation::Upload).await?;
    authorized.bind(&state, sha256).await?;

    let max_size = intake::size_limit(&state, intake::Intake::ClientUpload);
    if declared_size > max_size {
        return Err(AppError::PayloadTooLarge(format!(
            "Blob size {declared_size} exceeds the {max_size}-byte limit"
        )));
    }
    if !state.file_index.contains(sha256).await {
        file_storage::ensure_storage_capacity(&state, declared_size).await?;
    }

    if state.feature_paid_upload {
        #[cfg(feature = "cashu")]
        let quote = {
            let now = services::paid_purchase::now();
            let until = services::paid_purchase::target(&headers, now)?;
            let (_, amount) =
                services::paid_purchase::quote(&state, sha256, declared_size, until, now)?;
            if amount == 0 {
                return Ok(axum::response::Response::builder()
                    .status(StatusCode::OK)
                    .body(axum::body::Body::empty())
                    .expect("static response"));
            }
            cashu::Quote {
                amount_sats: amount,
                unit: "sat",
                mints: state.cashu_accepted_mints.clone(),
            }
        };
        #[cfg(not(feature = "cashu"))]
        let quote = cashu::quote(
            state.cashu_price_per_mb,
            &state.cashu_accepted_mints,
            declared_size,
        );
        let mut response = AppError::PaymentRequired {
            amount_sats: quote.amount_sats,
            unit: quote.unit.to_owned(),
            mints: quote.mints.clone(),
        }
        .into_response();
        let response_headers = response.headers_mut();
        response_headers.insert(
            "X-Price-Per-MB",
            quote
                .amount_sats
                .to_string()
                .parse()
                .expect("price is a valid header value"),
        );
        response_headers.insert(
            "X-Price-Unit",
            quote.unit.parse().expect("unit is a valid header value"),
        );
        response_headers.insert(
            "X-Accepted-Mints",
            quote
                .mints
                .join(",")
                .parse()
                .expect("mint list is a valid header value"),
        );
        return Ok(response);
    }

    axum::response::Response::builder()
        .status(StatusCode::OK)
        .body(axum::body::Body::empty())
        .map_err(|_| AppError::InternalError("Failed to build HEAD /upload response".to_owned()))
}

async fn options_upload() -> &'static str {
    "Method not allowed"
}

fn page(
    html: String,
    csp: &'static str,
) -> (
    [(axum::http::HeaderName, &'static str); 3],
    axum::response::Html<String>,
) {
    (
        [
            (axum::http::header::CONTENT_SECURITY_POLICY, csp),
            (axum::http::header::REFERRER_POLICY, "no-referrer"),
            // The pages describe settings that can change at any time.
            (axum::http::header::CACHE_CONTROL, "no-cache"),
        ],
        axum::response::Html(html.replace("{{css}}", include_str!("pages.css"))),
    )
}

/// Homepage: what this server is, and the rules that matter to a visitor.
async fn serve_index(State(state): State<AppState>) -> Result<impl IntoResponse, StatusCode> {
    use models::FeatureMode;

    if !state.feature_homepage_enabled {
        return Err(StatusCode::NOT_FOUND);
    }

    let who = match state.feature_upload_enabled {
        FeatureMode::Off => "Nobody. This server only delivers files.",
        FeatureMode::Public if state.allowed_pubkeys.is_empty() => "Anyone with a Nostr account.",
        FeatureMode::Public => "Only people chosen by the operator.",
        FeatureMode::Wot => "People chosen by the operator, and their Nostr network.",
        FeatureMode::Dvm => "People and automated services chosen by the operator.",
    };
    let how = if state.feature_upload_enabled == FeatureMode::Off {
        ""
    } else {
        " To upload, add the address of this server as a Blossom media server in your app."
    };
    let age = match state.max_file_age_secs {
        // Paid files leave when their paid time is over, whatever the age limit.
        _ if state.feature_paid_upload => {
            "As long as they are paid for, 30 days by default.".to_owned()
        }
        0 => "No fixed end date. The operator may remove files at any time.".to_owned(),
        secs => format!("Up to {}.", readable_age(secs)),
    };
    let price =
        if state.feature_paid_upload {
            format!(
            "\n        <div><dt>Price</dt><dd>{} {} per MB for every 30 days, paid with Cashu. \
             <a href=\"/renew\">Keep a file longer</a></dd></div>",
            state.cashu_price_per_mb,
            if state.cashu_price_per_mb == 1 { "sat" } else { "sats" }
        )
        } else {
            String::new()
        };
    let admin = if state.admin_enabled {
        "<a href=\"/admin/\">Administration</a>"
    } else {
        ""
    };
    // Every inserted value is built here from numbers and fixed text.
    let html = include_str!("index.html")
        .replace("{{how}}", how)
        .replace("{{who}}", who)
        .replace("{{size}}", &readable_size(state.max_blob_size_bytes))
        .replace("{{age}}", &age)
        .replace("{{price}}", &price)
        .replace("{{admin}}", admin);
    Ok(page(
        html,
        "default-src 'none'; style-src 'unsafe-inline'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'",
    ))
}

/// Paid extension of a stored blob, for visitors without an account.
/// Exists only while uploads are paid; `/retain` refuses otherwise.
async fn serve_renew(State(state): State<AppState>) -> Result<impl IntoResponse, StatusCode> {
    if !(state.feature_homepage_enabled && state.feature_paid_upload) {
        return Err(StatusCode::NOT_FOUND);
    }
    // Requests stay on this server, so a pasted token cannot leak elsewhere.
    Ok(page(
        include_str!("renew.html").to_owned(),
        "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; connect-src 'self'; form-action 'none'; base-uri 'none'; frame-ancestors 'none'",
    ))
}

/// Largest unit first, rounded down to one decimal: "1.5 GB".
fn readable_size(bytes: u64) -> String {
    let (unit, factor) = [
        ("TB", 1 << 40),
        ("GB", 1 << 30),
        ("MB", 1 << 20),
        ("KB", 1 << 10),
    ]
    .into_iter()
    .find(|(_, factor)| bytes >= *factor)
    .unwrap_or(("bytes", 1));
    match bytes % factor * 10 / factor {
        0 => format!("{} {unit}", bytes / factor),
        tenth => format!("{}.{tenth} {unit}", bytes / factor),
    }
}

/// Largest unit that divides the age evenly: "30 days", "90 minutes".
fn readable_age(secs: u64) -> String {
    let (unit, factor) = [("day", 86_400), ("hour", 3_600), ("minute", 60)]
        .into_iter()
        .find(|(_, factor)| secs.is_multiple_of(*factor))
        .unwrap_or(("second", 1));
    match secs / factor {
        1 => format!("1 {unit}"),
        n => format!("{n} {unit}s"),
    }
}

async fn serve_favicon(State(state): State<AppState>) -> Result<impl IntoResponse, StatusCode> {
    if !state.feature_homepage_enabled {
        return Err(StatusCode::NOT_FOUND);
    }

    Ok((
        [(axum::http::header::CONTENT_TYPE, "image/x-icon")],
        include_bytes!("../docs/public/favicon.ico").as_slice(),
    ))
}

async fn serve_admin() -> impl IntoResponse {
    (
        [
            (axum::http::header::CONTENT_TYPE, "text/html; charset=utf-8"),
            (axum::http::header::CONTENT_SECURITY_POLICY, "default-src 'none'; script-src 'self'; style-src 'self'; connect-src 'self' wss: ws:; img-src 'self' blob:; media-src 'self' blob:; object-src 'none'; base-uri 'none'; frame-ancestors 'none'"),
            (axum::http::header::CACHE_CONTROL, "no-store"),
        ],
        include_str!("admin/index.html"),
    )
}

async fn serve_admin_css() -> impl IntoResponse {
    (
        [(axum::http::header::CONTENT_TYPE, "text/css; charset=utf-8")],
        include_str!("admin/style.css"),
    )
}

async fn serve_admin_js() -> impl IntoResponse {
    (
        [(
            axum::http::header::CONTENT_TYPE,
            "text/javascript; charset=utf-8",
        )],
        include_str!("admin/app.js"),
    )
}

/// The Blossom endpoints (BUD-01/02/04/06/09), including the root
/// `/{filename}` blob route. Almond's own pages and diagnostics are in
/// [`standalone_extras`].
pub fn create_app(state: AppState) -> Router {
    let routes = Router::new()
        .route(
            "/upload",
            put(upload_file)
                .head(head_upload)
                .options(options_upload)
                .patch(patch_upload),
        )
        .route("/list", get(list_blobs))
        .route("/list/{id}", get(list_blobs))
        .route(
            "/mirror",
            put(mirror_blob).layer(RequestBodyLimitLayer::new(64 * 1024)),
        )
        .route("/report", put(report_blob))
        .route("/{filename}", delete(delete_blob))
        .route(
            "/{filename}",
            get(handle_file_request)
                .head(handle_file_request)
                .layer(axum::middleware::from_fn(middleware::isolate_documents)),
        );
    #[cfg(feature = "cashu")]
    let routes = routes.route(
        "/retain/{sha256}",
        put(handlers::retain::retain).head(handlers::retain::retain),
    );
    let routes = if state.admin_enabled {
        let admin_routes = Router::new()
            .route("/admin/api/me", get(admin::me))
            .route(
                "/admin/api/session",
                axum::routing::post(admin::create_session).delete(admin::end_session),
            )
            .route(
                "/admin/api/settings",
                get(admin::settings).patch(admin::update_settings),
            )
            .route(
                "/admin/api/collaborators",
                get(admin::collaborators).patch(admin::update_collaborators),
            )
            .route("/admin/api/status", get(handlers::admin_moderation::status))
            .route("/admin/api/blobs", get(handlers::admin_moderation::blobs))
            .route(
                "/admin/api/blobs/{hash}",
                get(handlers::admin_moderation::blob),
            )
            .route(
                "/admin/api/blobs/{hash}/preview",
                get(handlers::admin_moderation::preview),
            )
            .route(
                "/admin/api/reports",
                get(handlers::admin_moderation::reports),
            )
            .route(
                "/admin/api/activity",
                get(handlers::admin_moderation::activity),
            )
            .route(
                "/admin/api/activity/{id}/reconcile",
                axum::routing::post(handlers::admin_moderation::reconcile_activity),
            )
            .route("/admin/api/blocks", get(handlers::admin_moderation::blocks))
            .route(
                "/admin/api/actions",
                axum::routing::post(handlers::admin_moderation::actions),
            );
        #[cfg(feature = "cashu")]
        let admin_routes = admin_routes
            .route("/admin/wallet", get(handlers::admin_wallet::balance))
            .route(
                "/admin/withdraw",
                axum::routing::post(handlers::admin_wallet::withdraw),
            )
            .route("/admin/withdraw/{id}", get(handlers::admin_wallet::status))
            .route(
                "/admin/withdraw/{id}/reclaim",
                axum::routing::post(handlers::admin_wallet::reclaim),
            );
        routes
            .merge(admin_routes.layer(from_fn_with_state(state.clone(), admin::admin_auth)))
            .route("/admin/api/challenge", get(admin::challenge))
            .route("/admin/api/setup", get(admin::setup_status))
            .route(
                "/admin/api/setup/claim",
                axum::routing::post(admin::claim_setup),
            )
            .route(
                "/admin",
                get(|| async { axum::response::Redirect::permanent("/admin/") }),
            )
            .route("/admin/", get(serve_admin))
            .route("/admin/style.css", get(serve_admin_css))
            .route("/admin/app.js", get(serve_admin_js))
    } else {
        routes
    };
    with_common_layers(routes, state)
}

/// Almond's homepage, favicon, renewal page, filter and diagnostics endpoints.
/// The standalone binary merges these onto [`create_app`].
pub fn standalone_extras(state: AppState) -> Router {
    let routes = Router::new()
        .route("/_wot", get(get_wot))
        .route("/filter", get(get_filter))
        .route("/inventory", get(get_inventory))
        .route("/_upstream", get(get_upstream))
        .route("/_metrics", get(get_metrics))
        .route("/metrics", get(get_metrics))
        .route("/", get(serve_index))
        .route("/index.html", get(serve_index))
        .route("/favicon.ico", get(serve_favicon))
        .route("/renew", get(serve_renew));
    with_common_layers(routes, state)
}

/// axum applies `Router::layer` per route, so layering each router
/// separately behaves exactly like layering their merge.
fn with_common_layers(routes: Router<AppState>, state: AppState) -> Router {
    let max_blob_size = usize::try_from(state.max_blob_size_bytes)
        .expect("MAX_BLOB_SIZE_MB does not fit the platform request-body limit");
    routes
        .layer(RequestBodyLimitLayer::new(max_blob_size))
        .layer(TimeoutLayer::with_status_code(
            StatusCode::REQUEST_TIMEOUT,
            Duration::from_secs(60),
        ))
        .layer(ConcurrencyLimitLayer::new(256))
        .layer(from_fn_with_state(state.clone(), cors_middleware))
        .with_state(state)
}

/// Clear temp directory recursively, removing all files and subdirectories
async fn clear_temp_directory(temp_dir: &PathBuf) -> Result<(), std::io::Error> {
    if !temp_dir.exists() {
        return Ok(());
    }

    let mut entries = fs::read_dir(temp_dir).await?;
    let mut removed_count = 0;

    while let Some(entry) = entries.next_entry().await? {
        let path = entry.path();

        if path.is_dir() {
            // Recursively remove directory
            fs::remove_dir_all(&path).await?;
            removed_count += 1;
            info!("🗑️  Removed temp directory: {}", path.display());
        } else if path.is_file() {
            // Remove file
            fs::remove_file(&path).await?;
            removed_count += 1;
            info!("🗑️  Removed temp file: {}", path.display());
        }
    }

    if removed_count > 0 {
        info!("✅ Cleared {} items from temp directory", removed_count);
    }

    Ok(())
}

/// Validate configuration and initialize storage, indexes, clients and metrics.
///
/// This does not read argv or environment variables, bind a listener, create
/// TLS certificates, start periodic jobs, or install a global crypto provider.
/// For WoT/DVM access or custom-origin author discovery, the host must install
/// its chosen rustls [`rustls::crypto::CryptoProvider`] before calling this function.
/// Invalid settings are rejected before storage is touched.
///
/// A Cashu wallet failure is returned as a boxed [`AppError`].
pub async fn build_state(
    cfg: &Config,
) -> Result<AppState, Box<dyn std::error::Error + Send + Sync>> {
    cfg.check()?;
    let needs_relays = cfg.upload_access.requires_wot()
        || cfg.mirror_access.requires_wot()
        || cfg.report_access.requires_wot()
        || cfg.custom_origin_access.is_enabled()
        || cfg.upload_access.requires_dvm()
        || cfg.mirror_access.requires_dvm();
    if needs_relays && rustls::crypto::CryptoProvider::get_default().is_none() {
        return Err(
            "Relay-backed features require the host to install a rustls CryptoProvider before build_state"
                .into(),
        );
    }
    let storage = models::StorageLayout::new(cfg.storage_path.clone());
    initialize_storage(&storage)
        .await
        .map_err(|error| format!("Failed to initialize storage layout: {error}"))?;
    info!("⚙️ Storage path: {}", storage.root.display());

    let native_s3 = if cfg.s3_endpoint.is_some() {
        let settings = services::native_storage::S3Settings {
            endpoint: cfg.s3_endpoint.clone().expect("validated"),
            bucket: cfg.s3_bucket.clone().expect("validated"),
            access_key_id: cfg.s3_access_key_id.clone().expect("validated"),
            secret_access_key: cfg.s3_secret_access_key.clone().expect("validated"),
            region: cfg.s3_region.clone(),
            force_path_style: cfg.s3_force_path_style,
        };
        info!("S3 native storage enabled for bucket {}", settings.bucket);
        Some(Arc::new(
            services::native_storage::NativeS3Storage::connect(settings).await,
        ))
    } else {
        None
    };

    // Clear temp directory on startup.
    if storage.temp.exists() {
        info!(
            "🧹 Clearing temp directory on startup: {}",
            storage.temp.display()
        );
        if let Err(error) = clear_temp_directory(&storage.temp).await {
            error!(
                "⚠️  Failed to clear temp directory {}: {}",
                storage.temp.display(),
                error
            );
            warn!("⚠️  Continuing startup with existing temp files (they may be orphaned)");
        }
    }

    migrate_legacy_blobs(&storage)
        .await
        .map_err(|error| format!("Failed to migrate legacy storage: {error}"))?;
    let file_index = Arc::new(services::blob_index::BlobIndex::new());
    build_file_index(&storage, &file_index)
        .await
        .map_err(|error| format!("Failed to reconstruct blob index: {error}"))?;
    if let Some(s3) = &native_s3 {
        // An unreachable bucket degrades the instance instead of failing it;
        // `start_s3_recovery_job` keeps retrying.
        if let Err(error) = s3.sync_index(&file_index, &storage).await {
            warn!("⚠️ S3 unavailable at startup, serving local blobs only: {error}");
        }
    }

    let serve_file_index = Arc::new(RwLock::new(HashMap::new()));
    if let Some(path) = &cfg.serve_files_path {
        info!(
            "📁 Serve files enabled: {} (manifest: {}, refresh: {}s)",
            path.display(),
            cfg.serve_files_manifest_name,
            cfg.serve_files_refresh_interval.as_secs()
        );

        if let Err(e) = services::serve_files::refresh_serve_file_index(
            path,
            &cfg.serve_files_manifest_name,
            &serve_file_index,
            &cfg.serve_files_manifest_dir(),
        )
        .await
        {
            warn!(
                "⚠️ Failed to build serve files index for {}: {}",
                path.display(),
                e
            );
        }
    }

    // Initialize Prometheus metrics
    let metrics = metrics::Metrics::new();
    info!("✅ Prometheus metrics initialized");

    let any_paid_feature = !cfg.cashu_paid.is_empty();
    let cashu_accepted_mints: Vec<String> = cfg.cashu_mint.iter().cloned().collect();

    if any_paid_feature {
        info!(
            "💰 Cashu payments enabled for {:?} - Price: {} sats/MiB, Mint: {:?}",
            cfg.cashu_paid, cfg.cashu_price_per_mib, cfg.cashu_mint
        );
    }

    info!("HLS mirror concurrency: {}", cfg.hls_mirror_concurrency);

    #[cfg(feature = "cashu")]
    let cashu_wallet = if any_paid_feature {
        match cashu::init_wallet(&cfg.cashu_wallet_path, &cashu_accepted_mints).await {
            Ok(wallet) => {
                info!("💰 Cashu wallet ready for payments");
                Some(wallet)
            }
            Err(e) => {
                error!("💰 Failed to initialize Cashu wallet: {}", e);
                error!(
                    "💰 Cannot start with paid features enabled but wallet initialization failed"
                );
                return Err(Box::new(e));
            }
        }
    } else {
        None
    };

    #[cfg(feature = "cashu")]
    if let Some(wallet) = &cashu_wallet {
        cashu::recover_wallet(wallet, &cfg.cashu_wallet_path).await?;
    }

    #[cfg(feature = "cashu")]
    let paid_store = if any_paid_feature || cfg.cashu_wallet_path.exists() {
        Some(services::paid_store::PaidStore::open(&cfg.cashu_wallet_path).await?)
    } else {
        None
    };

    info!(
        "⚙️ Blossom server list cache TTL: {}s",
        cfg.server_list_cache_ttl.as_secs()
    );

    info!(
        "⚙️ Access - Upload: {}, Mirror: {}, List: {}, CustomOrigin: {}, Homepage: {}, Report: {}",
        cfg.upload_access.as_str(),
        cfg.mirror_access.as_str(),
        cfg.list_enabled,
        cfg.custom_origin_access.as_str(),
        cfg.homepage_enabled,
        cfg.report_access.as_str()
    );

    if cfg.report_access.is_enabled() {
        info!("⚙️ Report action: {}", cfg.report_action.as_str());
    }

    if !cfg.dvm_kinds.is_empty() {
        info!("🤖 DVM allowed kinds: {:?}", cfg.dvm_kinds);
    }

    if !cfg.upstream_servers.is_empty() {
        info!("⚙️ Upstream servers: {:?}", cfg.upstream_servers);
        info!("⚙️ Upstream mode: {}", cfg.upstream_mode.as_str());
        info!(
            "⚙️ Upstream download size limit: {} bytes",
            cfg.upstream_max_download_size
        );
    }

    let upstream_client = services::upload::create_upstream_client()
        .map_err(|error| format!("Failed to build upstream HTTP client: {error}"))?;

    let state = AppState {
        admin: Arc::new(admin::AdminState::new(cfg)?),
        admin_enabled: cfg.admin_enabled,
        started_at: std::time::Instant::now(),
        shutdown: tokio_util::sync::CancellationToken::new(),
        native_s3,
        storage,
        blob_mutation_locks: Arc::new(models::BlobMutationLocks::default()),
        superseded_blob_deletions: Arc::new(RwLock::new(Vec::new())),
        file_index,
        serve_file_index,
        serve_files_path: cfg.serve_files_path.clone(),
        serve_files_manifest_dir: cfg.serve_files_manifest_dir(),
        serve_files_manifest_name: cfg.serve_files_manifest_name.clone(),
        serve_files_refresh_interval_secs: cfg.serve_files_refresh_interval.as_secs(),
        cors_allowed_origins: cfg.cors_origins.clone(),
        max_total_size: cfg.storage_max_size,
        max_total_files: cfg.storage_max_files,
        max_blob_size_bytes: cfg.blob_max_size,
        min_free_disk_bytes: cfg.storage_min_free,
        bind_addr: cfg.bind_addr.to_string(),
        public_url: cfg.public_url(),
        cleanup_interval_secs: cfg.cleanup_interval.as_secs(),
        changes_pending: Arc::new(RwLock::new(true)),
        allowed_pubkeys: cfg.allowed_npubs.clone(),
        trusted_pubkeys: Arc::new(RwLock::new(HashMap::new())),
        dvm_pubkeys: Arc::new(RwLock::new(std::collections::HashSet::new())),
        dvm_allowed_kinds: cfg.dvm_kinds.clone(),
        dvm_relays: cfg.dvm_relays.clone(),
        dvm_refresh_interval: cfg.dvm_refresh_interval,
        max_file_age_secs: cfg.upload_max_age.as_secs(),
        max_upstream_cache_ttl_secs: cfg.upstream_cache_ttl.as_secs(),
        filter_cache: Arc::new(RwLock::new(None)),
        inventory_cache: Arc::new(RwLock::new(None)),
        upstream_servers: cfg.upstream_servers.clone(),
        upstream_mode: cfg.upstream_mode,
        max_upstream_download_size_bytes: cfg.upstream_max_download_size,
        upstream_client,
        max_chunk_size_bytes: cfg.chunk_max_size,
        chunk_cleanup_timeout: cfg.chunk_session_timeout,
        max_chunk_upload_sessions: cfg.chunk_max_sessions,
        max_chunk_upload_sessions_per_pubkey: cfg.chunk_max_sessions_per_pubkey,
        feature_upload_enabled: cfg.upload_access,
        feature_mirror_enabled: cfg.mirror_access,
        feature_list_enabled: cfg.list_enabled,
        feature_custom_upstream_origin_enabled: cfg.custom_origin_access,
        feature_homepage_enabled: cfg.homepage_enabled,
        upstream_fills: Arc::new(services::download::UpstreamFills::default()),
        chunk_sessions: Arc::new(services::chunk_sessions::ChunkSessions::new(
            services::chunk_sessions::SessionLimits {
                max_sessions: cfg.chunk_max_sessions,
                max_sessions_per_pubkey: cfg.chunk_max_sessions_per_pubkey,
            },
        )),
        failed_upstream_lookups: Arc::new(RwLock::new(HashMap::new())),
        blossom_server_lists: Arc::new(RwLock::new(HashMap::new())),
        blossom_server_list_cache_ttl: cfg.server_list_cache_ttl,
        metrics,
        report_action: cfg.report_action,
        feature_report_enabled: cfg.report_access,
        auth_max_ttl_secs: cfg.auth_max_ttl.as_secs(),
        auth_clock_skew_secs: cfg.auth_clock_skew.as_secs(),
        auth_require_server_tag: cfg.auth_require_server_tag,
        metrics_bearer_token: cfg
            .metrics_token
            .as_ref()
            .filter(|token| !token.trim().is_empty())
            .cloned(),
        destructive_event_replays: Arc::new(RwLock::new(HashMap::new())),
        feature_paid_upload: cfg.cashu_paid.contains(&cashu::PaidOperation::Upload),
        feature_paid_mirror: cfg.cashu_paid.contains(&cashu::PaidOperation::Mirror),
        feature_paid_download: cfg.cashu_paid.contains(&cashu::PaidOperation::Download),
        cashu_price_per_mb: cfg.cashu_price_per_mib,
        cashu_accepted_mints,
        cashu_wallet_path: cfg.cashu_wallet_path.clone(),
        #[cfg(feature = "cashu")]
        cashu_wallet,
        #[cfg(feature = "cashu")]
        paid_store,
        #[cfg(feature = "cashu")]
        paid_admission_lock: Arc::new(tokio::sync::Mutex::new(())),
        hls_mirror_concurrency: cfg.hls_mirror_concurrency,
    };
    #[cfg(feature = "cashu")]
    if state.paid_store.is_some() {
        services::paid_recovery::recover(&state).await?;
    }
    Ok(state)
}

/// Spawn periodic jobs using the initialized state's feature modes and settings.
/// Dropping the returned set aborts them all, so hold it while serving the state.
pub fn spawn_background_tasks(state: &AppState) -> JoinSet<()> {
    let mut tasks = JoinSet::new();
    start_cleanup_job(&mut tasks, state.clone());
    start_chunk_cleanup_job(&mut tasks, state.clone());
    start_s3_recovery_job(&mut tasks, state.clone());

    // Only spawn jobs whose features are enabled.
    if state.feature_upload_enabled.requires_wot()
        || state.feature_mirror_enabled.requires_wot()
        || state.feature_report_enabled.requires_wot()
        || state.feature_custom_upstream_origin_enabled.requires_wot()
    {
        start_trust_network_refresh_job(&mut tasks, state.clone());
    }

    if state.feature_upload_enabled.requires_dvm() || state.feature_mirror_enabled.requires_dvm() {
        start_dvm_refresh_job(&mut tasks, state.clone());
    }

    if let Some(path) = &state.serve_files_path {
        services::serve_files::start_refresh_job(
            &mut tasks,
            path.clone(),
            state.serve_files_manifest_name.clone(),
            state.serve_files_refresh_interval_secs,
            state.serve_file_index.clone(),
            state.serve_files_manifest_dir.clone(),
        );
    }
    tasks
}

/// Retry the S3 listing with exponential backoff until the bucket answers.
fn start_s3_recovery_job(tasks: &mut JoinSet<()>, state: AppState) {
    let Some(s3) = state.native_s3.clone() else {
        return;
    };
    tasks.spawn(async move {
        let mut delay = S3_RETRY_INITIAL;
        while s3.status() != services::native_storage::S3Status::Available {
            tokio::time::sleep(delay).await;
            match s3.sync_index(&state.file_index, &state.storage).await {
                Ok(()) => info!("✅ S3 available again, blobs indexed"),
                Err(error) => warn!("⚠️ S3 still unavailable: {error}"),
            }
            delay = (delay * 2).min(S3_RETRY_MAX);
        }
    });
}

fn start_cleanup_job(tasks: &mut JoinSet<()>, state: AppState) {
    tasks.spawn(async move {
        let mut interval = tokio::time::interval(Duration::from_secs(state.cleanup_interval_secs));
        loop {
            interval.tick().await;
            // Expiry must run even during idle periods so cache TTL is bounded
            // by one configured cleanup interval.
            enforce_storage_limits(&state).await;
            *state.changes_pending.write().await = false;

            cleanup_expired_failed_lookups(&state).await;
            cleanup_expired_blossom_server_lists(&state).await;
        }
    });
}

fn start_chunk_cleanup_job(tasks: &mut JoinSet<()>, state: AppState) {
    tasks.spawn(async move {
        // Run chunk cleanup every 5 minutes
        let mut interval = tokio::time::interval(Duration::from_secs(5 * 60));
        loop {
            interval.tick().await;
            cleanup_abandoned_chunks(&state).await;
        }
    });
}

fn start_trust_network_refresh_job(tasks: &mut JoinSet<()>, state: AppState) {
    tasks.spawn(async move {
        info!("✅ Trust network refresh enabled - features using WOT mode");

        let mut interval = tokio::time::interval(Duration::from_secs(4 * 3600));
        loop {
            interval.tick().await;
            if !state.allowed_pubkeys.is_empty() {
                match refresh_trust_network(&state.allowed_pubkeys).await {
                    Ok(trusted) => {
                        let mut trusted_pubkeys = state.trusted_pubkeys.write().await;
                        *trusted_pubkeys = trusted;
                    }
                    Err(e) => {
                        error!("Failed to refresh trust network: {}", e);
                    }
                }
            }
        }
    });
}

fn start_dvm_refresh_job(tasks: &mut JoinSet<()>, state: AppState) {
    tasks.spawn(async move {
        info!(
            "✅ DVM refresh enabled - allowed kinds: {:?}, interval: {}s",
            state.dvm_allowed_kinds,
            state.dvm_refresh_interval.as_secs()
        );

        // Refresh periodically
        let mut interval = tokio::time::interval(state.dvm_refresh_interval);
        loop {
            interval.tick().await;
            match refresh_dvm_pubkeys(&state.dvm_allowed_kinds, &state.dvm_relays).await {
                Ok(pubkeys) => {
                    info!("🤖 DVM refresh complete: {} pubkeys", pubkeys.len());
                    let mut dvm_pubkeys = state.dvm_pubkeys.write().await;
                    *dvm_pubkeys = pubkeys;
                }
                Err(e) => {
                    error!("Failed to refresh DVM pubkeys: {}", e);
                }
            }
        }
    });
}
