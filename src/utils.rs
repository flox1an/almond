use mime_guess::from_path;
use std::{
    collections::HashMap,
    path::Path,
    sync::Arc,
    time::{SystemTime, UNIX_EPOCH},
};
use tokio::fs;
use tracing::{error, info, warn};

use crate::error::{AppError, AppResult};
use crate::models::{AppState, BlobOrigin, FileLocation, FileMetadata, StorageLayout};
use crate::services::blob_index::BlobIndex;
use crate::services::{blob_name, file_storage};

/// Create all explicitly managed storage roots.
pub async fn initialize_storage(layout: &StorageLayout) -> AppResult<()> {
    for directory in [
        &layout.root,
        &layout.uploads,
        &layout.upstream_cache,
        &layout.temp,
        &layout.quarantine,
        &layout.reports,
    ] {
        fs::create_dir_all(directory).await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to create storage directory {}: {error}",
                directory.display()
            ))
        })?;
    }
    Ok(())
}

/// Move legacy `<hex>/<hex>/blob` trees into `uploads/` without copying blob
/// bodies. A partially completed earlier migration is resumed entry by entry.
pub async fn migrate_legacy_blobs(layout: &StorageLayout) -> AppResult<()> {
    let mut entries = fs::read_dir(&layout.root).await.map_err(|error| {
        AppError::IoError(format!(
            "Failed to read storage root {}: {error}",
            layout.root.display()
        ))
    })?;
    while let Some(entry) = entries.next_entry().await.map_err(|error| {
        AppError::IoError(format!(
            "Failed to enumerate storage root {}: {error}",
            layout.root.display()
        ))
    })? {
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if name.len() != 1 || !name.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            continue;
        }
        if !entry
            .file_type()
            .await
            .map_err(|error| {
                AppError::IoError(format!(
                    "Failed to inspect legacy entry {}: {error}",
                    entry.path().display()
                ))
            })?
            .is_dir()
        {
            continue;
        }
        merge_legacy_tree(&entry.path(), &layout.uploads.join(name.as_ref())).await?;
    }
    Ok(())
}

async fn merge_legacy_tree(source_root: &Path, destination_root: &Path) -> AppResult<()> {
    let mut directories = vec![(source_root.to_path_buf(), destination_root.to_path_buf())];
    while let Some((source, destination)) = directories.pop() {
        fs::create_dir_all(&destination).await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to create migration destination {}: {error}",
                destination.display()
            ))
        })?;
        let mut entries = fs::read_dir(&source).await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to read migration source {}: {error}",
                source.display()
            ))
        })?;
        while let Some(entry) = entries.next_entry().await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to enumerate migration source {}: {error}",
                source.display()
            ))
        })? {
            let source_path = entry.path();
            let destination_path = destination.join(entry.file_name());
            let file_type = entry.file_type().await.map_err(|error| {
                AppError::IoError(format!(
                    "Failed to inspect migration source {}: {error}",
                    source_path.display()
                ))
            })?;
            if file_type.is_dir() {
                directories.push((source_path, destination_path));
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            if fs::try_exists(&destination_path).await.map_err(|error| {
                AppError::IoError(format!(
                    "Failed to inspect migration destination {}: {error}",
                    destination_path.display()
                ))
            })? {
                let source_size = entry
                    .metadata()
                    .await
                    .map_err(|error| {
                        AppError::IoError(format!(
                            "Failed to inspect migration source {}: {error}",
                            source_path.display()
                        ))
                    })?
                    .len();
                let destination_size = fs::metadata(&destination_path)
                    .await
                    .map_err(|error| {
                        AppError::IoError(format!(
                            "Failed to inspect migration destination {}: {error}",
                            destination_path.display()
                        ))
                    })?
                    .len();
                if source_size != destination_size {
                    return Err(AppError::IoError(format!(
                        "Conflicting legacy migration files: {} and {}",
                        source_path.display(),
                        destination_path.display()
                    )));
                }
                fs::remove_file(&source_path).await.map_err(|error| {
                    AppError::IoError(format!(
                        "Failed to remove migrated duplicate {}: {error}",
                        source_path.display()
                    ))
                })?;
            } else {
                fs::rename(&source_path, &destination_path)
                    .await
                    .map_err(|error| {
                        AppError::IoError(format!(
                            "Failed to migrate {} to {}: {error}",
                            source_path.display(),
                            destination_path.display()
                        ))
                    })?;
            }
        }
    }
    Ok(())
}

/// Reconstruct the index from explicit roots. Upstream cache is scanned first,
/// then uploads overwrite same-hash cache entries deterministically.
pub async fn build_file_index(layout: &StorageLayout, index: &BlobIndex) -> AppResult<()> {
    let mut map = HashMap::new();
    scan_blob_root(&layout.upstream_cache, BlobOrigin::UpstreamCache, &mut map).await?;
    let displaced_cache = scan_blob_root(&layout.uploads, BlobOrigin::Upload, &mut map).await?;
    index.replace(map).await;

    for duplicate in displaced_cache {
        if let FileLocation::Local(path) = duplicate.location {
            if let Err(error) = fs::remove_file(&path).await {
                if error.kind() != std::io::ErrorKind::NotFound {
                    warn!(
                        path = %path.display(),
                        "Uploaded blob won startup collision but failed to remove cache duplicate: {error}"
                    );
                }
            }
        }
    }
    Ok(())
}

