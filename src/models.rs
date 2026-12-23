use crate::constants::DEFAULT_MIME_TYPE;
use crate::helpers::build_public_blob_url;
use crate::metrics::Metrics;
use crate::services::blob_index::BlobIndex;
#[cfg(feature = "cashu")]
use cdk::wallet::Wallet as CdkWallet;
use nostr_sdk::prelude::*;
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, HashSet},
    path::PathBuf,
    sync::{Arc, Weak},
    time::Instant,
};
use tokio::sync::{Mutex, OwnedMutexGuard, RwLock};

/// Feature mode controlling access to features
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
pub enum FeatureMode {
    /// Feature is disabled
    Off,
    /// Feature is enabled only for WOT (Web of Trust) pubkeys
    Wot,
    /// Feature is enabled only for DVMs announcing allowed kinds
    Dvm,
    /// Feature is enabled for everyone
    Public,
}

impl FeatureMode {
    /// Check if feature is enabled (wot, dvm, or public)
    #[must_use]
    pub fn is_enabled(&self) -> bool {
        matches!(
            self,
            FeatureMode::Wot | FeatureMode::Dvm | FeatureMode::Public
        )
    }

    /// Check if feature requires WOT validation
    #[must_use]
    pub fn requires_wot(&self) -> bool {
        matches!(self, FeatureMode::Wot)
    }

    /// Check if feature requires DVM validation
    #[must_use]
    pub fn requires_dvm(&self) -> bool {
        matches!(self, FeatureMode::Dvm)
    }

    /// Convert to string for metrics/logging
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            FeatureMode::Off => "off",
            FeatureMode::Wot => "wot",
            FeatureMode::Dvm => "dvm",
            FeatureMode::Public => "public",
        }
    }
}

/// Upstream mode controlling how files are fetched from upstream servers
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, clap::ValueEnum, Serialize)]
pub enum UpstreamMode {
    /// Stream from upstream while saving a local copy
    #[default]
    Proxy,
    /// 302 redirect to upstream, no local copy
    Redirect,
    /// 302 redirect to upstream, local copy downloaded in the background
    // `redirect_and_cache`: pre-0.5 spelling, kept for deployed configs.
    #[value(name = "redirect-and-cache", alias = "redirect_and_cache")]
    RedirectAndCache,
}

impl UpstreamMode {
    /// Check if this mode uses redirect (vs proxy)
    #[must_use]
    pub fn is_redirect(&self) -> bool {
        matches!(
            self,
            UpstreamMode::Redirect | UpstreamMode::RedirectAndCache
        )
    }

    /// Check if this mode caches in background after redirect
    #[must_use]
    pub fn caches_in_background(&self) -> bool {
        matches!(self, UpstreamMode::RedirectAndCache)
    }

    /// Convert to string for logging
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            UpstreamMode::Proxy => "proxy",
            UpstreamMode::Redirect => "redirect",
            UpstreamMode::RedirectAndCache => "redirect-and-cache",
        }
    }
}

/// Action to take when a blob is reported (BUD-09)
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum, Serialize)]
pub enum ReportAction {
    /// Quarantine the blob (move to quarantine directory, still accessible to admins)
    Quarantine,
    /// Delete the blob permanently
    Delete,
}

impl ReportAction {
    /// Convert to string for logging
    #[must_use]
    pub fn as_str(&self) -> &'static str {
        match self {
            ReportAction::Quarantine => "quarantine",
            ReportAction::Delete => "delete",
        }
    }
}

#[derive(Clone)]
pub struct ServeFileMetadata {
    pub path: PathBuf,
    pub extension: Option<String>,
    pub mime_type: Option<String>,
    pub size: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub enum FileLocation {
    Local(PathBuf),
    S3 { key: String },
}

/// The reason Almond retains a completed local blob.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum BlobOrigin {
    #[default]
    Upload,
    UpstreamCache,
}

/// Explicit storage roots below `STORAGE_PATH`.
#[derive(Debug, Clone)]
pub struct StorageLayout {
    pub root: PathBuf,
    pub uploads: PathBuf,
    pub upstream_cache: PathBuf,
    pub temp: PathBuf,
    pub quarantine: PathBuf,
    /// BUD-09 report audit records: one JSON per report event, never indexed.
    pub reports: PathBuf,
}

