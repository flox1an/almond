use axum::{
    extract::State,
    http::{header, HeaderMap, StatusCode},
    response::Response,
};
use bytes::Bytes;
use chrono::Utc;
use sha2::{Digest, Sha256};

use crate::models::{AppState, CachedFilter};
use crate::services::binary_fuse::BinaryFuseFilter;

/// `GET /filter` - Blossom 16-bit Binary Fuse Filter endpoint (`BFF\0` v1).
///
/// Serves a 16-bit Binary Fuse Filter as `application/octet-stream` according to
/// `docs/blossom/filter-spec.md`.
pub async fn get_filter(
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, StatusCode> {
    let generation = state.file_index.generation().await;
    if let Some(cached) = state.filter_cache.read().await.as_ref() {
        if cached.generation == generation {
            return filter_response(&headers, cached);
        }
    }

    // Hold this small state lock only while one builder renders a cache miss.
    // Concurrent identical misses wait and reuse its output instead of each
    // allocating a complete filter.
    let mut cache = state.filter_cache.write().await;
    if let Some(cached) = cache.as_ref() {
        if cached.generation == generation {
            return filter_response(&headers, cached);
        }
    }
    let rendered = render_filter(&state)
        .await
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    let response = filter_response(&headers, &rendered);
    *cache = Some(rendered);
    response
}

/// Build the `/filter` `BFF\0` v1 wire payload for the current index contents.
///
/// Walks every hash and allocates proportionally to the index, so callers must
/// go through the generation-keyed cache rather than calling this per request.
async fn render_filter(state: &AppState) -> Result<CachedFilter, String> {
    let (keys, generation) = state.file_index.hash_keys().await;
    let filter = BinaryFuseFilter::build_from_hex_hashes(&keys).map_err(|e| e.to_string())?;
    let body = filter.to_bytes().map_err(|e| e.to_string())?;
    let etag = format!("\"{}\"", hex::encode(&Sha256::digest(&body)[..16]));
    let last_modified = Utc::now().format("%a, %d %b %Y %H:%M:%S GMT").to_string();

    Ok(CachedFilter {
        generation,
        body: Bytes::from(body),
        etag,
        last_modified,
    })
}

fn filter_response(headers: &HeaderMap, cached: &CachedFilter) -> Result<Response, StatusCode> {
    let matched = headers
        .get(header::IF_NONE_MATCH)
        .and_then(|value| value.to_str().ok())
        .is_some_and(|value| {
            value.split(',').any(|candidate| {
                let candidate = candidate.trim();
                candidate == "*" || candidate.trim_start_matches("W/") == cached.etag
            })
        });

    if matched {
        return Response::builder()
            .status(StatusCode::NOT_MODIFIED)
            .header(header::ETAG, &cached.etag)
            .header(header::LAST_MODIFIED, &cached.last_modified)
            .header(header::CACHE_CONTROL, "public, max-age=60")
            .body(axum::body::Body::empty())
            .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR);
    }

    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/octet-stream")
        .header(header::ETAG, &cached.etag)
        .header(header::LAST_MODIFIED, &cached.last_modified)
        .header(header::CACHE_CONTROL, "public, max-age=60")
        .body(axum::body::Body::from(cached.body.clone()))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::{BlobOrigin, FileLocation, FileMetadata};
    use crate::services::binary_fuse::{HEADER_LEN, MAGIC};
    use axum::body::to_bytes;
    use std::path::PathBuf;

    async fn test_state() -> (AppState, PathBuf) {
        let dir = std::env::temp_dir().join(format!("almond-filter-test-{}", uuid::Uuid::new_v4()));
        let mut cfg = crate::config::Config::defaults();
        cfg.storage_path = dir.clone();
        let state = crate::build_state(&cfg).await.unwrap();
        (state, dir)
    }

    fn dummy_meta() -> FileMetadata {
        FileMetadata {
            location: FileLocation::Local(PathBuf::from("/tmp/dummy")),
            extension: None,
            mime_type: None,
            size: 10,
            created_at: 1,
            pubkey: None,
            expiration: None,
            origin: BlobOrigin::Upload,
        }
    }

    #[tokio::test]
    async fn empty_binary_fuse16_returns_valid_32_byte_wire_filter() {
        let (state, dir) = test_state().await;
        let resp = get_filter(State(state), HeaderMap::new()).await.unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        assert!(resp.headers().contains_key(header::ETAG));
        assert!(resp.headers().contains_key(header::LAST_MODIFIED));

        let body = to_bytes(resp.into_body(), 1024).await.unwrap();
        assert_eq!(body.len(), HEADER_LEN);
        assert_eq!(&body[0..4], &MAGIC);

        let decoded = BinaryFuseFilter::from_bytes(&body).unwrap();
        assert!(decoded.fingerprints.is_empty());
        assert!(!decoded
            .contains_hex("e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855")
            .unwrap());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[tokio::test]
    async fn populated_binary_fuse_serves_decodable_filter_and_304() {
        let (state, dir) = test_state().await;
        let h1 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855".to_string();
        let h2 = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824".to_string();
        let absent = "486ea46224d1bb4fb680f34f7c9ad96a8f24ec88be73ea8e5a6c65260e9cb8a7";

        state.file_index.insert(h1.clone(), dummy_meta()).await;
        state.file_index.insert(h2.clone(), dummy_meta()).await;

        let resp = get_filter(State(state.clone()), HeaderMap::new())
            .await
            .unwrap();

        assert_eq!(resp.status(), StatusCode::OK);
        assert_eq!(
            resp.headers().get(header::CONTENT_TYPE).unwrap(),
            "application/octet-stream"
        );
        let etag = resp
            .headers()
            .get(header::ETAG)
            .unwrap()
            .to_str()
            .unwrap()
            .to_string();

        let body = to_bytes(resp.into_body(), 1024 * 1024).await.unwrap();
        let decoded = BinaryFuseFilter::from_bytes(&body).unwrap();
        assert!(decoded.contains_hex(&h1).unwrap());
        assert!(decoded.contains_hex(&h2).unwrap());
        assert!(!decoded.contains_hex(absent).unwrap());

        let mut req_headers = HeaderMap::new();
        req_headers.insert(header::IF_NONE_MATCH, etag.parse().unwrap());
        let not_modified = get_filter(State(state), req_headers).await.unwrap();
        assert_eq!(not_modified.status(), StatusCode::NOT_MODIFIED);
        let _ = std::fs::remove_dir_all(dir);
    }
}