async fn scan_blob_root(
    root: &Path,
    origin: BlobOrigin,
    map: &mut HashMap<String, FileMetadata>,
) -> AppResult<Vec<FileMetadata>> {
    let mut displaced = Vec::new();
    let mut directories = vec![root.to_path_buf()];
    while let Some(directory) = directories.pop() {
        let mut entries = fs::read_dir(&directory).await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to scan blob root {}: {error}",
                directory.display()
            ))
        })?;
        while let Some(entry) = entries.next_entry().await.map_err(|error| {
            AppError::IoError(format!(
                "Failed to enumerate blob root {}: {error}",
                directory.display()
            ))
        })? {
            let path = entry.path();
            let file_type = entry.file_type().await.map_err(|error| {
                AppError::IoError(format!(
                    "Failed to inspect blob path {}: {error}",
                    path.display()
                ))
            })?;
            if file_type.is_dir() {
                directories.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }
            let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let Some((sha256, expiration)) = parse_filename_for_hash_and_expiration(&name) else {
                continue;
            };
            let metadata = entry.metadata().await.map_err(|error| {
                AppError::IoError(format!(
                    "Failed to read blob metadata {}: {error}",
                    path.display()
                ))
            })?;
            let modified = metadata.modified().map_err(|error| {
                AppError::IoError(format!(
                    "Failed to read modification time for {}: {error}",
                    path.display()
                ))
            })?;
            let created_at = modified
                .duration_since(UNIX_EPOCH)
                .unwrap_or_default()
                .as_secs();
            let extension = path
                .extension()
                .and_then(|extension| extension.to_str())
                .map(str::to_owned);
            let indexed = FileMetadata {
                location: FileLocation::Local(path.clone()),
                extension,
                mime_type: from_path(&path)
                    .first()
                    .map(|mime| mime.essence_str().to_owned()),
                size: metadata.len(),
                created_at,
                pubkey: None,
                expiration,
                origin,
            };
            if let Some(previous) = map.insert(sha256, indexed) {
                if previous.origin == BlobOrigin::UpstreamCache && origin == BlobOrigin::Upload {
                    displaced.push(previous);
                }
            }
        }
    }
    Ok(displaced)
}

/// Parse `<hash>[_<expiration>][.<extension>]` only when the hash is valid.
fn parse_filename_for_hash_and_expiration(filename: &str) -> Option<(String, Option<u64>)> {
    let parsed = blob_name::parse(filename)?;
    Some((parsed.hash, parsed.expiration))
}

async fn cleanup_empty_dirs(root_dir: &Path) {
    let mut directories = vec![root_dir.to_path_buf()];
    let mut empty_dirs = vec![];
    while let Some(directory) = directories.pop() {
        if let Ok(mut entries) = fs::read_dir(&directory).await {
            let mut has_entries = false;
            while let Ok(Some(entry)) = entries.next_entry().await {
                if entry.path().is_dir() {
                    directories.push(entry.path());
                }
                has_entries = true;
            }
            if !has_entries && directory != root_dir {
                empty_dirs.push(directory);
            }
        }
    }
    for directory in empty_dirs.into_iter().rev() {
        if fs::remove_dir(&directory).await.is_ok() {
            info!(path = %directory.display(), "Removed empty blob directory");
        }
    }
}

pub async fn enforce_storage_limits(state: &AppState) {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    enforce_storage_limits_at(state, now).await;
}

/// Apply expiration and aggregate capacity cleanup at an injected time.
pub async fn enforce_storage_limits_at(state: &AppState, now: u64) {
    file_storage::reconcile_superseded_blobs(state).await;
    let entries = state.file_index.snapshot().await;
    for (sha256, metadata) in entries {
        let reason = expiration_reason(state, &metadata, now);
        #[cfg(feature = "cashu")]
        let reason = reason.or_else(|| {
            state
                .paid_store
                .as_ref()
                .and_then(|store| store.paid_until(&sha256))
                .filter(|until| *until <= now)
                .map(|_| "paid_expiration")
        });
        if let Some(reason) = reason {
            delete_cleanup_candidate(state, &sha256, &metadata, reason).await;
        }
    }

    let remaining = state.file_index.snapshot().await;
    let mut total_size = remaining
        .iter()
        .fold(0u64, |sum, (_, metadata)| sum.saturating_add(metadata.size));
    let mut total_files = remaining.len();

    for (sha256, metadata) in capacity_eviction_order(&remaining) {
        let size_ok = state.max_total_size == 0 || total_size <= state.max_total_size;
        let files_ok = state.max_total_files == 0 || total_files <= state.max_total_files;
        if size_ok && files_ok {
            break;
        }
        if delete_cleanup_candidate(state, &sha256, &metadata, "capacity").await {
            total_size = total_size.saturating_sub(metadata.size);
            total_files = total_files.saturating_sub(1);
        }
    }

    cleanup_empty_dirs(&state.storage.uploads).await;
    cleanup_empty_dirs(&state.storage.upstream_cache).await;
}

fn capacity_eviction_order(
    entries: &[(String, Arc<FileMetadata>)],
) -> Vec<(String, Arc<FileMetadata>)> {
    let mut ordered = Vec::with_capacity(entries.len());
    for origin in [BlobOrigin::UpstreamCache, BlobOrigin::Upload] {
        let mut by_origin = entries
            .iter()
            .filter(|(_, metadata)| metadata.origin == origin)
            .cloned()
            .collect::<Vec<_>>();
        by_origin.sort_by_key(|(_, metadata)| metadata.created_at);
        ordered.extend(by_origin);
    }
    ordered
}

fn expiration_reason(state: &AppState, metadata: &FileMetadata, now: u64) -> Option<&'static str> {
    expiration_reason_for(
        metadata,
        state.max_file_age_secs,
        state.max_upstream_cache_ttl_secs,
        now,
    )
}