impl StorageLayout {
    #[must_use]
    pub fn new(root: PathBuf) -> Self {
        Self {
            uploads: root.join("uploads"),
            upstream_cache: root.join("upstream-cache"),
            temp: root.join("temp"),
            quarantine: root.join("quarantine"),
            reports: root.join("reports"),
            root,
        }
    }
}

/// Serializes publication and deletion of one hash without blocking unrelated blobs.
#[derive(Default)]
pub struct BlobMutationLocks {
    locks: Mutex<HashMap<String, Weak<Mutex<()>>>>,
}

impl BlobMutationLocks {
    pub async fn lock(&self, sha256: &str) -> OwnedMutexGuard<()> {
        let lock = {
            let mut locks = self.locks.lock().await;
            locks.retain(|_, lock| lock.strong_count() > 0);
            locks
                .entry(sha256.to_owned())
                .or_insert_with(Weak::new)
                .upgrade()
                .unwrap_or_else(|| {
                    let lock = Arc::new(Mutex::new(()));
                    locks.insert(sha256.to_owned(), Arc::downgrade(&lock));
                    lock
                })
        };
        lock.lock_owned().await
    }
}

#[derive(Clone, Serialize, Deserialize)]
pub struct FileMetadata {
    pub location: FileLocation,
    pub extension: Option<String>,
    pub mime_type: Option<String>,
    pub size: u64,
    pub created_at: u64,
    pub pubkey: Option<PublicKey>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration: Option<u64>,
    #[serde(default)]
    pub origin: BlobOrigin,
}

/// A rendered BUD-11 filter response, valid for one index generation.
///
/// Building a filter walks every hash and allocates proportionally to the
/// index, so it is rebuilt on mutation rather than per request.
pub struct CachedFilter {
    /// `BlobIndex` generation this was built from.
    pub generation: u64,
    pub body: bytes::Bytes,
    pub etag: String,
    /// HTTP-date (`IMF-fixdate`) recording when this snapshot was built.
    pub last_modified: String,
}

/// A rendered BUD-14 inventory, valid for one index generation and at most
/// [`INVENTORY_MAX_AGE_SECS`] (expirations do not move the generation).
pub struct CachedInventory {
    pub generation: u64,
    /// Snapshot cutoff, Unix seconds.
    pub snapshot_at: u64,
    pub body: bytes::Bytes,
    pub etag: String,
}

pub const INVENTORY_MAX_AGE_SECS: u64 = 60;

