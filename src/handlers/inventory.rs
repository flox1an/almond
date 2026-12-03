use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::models::{AppState, CachedInventory, INVENTORY_MAX_AGE_SECS};
use crate::services::inventory;

const CACHE_CONTROL: &str = "public, max-age=60, no-transform";

/// `GET /inventory` - BUD-14 Bloom filter (`BLMF` v1) of publicly retrievable
/// blob hashes. See `docs/blossom/inventory.md`.
pub async fn get_inventory(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let now = u64::try_from(Utc::now().timestamp()).unwrap_or(0);
    let is_fresh = |c: &CachedInventory, generation: u64| {
        c.generation == generation && now.saturating_sub(c.snapshot_at) < INVENTORY_MAX_AGE_SECS
    };

    let generation = state.file_index.generation().await;
    if let Some(cached) = state.inventory_cache.read().await.as_ref() {
        if is_fresh(cached, generation) {
            return inventory_response(&headers, cached);
        }
    }

    // One builder at a time; concurrent misses reuse its output.
    let mut cache = state.inventory_cache.write().await;
    let generation = state.file_index.generation().await;
    if let Some(cached) = cache.as_ref() {
        if is_fresh(cached, generation) {
            return inventory_response(&headers, cached);
        }
    }
    let (hashes, generation) = state.file_index.inventory_hashes(now).await;
    let body = inventory::build(&hashes, now);
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(&body)[..16]));
    let rendered = CachedInventory {
        generation,
        snapshot_at: now,
        body: Bytes::from(body),
        etag,
    };
    let response = inventory_response(&headers, &rendered);
    *cache = Some(rendered);
    response
}

fn inventory_response(
    headers: &HeaderMap,
    cached: &CachedInventory,
) -> Result<Response, StatusCode> {
    let matched = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || candidate == cached.etag
            })
        });
    let builder = Response::builder()
        .header(header::ETAG, &cached.etag)
        .header(header::CACHE_CONTROL, CACHE_CONTROL);
    if matched {
        return builder
            .status(StatusCode::NOT_MODIFIED)
            .body(axum::body::Body::empty())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
    }
    builder
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .body(axum::body::Body::from(cached.body.clone()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BlobOrigin, FileLocation, FileMetadata};
    use axum::body::to_bytes;
    use std::path::PathBuf;

    const A: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";
    const ABSENT: &str = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";

    fn meta(expiration: Option<u64>) -> FileMetadata {
        FileMetadata {
            location: FileLocation::Local(PathBuf::from("/tmp/dummy")),
            extension: None,
            mime_type: None,
            size: 10,
            created_at: 1,
            pubkey: None,
            expiration,
            origin: BlobOrigin::Upload,
        }
    }

    fn digest(hex_hash: &str) -> [u8; 32] {
        hex::decode(hex_hash).unwrap().try_into().unwrap()
    }

    #[tokio::test]
    async fn serves_valid_inventory_excluding_expired_and_revalidates() {
        let dir = std::env::temp_dir().join(format!("almond-inv-test-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::config::Config::defaults();
        cfg.storage_path = dir.clone();
        let state = crate::build_state(&cfg).await.unwrap();

        // Empty inventory is a valid 200, not an error.
        let resp = get_inventory(State(state.clone()), HeaderMap::new())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.len(), 33);

        state.file_index.insert(A.into(), meta(None)).await;
        state.file_index.insert(ABSENT.into(), meta(Some(1))).await; // expired
        let resp = get_inventory(State(state.clone()), HeaderMap::new())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CACHE_CONTROL).unwrap(),
            CACHE_CONTROL
        );
        let etag = resp.headers().get(header::ETAG).unwrap().clone();
        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        assert!(inventory::contains(&body, &digest(A)).unwrap());
        assert!(!inventory::contains(&body, &digest(ABSENT)).unwrap());

        let mut req = HeaderMap::new();
        req.insert(header::IF_NONE_MATCH, etag);
        let resp = get_inventory(State(state), req).await.unwrap();
        assert_eq!(resp.status(), StatusCode::NOT_MODIFIED);
        assert!(resp.headers().contains_key(header::ETAG));
        assert!(resp.headers().contains_key(header::CACHE_CONTROL));
        let _ = std::fs::remove_dir_all(dir);
    }
}