/// Earliest deadline at which cleanup deletes this blob under the current
/// policy, with its reason label. Several retention claims (client
/// `X-Expiration`, `ALMOND_UPLOAD_MAX_AGE`) resolve to the earliest one.
/// Limits are in seconds; 0 disables a limit.
fn cleanup_deadline(
    metadata: &FileMetadata,
    max_file_age_secs: u64,
    max_upstream_cache_ttl_secs: u64,
) -> Option<(u64, &'static str)> {
    let age_deadline = |secs: u64| (secs > 0).then(|| metadata.created_at.saturating_add(secs));
    match metadata.origin {
        BlobOrigin::Upload => metadata
            .expiration
            .map(|expiration| (expiration, "expiration"))
            .into_iter()
            .chain(age_deadline(max_file_age_secs).map(|deadline| (deadline, "upload_age")))
            .min_by_key(|(deadline, _)| *deadline),
        BlobOrigin::UpstreamCache => age_deadline(max_upstream_cache_ttl_secs)
            .map(|deadline| (deadline, "upstream_cache_ttl")),
    }
}

fn expiration_reason_for(
    metadata: &FileMetadata,
    max_file_age_secs: u64,
    max_upstream_cache_ttl_secs: u64,
    now: u64,
) -> Option<&'static str> {
    cleanup_deadline(metadata, max_file_age_secs, max_upstream_cache_ttl_secs)
        .filter(|(deadline, _)| now >= *deadline)
        .map(|(_, reason)| reason)
}

/// The deadline announced as `Sunset`: exactly the cleanup deadline of an
/// upload. Upstream-cache copies announce none, because after eviction the
/// same URL is transparently refetched from upstream.
#[must_use]
pub fn sunset_expiration(metadata: &FileMetadata, max_file_age_secs: u64) -> Option<u64> {
    match metadata.origin {
        BlobOrigin::Upload => cleanup_deadline(metadata, max_file_age_secs, 0).map(|(at, _)| at),
        BlobOrigin::UpstreamCache => None,
    }
}

async fn delete_cleanup_candidate(
    state: &AppState,
    sha256: &str,
    metadata: &FileMetadata,
    reason: &str,
) -> bool {
    match file_storage::remove_indexed_blob(
        state,
        sha256,
        file_storage::Removal::Evicted,
        Some(metadata),
    )
    .await
    {
        Ok(true) => {
            info!(
                sha256,
                origin = ?metadata.origin,
                reason,
                path = ?metadata.location,
                "Deleted blob during storage cleanup"
            );
            true
        }
        Ok(false) => false,
        Err(error) => {
            error!(
                sha256,
                origin = ?metadata.origin,
                reason,
                path = ?metadata.location,
                "Failed to delete blob during storage cleanup: {error}"
            );
            false
        }
    }
}

/// Extract the SHA-256 hash from `<hash>` or `<hash>.<extension>`.
///
/// The extension is client-facing decoration. It is deliberately not parsed or
/// used for lookup: BUD-01 only requires it to be optional, while storage is
/// content-addressed by the 64-character hash.
#[must_use]
pub fn get_sha256_hash_from_filename(filename: &str) -> Option<&str> {
    let hash = filename.split_once('.').map_or(filename, |(hash, _)| hash);
    (hash.len() == 64 && hash.bytes().all(|byte| byte.is_ascii_hexdigit())).then_some(hash)
}

pub async fn find_file(index: &BlobIndex, base_name: &str) -> Option<Arc<FileMetadata>> {
    index.get(base_name).await
}

/// Outcome of parsing a `Range` request header.
#[derive(Debug, PartialEq, Eq)]
pub enum RangeSpec {
    /// Inclusive byte range to serve as `206 Partial Content`.
    Satisfiable { start: u64, end: u64 },
    /// Well-formed range that lies entirely outside the resource -> `416`.
    Unsatisfiable,
    /// Nothing usable: malformed, or a multi-range request we do not build a
    /// `multipart/byteranges` body for. RFC 9110 §14.2 permits ignoring the
    /// header and serving the full `200` representation.
    Ignore,
}

/// Parse a single-range `Range: bytes=...` header.
///
/// Handles all three RFC 9110 §14.1.1 forms: `bytes=START-END`,
/// `bytes=START-` (open ended) and `bytes=-SUFFIX` (final N bytes). The suffix
/// form matters in practice: MP4 players probe the trailing `moov` atom with
/// it, and treating it as unparseable means shipping the entire blob instead.
#[must_use]
pub fn parse_range_header(header_value: &str, total_size: u64) -> RangeSpec {
    let Some(spec) = header_value.trim().strip_prefix("bytes=") else {
        return RangeSpec::Ignore;
    };
    let spec = spec.trim();

    if spec.contains(',') {
        return RangeSpec::Ignore;
    }

    let Some((first, last)) = spec.split_once('-') else {
        return RangeSpec::Ignore;
    };
    let (first, last) = (first.trim(), last.trim());

    // A zero-length resource cannot satisfy any range.
    if total_size == 0 {
        return RangeSpec::Unsatisfiable;
    }

    let (start, end) = if first.is_empty() {
        // Suffix form: `bytes=-N` selects the final N bytes.
        let Ok(suffix) = last.parse::<u64>() else {
            return RangeSpec::Ignore;
        };
        if suffix == 0 {
            return RangeSpec::Unsatisfiable;
        }
        (total_size.saturating_sub(suffix), total_size - 1)
    } else {
        let Ok(start) = first.parse::<u64>() else {
            return RangeSpec::Ignore;
        };
        if start >= total_size {
            return RangeSpec::Unsatisfiable;
        }
        let end = if last.is_empty() {
            total_size - 1
        } else {
            match last.parse::<u64>() {
                // An end past EOF is clamped, not rejected (RFC 9110 §14.1.1).
                Ok(end) => end.min(total_size - 1),
                Err(_) => return RangeSpec::Ignore,
            }
        };
        if start > end {
            return RangeSpec::Unsatisfiable;
        }
        (start, end)
    };

    RangeSpec::Satisfiable { start, end }
}