#[derive(Clone)]
pub struct AppState {
    pub admin: Arc<crate::admin::AdminState>,
    pub admin_enabled: bool,
    pub started_at: Instant,
    /// Cancelled once this state is replaced; stops work that outlives requests.
    pub shutdown: tokio_util::sync::CancellationToken,
    pub storage: StorageLayout,
    pub blob_mutation_locks: Arc<BlobMutationLocks>,
    /// Superseded copies whose deletion failed after a preferred entry was indexed.
    pub superseded_blob_deletions: Arc<RwLock<Vec<(String, FileMetadata)>>>,
    pub file_index: Arc<BlobIndex>,
    /// Optional S3-compatible backend for native blobs. Upstream cache stays local.
    pub native_s3: Option<crate::services::native_storage::SharedNativeS3Storage>,
    pub serve_file_index: Arc<RwLock<HashMap<String, Arc<ServeFileMetadata>>>>,
    pub serve_files_path: Option<PathBuf>,
    pub serve_files_manifest_dir: PathBuf,
    pub serve_files_manifest_name: String,
    pub serve_files_refresh_interval_secs: u64,
    /// Aggregate size limit; 0 = unlimited.
    pub max_total_size: u64,
    /// Aggregate completed-blob limit; 0 = unlimited.
    pub max_total_files: usize,
    /// Absolute ceiling for one blob, including streaming and chunked uploads.
    pub max_blob_size_bytes: u64,
    /// Disk space that must remain available after accepting a write.
    pub min_free_disk_bytes: u64,
    /// Origins permitted to read non-blob API and diagnostic responses.
    pub cors_allowed_origins: Vec<String>,
    pub bind_addr: String,
    pub public_url: String,
    pub cleanup_interval_secs: u64,
    pub changes_pending: Arc<RwLock<bool>>,
    pub allowed_pubkeys: Vec<PublicKey>,
    pub trusted_pubkeys: Arc<RwLock<HashMap<PublicKey, usize>>>,
    /// Pubkeys of DVMs that announce services for allowed kinds
    pub dvm_pubkeys: Arc<RwLock<HashSet<PublicKey>>>,
    /// NIP-90 kinds that DVMs must announce to be allowed (e.g., 5207 for video-transform-hls)
    pub dvm_allowed_kinds: Vec<u16>,
    /// Relays to query for DVM announcements
    pub dvm_relays: Vec<String>,
    /// How often to refresh DVM pubkeys
    pub dvm_refresh_interval: std::time::Duration,
    /// Maximum age of uploads in seconds, 0 = no age expiry.
    pub max_file_age_secs: u64,
    /// Upstream cache TTL in seconds, 0 = no TTL.
    pub max_upstream_cache_ttl_secs: u64,
    /// Cached BUD-11 filter, rebuilt only when the index generation moves.
    pub filter_cache: Arc<RwLock<Option<CachedFilter>>>,
    /// Cached BUD-14 inventory, rebuilt when the index generation moves or
    /// it exceeds [`INVENTORY_MAX_AGE_SECS`].
    pub inventory_cache: Arc<RwLock<Option<CachedInventory>>>,
    pub upstream_servers: Vec<String>,
    pub upstream_mode: UpstreamMode,
    pub max_upstream_download_size_bytes: u64,
    /// Shared, connection-pooled client for all upstream blob fetches.
    /// Cloning is cheap; the pool lives for the process lifetime.
    pub upstream_client: reqwest::Client,
    pub max_chunk_size_bytes: u64,
    pub chunk_cleanup_timeout: std::time::Duration,
    /// Maximum active resumable upload sessions across all identities.
    pub max_chunk_upload_sessions: usize,
    /// Maximum active resumable upload sessions per authenticated pubkey.
    pub max_chunk_upload_sessions_per_pubkey: usize,
    pub feature_upload_enabled: FeatureMode,
    pub feature_mirror_enabled: FeatureMode,
    pub feature_list_enabled: bool,
    pub feature_custom_upstream_origin_enabled: FeatureMode,
    pub feature_homepage_enabled: bool,
    /// Shared upstream cache fills: one upstream transfer per blob and source
    /// context, plus the fill/reader/disk ceilings that bound them.
    pub upstream_fills: Arc<crate::services::download::UpstreamFills>,
    pub chunk_sessions: Arc<crate::services::chunk_sessions::ChunkSessions>,
    pub failed_upstream_lookups: Arc<RwLock<HashMap<String, Instant>>>,
    pub blossom_server_lists: Arc<RwLock<HashMap<PublicKey, (Vec<String>, Instant)>>>,
    pub blossom_server_list_cache_ttl: std::time::Duration,
    // Prometheus metrics
    pub metrics: Metrics,
    /// Action to take when a blob is reported (quarantine or delete)
    pub report_action: ReportAction,
    /// Whether reports feature is enabled
    pub feature_report_enabled: FeatureMode,
    /// Maximum acceptable authorization event expiration window and clock skew.
    pub auth_max_ttl_secs: u64,
    pub auth_clock_skew_secs: u64,
    /// Reject authorization events without a matching `server` tag.
    pub auth_require_server_tag: bool,
    /// Metrics are disabled unless an administrator configures this bearer token.
    pub metrics_bearer_token: Option<String>,
    /// Event IDs accepted for destructive operations, retained until their expiry.
    pub destructive_event_replays: Arc<RwLock<HashMap<String, u64>>>,
    // Cashu payment configuration (BUD-07)
    pub feature_paid_upload: bool,
    pub feature_paid_mirror: bool,
    pub feature_paid_download: bool,
    pub cashu_price_per_mb: u64,
    pub cashu_accepted_mints: Vec<String>,
    pub cashu_wallet_path: PathBuf,
    #[cfg(feature = "cashu")]
    pub cashu_wallet: Option<Arc<RwLock<CdkWallet>>>,
    /// Durable paid retention; consulted by cleanup even when payments are off.
    #[cfg(feature = "cashu")]
    pub paid_store: Option<Arc<crate::services::paid_store::PaidStore>>,
    /// Serializes admission of paid uploads against capacity checks.
    #[cfg(feature = "cashu")]
    pub paid_admission_lock: Arc<Mutex<()>>,
    /// Maximum parallel segment fetches per HLS mirror operation
    pub hls_mirror_concurrency: usize,
}

impl AppState {
    /// Run work that outlives its request but must not outlive this state:
    /// after a reload it would store blobs the new index never learns about.
    pub fn spawn_detached(&self, work: impl std::future::Future<Output = ()> + Send + 'static) {
        let shutdown = self.shutdown.clone();
        tokio::spawn(async move {
            tokio::select! {
                () = shutdown.cancelled() => {}
                () = work => {}
            }
        });
    }

    /// Status of the native S3 backend; `None` when S3 is not configured.
    #[must_use]
    pub fn s3_status(&self) -> Option<crate::services::native_storage::S3Status> {
        self.native_s3.as_ref().map(|s3| s3.status())
    }

    #[must_use]
    pub fn create_blob_descriptor(&self, sha256: &str, metadata: &FileMetadata) -> BlobDescriptor {
        let content_type = metadata
            .mime_type
            .as_deref()
            .unwrap_or(DEFAULT_MIME_TYPE)
            .to_owned();
        let url = build_public_blob_url(&self.public_url, sha256, metadata.extension.as_deref());
        let nip94 = vec![
            vec!["url".to_owned(), url.clone()],
            vec!["m".to_owned(), content_type.clone()],
            vec!["x".to_owned(), sha256.to_owned()],
            vec!["size".to_owned(), metadata.size.to_string()],
        ];

        BlobDescriptor {
            url,
            sha256: sha256.to_owned(),
            size: metadata.size,
            r#type: content_type,
            uploaded: metadata.created_at,
            expiration: self.sunset(sha256, metadata),
            nip94,
        }
    }

    /// The `Sunset` deadline: the cleanup deadline, extended to `paid_until`
    /// while paid coverage outlasts it. No deadline stays no deadline.
    #[must_use]
    pub fn sunset(&self, sha256: &str, metadata: &FileMetadata) -> Option<u64> {
        let sunset = crate::utils::sunset_expiration(metadata, self.max_file_age_secs);
        #[cfg(feature = "cashu")]
        if let Some(paid_until) = self
            .paid_store
            .as_ref()
            .and_then(|store| store.paid_until(sha256))
        {
            return Some(sunset.map_or(paid_until, |at| at.max(paid_until)));
        }
        #[cfg(not(feature = "cashu"))]
        let _ = sha256;
        sunset
    }

    pub async fn get_stats(&self) {
        let index = self.file_index.stats().await;

        // Update Prometheus metrics
        self.metrics.update(
            index.total_bytes,
            index.count,
            self.max_total_files,
            self.max_total_size,
            self.max_file_age_secs / 86_400,
            &self.storage.root,
        );

        // Update feature flag metrics
        self.metrics.update_feature_flags(
            &self.feature_upload_enabled,
            &self.feature_mirror_enabled,
            &self.feature_custom_upstream_origin_enabled,
        );
    }
}

#[derive(Serialize)]
pub struct BlobDescriptor {
    pub url: String,
    pub sha256: String,
    pub size: u64,
    pub r#type: String,
    pub uploaded: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expiration: Option<u64>,
    pub nip94: Vec<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ListQuery {
    pub since: Option<u64>,
    pub until: Option<u64>,
    pub cursor: Option<String>,
    pub limit: Option<usize>,
}

#[derive(Debug, Deserialize)]
pub struct FileRequestQuery {
    /// Legacy server parameter (supports multiple servers)
    #[serde(rename = "server", default)]
    pub servers: Vec<String>,
    /// Single custom origin server
    pub origin: Option<String>,
    /// Servers where the file is stored (multiple xs parameters allowed, Blossom BUD-01)
    #[serde(default)]
    pub xs: Vec<String>,
    /// Author pubkey (Blossom BUD-01)
    #[serde(rename = "as")]
    pub author_pubkey: Option<String>,
}

/// A resumable upload is owned by exactly one authenticated Nostr key.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct ChunkUploadKey {
    pub pubkey: PublicKey,
    pub sha256: String,
}