/// Clean up abandoned chunked uploads and their associated files
pub async fn cleanup_abandoned_chunks(state: &AppState) {
    let timeout_duration = state.chunk_cleanup_timeout;

    // Remove abandoned uploads and clean up their files
    for chunk_upload in state
        .chunk_sessions
        .evict_older_than(timeout_duration)
        .await
    {
        let chunk_count = chunk_upload.chunks.len();
        info!(
            "Cleaning up abandoned chunked upload: {} ({} chunks)",
            chunk_upload.sha256, chunk_count
        );
        // Clean up all chunk files for this upload
        for chunk in chunk_upload.chunks {
            if let Err(e) = fs::remove_file(&chunk.chunk_path).await {
                warn!(
                    "Failed to clean up chunk file {}: {}",
                    chunk.chunk_path.display(),
                    e
                );
            }
        }
        info!(
            "🗑 Cleaned up {} chunk files for abandoned upload: {}",
            chunk_count, chunk_upload.sha256
        );
    }

    // Also clean up orphaned chunk files in the temp/chunks directory
    cleanup_orphaned_chunk_files(state).await;
}

/// Clean up orphaned chunk files that don't belong to any active upload
async fn cleanup_orphaned_chunk_files(state: &AppState) {
    let chunks_dir = state.storage.temp.join("chunks");

    if !chunks_dir.exists() {
        return;
    }

    let timeout_duration = state.chunk_cleanup_timeout;
    let cutoff_time = SystemTime::now() - timeout_duration;

    let mut entries = match fs::read_dir(&chunks_dir).await {
        Ok(entries) => entries,
        Err(e) => {
            error!("❌ Failed to read chunks directory: {}", e);
            return;
        }
    };

    let mut cleaned_count = 0;
    while let Ok(Some(entry)) = entries.next_entry().await {
        let path = entry.path();
        if path.is_file() {
            // Check if the file is older than the timeout
            if let Ok(metadata) = entry.metadata().await {
                if let Ok(modified) = metadata.modified() {
                    if modified < cutoff_time {
                        if let Err(e) = fs::remove_file(&path).await {
                            warn!(
                                "❌ Failed to clean up orphaned chunk file {}: {}",
                                path.display(),
                                e
                            );
                        } else {
                            cleaned_count += 1;
                        }
                    }
                }
            }
        }
    }

    if cleaned_count > 0 {
        info!("Cleaned up {} orphaned chunk files", cleaned_count);
    }
}

/// Clean up expired failed upstream lookups (older than 1 hour)
pub async fn cleanup_expired_failed_lookups(state: &AppState) {
    let mut failed_lookups = state.failed_upstream_lookups.write().await;
    let initial_count = failed_lookups.len();

    failed_lookups
        .retain(|_, timestamp| timestamp.elapsed() < std::time::Duration::from_secs(3600));

    let cleaned_count = initial_count - failed_lookups.len();
    if cleaned_count > 0 {
        info!(
            "Cleaned up {} expired failed upstream lookups",
            cleaned_count
        );
    }
}

/// Clean up expired blossom server list cache entries
pub async fn cleanup_expired_blossom_server_lists(state: &AppState) {
    let cache_ttl_duration = state.blossom_server_list_cache_ttl;

    let mut cache = state.blossom_server_lists.write().await;
    let initial_count = cache.len();

    cache.retain(|_, (_, cached_at)| cached_at.elapsed() < cache_ttl_duration);

    let cleaned_count = initial_count - cache.len();
    if cleaned_count > 0 {
        info!(
            "Cleaned up {} expired blossom server list cache entries",
            cleaned_count
        );
    }
}

#[cfg(test)]
mod range_tests {
    use super::{parse_range_header as parse, RangeSpec};

    fn sat(start: u64, end: u64) -> RangeSpec {
        RangeSpec::Satisfiable { start, end }
    }

    #[test]
    fn parses_closed_range() {
        assert_eq!(parse("bytes=0-99", 1000), sat(0, 99));
        assert_eq!(parse("bytes=500-999", 1000), sat(500, 999));
    }

    #[test]
    fn parses_open_ended_range() {
        assert_eq!(parse("bytes=500-", 1000), sat(500, 999));
        assert_eq!(parse("bytes=0-", 1), sat(0, 0));
    }

    /// Regression: the suffix form used to fail to parse and silently fall back
    /// to a full-body 200 response.
    #[test]
    fn parses_suffix_range() {
        assert_eq!(parse("bytes=-500", 1000), sat(500, 999));
        // A suffix longer than the resource clamps to the whole resource.
        assert_eq!(parse("bytes=-5000", 1000), sat(0, 999));
    }

    #[test]
    fn clamps_end_past_eof() {
        assert_eq!(parse("bytes=900-5000", 1000), sat(900, 999));
    }

    #[test]
    fn rejects_ranges_outside_resource() {
        assert_eq!(parse("bytes=1000-1100", 1000), RangeSpec::Unsatisfiable);
        assert_eq!(parse("bytes=-0", 1000), RangeSpec::Unsatisfiable);
        assert_eq!(parse("bytes=0-0", 0), RangeSpec::Unsatisfiable);
    }

    #[test]
    fn ignores_unusable_headers() {
        assert_eq!(parse("items=0-99", 1000), RangeSpec::Ignore);
        assert_eq!(parse("bytes=abc-def", 1000), RangeSpec::Ignore);
        assert_eq!(parse("bytes=0-9,20-29", 1000), RangeSpec::Ignore);
        assert_eq!(parse("bytes=", 1000), RangeSpec::Ignore);
    }

    #[test]
    fn inverted_range_is_unsatisfiable() {
        assert_eq!(parse("bytes=800-100", 1000), RangeSpec::Unsatisfiable);
    }
}

#[cfg(test)]
mod blob_filename_tests {
    use super::get_sha256_hash_from_filename;

    const HASH: &str = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    #[test]
    fn extension_is_decorative_for_blob_lookup() {
        assert_eq!(get_sha256_hash_from_filename(HASH), Some(HASH));
        assert_eq!(
            get_sha256_hash_from_filename(&format!("{HASH}.tar.gz")),
            Some(HASH)
        );
    }

    #[test]
    fn malformed_hash_is_not_a_blob() {
        assert!(get_sha256_hash_from_filename(&"z".repeat(64)).is_none());
        assert!(get_sha256_hash_from_filename("favicon.ico").is_none());
    }
}

#[cfg(test)]
mod storage_tests {
    use super::{
        build_file_index, capacity_eviction_order, expiration_reason_for, initialize_storage,
        migrate_legacy_blobs, sunset_expiration,
    };
    use crate::models::{BlobOrigin, FileLocation, FileMetadata, StorageLayout};
    use crate::services::blob_index::BlobIndex;
    use std::sync::Arc;
    use std::time::{Duration, SystemTime};

    fn hash(character: char) -> String {
        character.to_string().repeat(64)
    }

    fn metadata(origin: BlobOrigin, created_at: u64, expiration: Option<u64>) -> FileMetadata {
        FileMetadata {
            location: FileLocation::Local(std::path::PathBuf::from("/tmp/blob")),
            extension: None,
            mime_type: None,
            size: 1,
            created_at,
            pubkey: None,
            expiration,
            origin,
        }
    }

    async fn write_blob(root: &std::path::Path, sha256: &str, body: &[u8]) {
        let path = root.join(&sha256[..1]).join(&sha256[1..2]).join(sha256);
        tokio::fs::create_dir_all(path.parent().unwrap())
            .await
            .unwrap();
        tokio::fs::write(path, body).await.unwrap();
    }

    #[test]
    fn expiration_policies_remain_origin_specific() {
        let day = 86_400;
        let now = day;
        let upload = metadata(BlobOrigin::Upload, 0, None);
        let cache = metadata(BlobOrigin::UpstreamCache, 0, None);

        assert_eq!(expiration_reason_for(&upload, 0, day, now), None);
        assert_eq!(
            expiration_reason_for(&cache, 0, day, now),
            Some("upstream_cache_ttl")
        );
        assert_eq!(
            expiration_reason_for(&upload, day, 0, now),
            Some("upload_age")
        );
        assert_eq!(
            expiration_reason_for(&metadata(BlobOrigin::Upload, now, Some(now)), day, day, now,),
            Some("expiration")
        );
    }

    #[test]
    fn sunset_is_the_cleanup_deadline_under_current_policy() {
        let day = 86_400;
        // Persisted deadline of 10 days, but the operator lowered the age limit.
        let upload = metadata(BlobOrigin::Upload, 0, Some(10 * day));
        assert_eq!(sunset_expiration(&upload, 0), Some(10 * day));
        let sunset = sunset_expiration(&upload, 3 * day).unwrap();
        assert_eq!(sunset, 3 * day);
        assert_eq!(expiration_reason_for(&upload, 3 * day, 0, sunset - 1), None);
        assert_eq!(
            expiration_reason_for(&upload, 3 * day, 0, sunset),
            Some("upload_age")
        );

        assert_eq!(
            sunset_expiration(&metadata(BlobOrigin::Upload, 0, None), 0),
            None
        );
        // Cache copies are refetched from upstream after eviction.
        let cache = metadata(BlobOrigin::UpstreamCache, 0, None);
        assert_eq!(sunset_expiration(&cache, 3 * day), None);
    }

    #[test]
    fn capacity_eviction_prefers_oldest_cache_entries() {
        let entries = vec![
            (
                "upload-old".to_string(),
                Arc::new(metadata(BlobOrigin::Upload, 1, None)),
            ),
            (
                "cache-new".to_string(),
                Arc::new(metadata(BlobOrigin::UpstreamCache, 3, None)),
            ),
            (
                "cache-old".to_string(),
                Arc::new(metadata(BlobOrigin::UpstreamCache, 2, None)),
            ),
            (
                "upload-new".to_string(),
                Arc::new(metadata(BlobOrigin::Upload, 4, None)),
            ),
        ];
        let ordered = capacity_eviction_order(&entries)
            .into_iter()
            .map(|(sha256, _)| sha256)
            .collect::<Vec<_>>();
        assert_eq!(
            ordered,
            vec!["cache-old", "cache-new", "upload-old", "upload-new"]
        );
    }

    #[tokio::test]
    async fn migration_and_reconstruction_preserve_origin_precedence() {
        let root = std::env::temp_dir().join(format!("almond-storage-{}", uuid::Uuid::new_v4()));
        let layout = StorageLayout::new(root.clone());
        initialize_storage(&layout).await.unwrap();

        let duplicate = hash('a');
        let cache_only = hash('b');
        write_blob(&root, &duplicate, b"legacy-upload").await;
        write_blob(&layout.upstream_cache, &duplicate, b"cache-duplicate").await;
        let legacy_path = root
            .join(&duplicate[..1])
            .join(&duplicate[1..2])
            .join(&duplicate);
        std::fs::File::open(legacy_path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(123)),
            )
            .unwrap();
        write_blob(&layout.upstream_cache, &cache_only, b"cache-only").await;
        tokio::fs::write(layout.temp.join(&duplicate), b"ignored")
            .await
            .unwrap();
        tokio::fs::write(layout.quarantine.join(&duplicate), b"ignored")
            .await
            .unwrap();