#[derive(Clone)]
pub struct ChunkUpload {
    pub sha256: String,
    pub owner: PublicKey,
    pub upload_type: String,
    pub upload_length: u64,
    pub chunks: Vec<ChunkInfo>,
    pub created_at: Instant,
    pub expiration: Option<u64>,
}

#[derive(Clone)]
pub struct ChunkInfo {
    pub offset: u64,
    pub length: u64,
    pub chunk_path: PathBuf,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_file_request_query_single_xs() {
        // Test with serde_html_form which is what axum_extra::Query uses
        let query_string = "xs=blossom.primal.net";
        let result: Result<FileRequestQuery, _> = serde_html_form::from_str(query_string);
        assert!(
            result.is_ok(),
            "Single xs parameter should deserialize successfully: {:?}",
            result.as_ref().err()
        );
        let query = result.unwrap();
        assert_eq!(query.xs.len(), 1);
        assert_eq!(query.xs[0], "blossom.primal.net");
    }

    #[test]
    fn test_file_request_query_multiple_xs() {
        let query_string = "xs=blossom.primal.net&xs=video.nostr.build";
        let result: Result<FileRequestQuery, _> = serde_html_form::from_str(query_string);
        assert!(
            result.is_ok(),
            "Multiple xs parameters should deserialize successfully: {:?}",
            result.as_ref().err()
        );
        let query = result.unwrap();
        assert_eq!(query.xs.len(), 2);
        assert_eq!(query.xs[0], "blossom.primal.net");
        assert_eq!(query.xs[1], "video.nostr.build");
    }

    #[test]
    fn test_file_request_query_no_xs() {
        let query_string = "origin=example.com";
        let result: Result<FileRequestQuery, _> = serde_html_form::from_str(query_string);
        assert!(
            result.is_ok(),
            "Query without xs should deserialize successfully"
        );
        let query = result.unwrap();
        assert_eq!(query.xs.len(), 0);
    }

    #[test]
    fn test_file_request_query_combined() {
        let query_string = "xs=blossom.primal.net&xs=video.nostr.build&as=08039bc2786f9f58c94146c6666fac9a7d7ceb40d0798a8f49140763cc715053";
        let result: Result<FileRequestQuery, _> = serde_html_form::from_str(query_string);
        assert!(
            result.is_ok(),
            "Query with multiple xs and as parameters should deserialize successfully: {:?}",
            result.err()
        );
        let query = result.unwrap();
        assert_eq!(query.xs.len(), 2);
        assert_eq!(query.xs[0], "blossom.primal.net");
        assert_eq!(query.xs[1], "video.nostr.build");
        assert_eq!(
            query.author_pubkey,
            Some("08039bc2786f9f58c94146c6666fac9a7d7ceb40d0798a8f49140763cc715053".to_string())
        );
    }

    #[test]
    fn test_upstream_mode_methods() {
        // Test is_redirect
        assert!(!UpstreamMode::Proxy.is_redirect());
        assert!(UpstreamMode::Redirect.is_redirect());
        assert!(UpstreamMode::RedirectAndCache.is_redirect());

        // Test caches_in_background
        assert!(!UpstreamMode::Proxy.caches_in_background());
        assert!(!UpstreamMode::Redirect.caches_in_background());
        assert!(UpstreamMode::RedirectAndCache.caches_in_background());

        // Test as_str
        assert_eq!(UpstreamMode::Proxy.as_str(), "proxy");
        assert_eq!(UpstreamMode::Redirect.as_str(), "redirect");
        assert_eq!(
            UpstreamMode::RedirectAndCache.as_str(),
            "redirect-and-cache"
        );
    }
}