        migrate_legacy_blobs(&layout).await.unwrap();
        let index = BlobIndex::new();
        build_file_index(&layout, &index).await.unwrap();

        let uploaded = index.get(&duplicate).await.unwrap();
        assert_eq!(uploaded.origin, BlobOrigin::Upload);
        assert!(matches!(
            &uploaded.location,
            FileLocation::Local(path) if path.starts_with(&layout.uploads)
        ));
        assert!(!layout
            .upstream_cache
            .join("a")
            .join("a")
            .join(&duplicate)
            .exists());

        let cached = index.get(&cache_only).await.unwrap();
        assert_eq!(cached.origin, BlobOrigin::UpstreamCache);
        assert_eq!(index.stats().await.count, 2);
        assert_eq!(uploaded.created_at, 123);

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    async fn state_in(root: &std::path::Path) -> crate::models::AppState {
        let mut cfg = crate::config::Config::defaults();
        cfg.storage_path = root.to_path_buf();
        crate::build_state(&cfg).await.unwrap()
    }

    fn temp_root(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("almond-{tag}-{}", uuid::Uuid::new_v4()))
    }

    fn set_mtime(path: &std::path::Path, secs: u64) {
        std::fs::File::options()
            .write(true)
            .open(path)
            .unwrap()
            .set_times(
                std::fs::FileTimes::new()
                    .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(secs)),
            )
            .unwrap();
    }

    fn blob_path(layout: &StorageLayout, hash: &str) -> std::path::PathBuf {
        layout.uploads.join(&hash[..1]).join(&hash[1..2]).join(hash)
    }

    /// Writes `hash` into uploads, indexes it, and returns where it lives.
    async fn stored_upload(
        state: &crate::models::AppState,
        hash: &str,
        body: &[u8],
        mtime: u64,
    ) -> std::path::PathBuf {
        write_blob(&state.storage.uploads, hash, body).await;
        let path = blob_path(&state.storage, hash);
        set_mtime(&path, mtime);
        path
    }

    #[tokio::test]
    async fn capacity_cleanup_evicts_oldest_first_until_both_limits_hold() {
        let root = temp_root("capacity");
        let mut state = state_in(&root).await;
        let hashes = [hash('1'), hash('2'), hash('3'), hash('4')];
        for (i, h) in hashes.iter().enumerate() {
            stored_upload(&state, h, &[b'x'; 10], 100 + i as u64).await;
        }
        build_file_index(&state.storage, &state.file_index)
            .await
            .unwrap();
        let now = 1_000_000;

        // Size limit only: 40 bytes stored, 25 allowed -> the two oldest go.
        state.max_total_size = 25;
        super::enforce_storage_limits_at(&state, now).await;
        assert!(!state.file_index.contains(&hashes[0]).await);
        assert!(!state.file_index.contains(&hashes[1]).await);
        assert!(state.file_index.contains(&hashes[2]).await);
        assert!(state.file_index.contains(&hashes[3]).await);
        assert!(
            !blob_path(&state.storage, &hashes[0]).exists(),
            "bytes are removed too"
        );

        // File-count limit: one more must go even though the size limit is met.
        state.max_total_files = 1;
        super::enforce_storage_limits_at(&state, now).await;
        assert!(!state.file_index.contains(&hashes[2]).await);
        assert!(state.file_index.contains(&hashes[3]).await);

        // Limits of 0 mean "unlimited": nothing further is evicted.
        state.max_total_files = 0;
        state.max_total_size = 0;
        super::enforce_storage_limits_at(&state, now).await;
        assert_eq!(state.file_index.stats().await.count, 1);

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn capacity_cleanup_sacrifices_upstream_cache_before_uploads() {
        let root = temp_root("capacity-origin");
        let mut state = state_in(&root).await;
        let (upload, cached) = (hash('a'), hash('b'));
        // The upload is OLDER, yet the cache copy must still be evicted first.
        stored_upload(&state, &upload, b"upload", 10).await;
        write_blob(&state.storage.upstream_cache, &cached, b"cache!").await;
        set_mtime(
            &state
                .storage
                .upstream_cache
                .join("b")
                .join("b")
                .join(&cached),
            500,
        );
        build_file_index(&state.storage, &state.file_index)
            .await
            .unwrap();

        state.max_total_files = 1;
        super::enforce_storage_limits_at(&state, 1_000_000).await;

        assert!(state.file_index.contains(&upload).await);
        assert!(!state.file_index.contains(&cached).await);

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn expired_blobs_are_deleted_and_emptied_shard_directories_are_pruned() {
        let root = temp_root("expiry");
        let state = state_in(&root).await;
        let (expired, live) = (hash('e'), hash('f'));
        let now = 5_000;
        // The expiry is part of the stored file name.
        write_blob(
            &state.storage.uploads,
            &format!("{expired}_{}", now - 1),
            b"old",
        )
        .await;
        write_blob(
            &state.storage.uploads,
            &format!("{live}_{}", now + 1),
            b"new",
        )
        .await;
        build_file_index(&state.storage, &state.file_index)
            .await
            .unwrap();
        assert_eq!(state.file_index.stats().await.count, 2);

        super::enforce_storage_limits_at(&state, now).await;

        assert!(!state.file_index.contains(&expired).await);
        assert!(state.file_index.contains(&live).await);
        assert!(
            !state.storage.uploads.join("e").join("e").exists(),
            "emptied leaf shard directory removed"
        );
        // A parent only becomes empty once its leaf is gone, so it follows on the next pass.
        super::enforce_storage_limits_at(&state, now).await;
        assert!(
            !state.storage.uploads.join("e").exists(),
            "emptied parent shard directory removed"
        );
        assert!(
            state.storage.uploads.join("f").exists(),
            "occupied shard directory kept"
        );
        assert!(
            state.storage.uploads.exists(),
            "the root itself is never removed"
        );

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn migration_refuses_conflicting_duplicates_and_drops_identical_ones() {
        let root = temp_root("migrate-conflict");
        let layout = StorageLayout::new(root.clone());
        initialize_storage(&layout).await.unwrap();
        let (same, different) = (hash('a'), hash('b'));

        // Legacy layout: <root>/<h0>/<h1>/<hash>. A previous run already moved
        // both files to uploads/, with the same size for one and a different size for the other.
        for h in [&same, &different] {
            let legacy = root.join(&h[..1]).join(&h[1..2]);
            tokio::fs::create_dir_all(&legacy).await.unwrap();
            tokio::fs::write(legacy.join(h), b"1234").await.unwrap();
        }
        write_blob(&layout.uploads, &same, b"abcd").await;
        write_blob(&layout.uploads, &different, b"longer").await;

        let error = migrate_legacy_blobs(&layout).await.unwrap_err();
        assert!(
            matches!(&error, crate::error::AppError::IoError(m) if m.contains("Conflicting legacy migration files")),
            "{error}"
        );
        // Nothing is overwritten when sizes disagree.
        assert_eq!(
            tokio::fs::read(blob_path(&layout, &different))
                .await
                .unwrap(),
            b"longer"
        );

        // Without the conflict the resumed migration is idempotent and removes the duplicate source.
        tokio::fs::remove_file(
            root.join(&different[..1])
                .join(&different[1..2])
                .join(&different),
        )
        .await
        .unwrap();
        migrate_legacy_blobs(&layout).await.unwrap();
        assert!(!root.join(&same[..1]).join(&same[1..2]).join(&same).exists());
        assert_eq!(
            tokio::fs::read(blob_path(&layout, &same)).await.unwrap(),
            b"abcd"
        );

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn migration_ignores_everything_that_is_not_a_single_hex_shard_directory() {
        let root = temp_root("migrate-ignore");
        let layout = StorageLayout::new(root.clone());
        initialize_storage(&layout).await.unwrap();
        // A file named like a shard, a non-hex directory and a two-character one.
        tokio::fs::write(root.join("a_file"), b"x").await.unwrap();
        tokio::fs::write(root.join("c"), b"file named like a shard")
            .await
            .unwrap();
        for dir in ["z", "ab"] {
            tokio::fs::create_dir_all(root.join(dir).join("x"))
                .await
                .unwrap();
            tokio::fs::write(root.join(dir).join("x").join(hash('a')), b"keep")
                .await
                .unwrap();
        }

        migrate_legacy_blobs(&layout).await.unwrap();

        assert!(root.join("z").join("x").join(hash('a')).exists());
        assert!(root.join("ab").join("x").join(hash('a')).exists());
        assert!(root.join("c").is_file());
        assert_eq!(std::fs::read_dir(&layout.uploads).unwrap().count(), 0);

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn the_index_scan_skips_files_whose_names_are_not_blob_names() {
        let root = temp_root("scan");
        let layout = StorageLayout::new(root.clone());
        initialize_storage(&layout).await.unwrap();
        let good = hash('c');
        write_blob(&layout.uploads, &format!("{good}.mp4"), b"video").await;
        write_blob(&layout.uploads, "not-a-hash", b"junk").await;
        write_blob(
            &layout.uploads,
            &format!("{}_notanumber", hash('d')),
            b"junk",
        )
        .await;

        let index = BlobIndex::new();
        build_file_index(&layout, &index).await.unwrap();

        assert_eq!(index.stats().await.count, 1);
        let entry = index.get(&good).await.unwrap();
        assert_eq!(entry.extension.as_deref(), Some("mp4"));
        assert_eq!(entry.size, 5);
        assert_eq!(entry.mime_type.as_deref(), Some("video/mp4"));

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn abandoned_chunk_uploads_lose_their_files_and_fresh_ones_survive() {
        use crate::models::{ChunkInfo, ChunkUploadKey};
        use crate::services::chunk_sessions::{Commit, Reservation, SessionParams};

        let root = temp_root("chunks");
        let mut state = state_in(&root).await;
        state.chunk_cleanup_timeout = Duration::ZERO;
        let owner = nostr_sdk::prelude::Keys::generate().public_key();
        let sha256 = hash('9');
        let chunk_path = root.join("chunk-0");
        tokio::fs::write(&chunk_path, b"data").await.unwrap();

        let key = ChunkUploadKey {
            pubkey: owner,
            sha256: sha256.clone(),
        };
        let Reservation::Granted(ticket) = state.chunk_sessions.reserve(&key).await else {
            panic!("reservation must be granted");
        };
        let params = SessionParams {
            sha256: sha256.clone(),
            owner,
            upload_type: "media".into(),
            upload_length: 100,
            expiration: None,
        };
        let chunk = ChunkInfo {
            offset: 0,
            length: 4,
            chunk_path: chunk_path.clone(),
        };
        assert!(matches!(
            state.chunk_sessions.commit(ticket, &params, chunk).await,
            Commit::Incomplete
        ));

        super::cleanup_abandoned_chunks(&state).await;

        assert!(
            !chunk_path.exists(),
            "chunk bytes of an evicted session are deleted"
        );
        // The session is gone, so evicting again finds nothing.
        assert!(state
            .chunk_sessions
            .evict_older_than(Duration::ZERO)
            .await
            .is_empty());

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn orphaned_chunk_files_are_removed_only_after_the_timeout() {
        let root = temp_root("orphans");
        let mut state = state_in(&root).await;
        let chunks = state.storage.temp.join("chunks");
        tokio::fs::create_dir_all(&chunks).await.unwrap();
        let (old, fresh) = (chunks.join("old"), chunks.join("fresh"));
        tokio::fs::write(&old, b"x").await.unwrap();
        tokio::fs::write(&fresh, b"x").await.unwrap();
        set_mtime(&old, 1);

        state.chunk_cleanup_timeout = Duration::from_secs(3600);
        super::cleanup_abandoned_chunks(&state).await;

        assert!(!old.exists(), "stale orphan removed");
        assert!(fresh.exists(), "a file inside the timeout window is kept");

        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[tokio::test]
    async fn only_expired_failed_lookups_and_server_list_entries_are_dropped() {
        let root = temp_root("caches");
        let mut state = state_in(&root).await;
        state.blossom_server_list_cache_ttl = Duration::from_secs(60);
        let now = std::time::Instant::now();
        let long_ago = now.checked_sub(Duration::from_secs(7_200)).unwrap();

        {
            let mut failed = state.failed_upstream_lookups.write().await;
            failed.insert("stale".into(), long_ago);
            failed.insert("recent".into(), now);
        }
        super::cleanup_expired_failed_lookups(&state).await;
        {
            let failed = state.failed_upstream_lookups.read().await;
            assert_eq!(failed.keys().collect::<Vec<_>>(), ["recent"]);
        }

        let (old_owner, new_owner) = (
            nostr_sdk::prelude::Keys::generate().public_key(),
            nostr_sdk::prelude::Keys::generate().public_key(),
        );
        {
            let mut lists = state.blossom_server_lists.write().await;
            lists.insert(old_owner, (vec!["https://old".into()], long_ago));
            lists.insert(new_owner, (vec!["https://new".into()], now));
        }
        super::cleanup_expired_blossom_server_lists(&state).await;
        let lists = state.blossom_server_lists.read().await;
        assert_eq!(lists.keys().copied().collect::<Vec<_>>(), [new_owner]);

        drop(lists);
        tokio::fs::remove_dir_all(root).await.unwrap();
    }

    #[test]
    fn blob_hashes_are_taken_from_names_with_an_optional_extension() {
        let h = hash('a');
        assert_eq!(super::get_sha256_hash_from_filename(&h), Some(h.as_str()));
        assert_eq!(
            super::get_sha256_hash_from_filename(&format!("{h}.mp4")),
            Some(h.as_str())
        );
        assert_eq!(
            super::get_sha256_hash_from_filename(&format!("{h}.tar.gz")),
            Some(h.as_str())
        );
        assert_eq!(super::get_sha256_hash_from_filename(&"a".repeat(63)), None);
        assert_eq!(super::get_sha256_hash_from_filename(&"a".repeat(65)), None);
        assert_eq!(super::get_sha256_hash_from_filename(&"g".repeat(64)), None);
        assert_eq!(super::get_sha256_hash_from_filename(""), None);
    }

    #[cfg(feature = "cashu")]
    #[tokio::test]
    async fn paid_blobs_survive_expiration_and_capacity_cleanup() {
        use crate::services::paid_store::PaidStore;

        let root = std::env::temp_dir().join(format!("almond-paid-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::config::Config::defaults();
        cfg.storage_path = root.clone();
        cfg.cashu_wallet_path = root.join("wallet.db");
        let mut state = crate::build_state(&cfg).await.unwrap();
        let now = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let (paid_old, paid_expired, unpaid) = (hash('a'), hash('c'), hash('b'));
        write_blob(&state.storage.uploads, &paid_old, b"paid-old").await;
        write_blob(
            &state.storage.uploads,
            &format!("{paid_expired}_{}", now - 1),
            b"paid-expired",
        )
        .await;
        write_blob(&state.storage.uploads, &unpaid, b"unpaid").await;
        for (name, mtime) in [
            (paid_old.clone(), 100),
            (format!("{paid_expired}_{}", now - 1), 200),
        ] {
            std::fs::File::options()
                .write(true)
                .open(
                    state
                        .storage
                        .uploads
                        .join(&name[..1])
                        .join(&name[1..2])
                        .join(&name),
                )
                .unwrap()
                .set_times(
                    std::fs::FileTimes::new()
                        .set_modified(SystemTime::UNIX_EPOCH + Duration::from_secs(mtime)),
                )
                .unwrap();
        }
        build_file_index(&state.storage, &state.file_index)
            .await
            .unwrap();
        assert_eq!(state.file_index.stats().await.count, 3);

        let store = PaidStore::open(&root.join("wallet.db")).await.unwrap();
        store.extend(&paid_old, now + 3_600, now).await.unwrap();
        store.extend(&paid_expired, now + 3_600, now).await.unwrap();
        state.paid_store = Some(store);
        state.max_total_files = 2;

        super::enforce_storage_limits_at(&state, now).await;

        assert!(
            state.file_index.contains(&paid_old).await,
            "capacity skips paid"
        );
        assert!(
            state.file_index.contains(&paid_expired).await,
            "expiration waits for paid_until"
        );
        assert!(
            !state.file_index.contains(&unpaid).await,
            "unpaid evicted as before"
        );
        let metadata = state.file_index.get(&paid_expired).await.unwrap();
        assert_eq!(state.sunset(&paid_expired, &metadata), Some(now + 3_600));

        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}
