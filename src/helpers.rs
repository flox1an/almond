use axum::{
    body::Body,
    http::{header, HeaderMap, HeaderValue, StatusCode},
    response::Response,
};
use reqwest::header as reqwest_header;
use std::path::Path;
use std::sync::{LazyLock, RwLock};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tracing::info;

use crate::constants::{DEFAULT_CONTENT_TYPE, DEFAULT_MIME_TYPE, X_EXPIRATION_HEADER};
use crate::error::{AppError, AppResult};
use crate::models::AppState;

/// Get MIME type from file path with proper handling for HLS and other media types
#[must_use]
pub fn get_mime_type(path: &Path) -> String {
    // Check for extensions that need explicit handling
    if let Some(ext) = path.extension().and_then(|e| e.to_str()) {
        match ext.to_lowercase().as_str() {
            // HLS playlist
            "m3u8" => return "application/vnd.apple.mpegurl".to_string(),
            // MPEG-TS segments
            "ts" => return "video/mp2t".to_string(),
            // DASH manifest
            "mpd" => return "application/dash+xml".to_string(),
            _ => {}
        }
    }

    // Fall back to mime_guess for other types
    mime_guess::from_path(path).first().map_or_else(
        || DEFAULT_MIME_TYPE.to_string(),
        |m| m.essence_str().to_string(),
    )
}

/// Get file extension from MIME type with proper handling for HLS and other media types
#[must_use]
pub fn get_extension_from_mime(content_type: &str) -> Option<String> {
    // Strip any parameters (e.g., charset, codecs)
    let mime_type = content_type
        .split(';')
        .next()
        .unwrap_or(content_type)
        .trim();

    // Check for MIME types that need explicit handling
    match mime_type {
        // HLS playlist
        "application/vnd.apple.mpegurl"
        | "application/x-mpegurl"
        | "audio/mpegurl"
        | "audio/x-mpegurl" => {
            return Some("m3u8".to_string());
        }
        // MPEG-TS segments
        "video/mp2t" => return Some("ts".to_string()),
        // DASH manifest
        "application/dash+xml" => return Some("mpd".to_string()),
        "image/jpeg" | "image/pjpeg" => return Some("jpg".to_string()),
        // mime_guess lists extensions alphabetically, so its first one is often
        // not the canonical one (`text/plain` → `asm`, `audio/mpeg` → `m2a`).
        "text/plain" => return Some("txt".to_string()),
        "audio/mpeg" => return Some("mp3".to_string()),
        "audio/mp4" => return Some("m4a".to_string()),
        "application/xml" | "text/xml" => return Some("xml".to_string()),
        "text/javascript" | "application/javascript" => return Some("js".to_string()),
        // Generic binary — mime_guess returns None for this, so provide a sensible default
        "application/octet-stream" => return Some("bin".to_string()),
        _ => {}
    }

    // Fall back to mime_guess for other types
    mime_guess::get_mime_extensions_str(mime_type)
        .and_then(|exts| exts.first().map(ToString::to_string))
}

/// Extract content type from headers with fallback
pub fn extract_content_type(headers: &HeaderMap) -> String {
    headers
        .get(header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or(DEFAULT_CONTENT_TYPE)
        .to_string()
}

/// Extract content type from reqwest response headers
pub fn extract_content_type_from_response(headers: &HeaderMap) -> String {
    extract_content_type(headers)
}

/// Read the client's optional `X-Expiration` (an Almond extension, not a BUD).
///
/// It must name a future Unix timestamp and is persisted as given. The server
/// limit is not baked in: cleanup and `Sunset` apply `MAX_FILE_AGE_DAYS` from the
/// current config, so a client value can only shorten retention.
pub fn extract_expiration(headers: &HeaderMap) -> AppResult<Option<u64>> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let client_expiration = match headers.get(X_EXPIRATION_HEADER) {
        None => None,
        Some(value) => {
            let value = value
                .to_str()
                .map_err(|_| AppError::BadRequest("Invalid X-Expiration header".to_owned()))?;
            Some(
                value
                    .parse::<u64>()
                    .map_err(|_| AppError::BadRequest("Invalid X-Expiration header".to_owned()))?,
            )
        }
    };
    resolve_expiration(now, client_expiration)
}

fn resolve_expiration(now: u64, client_expiration: Option<u64>) -> AppResult<Option<u64>> {
    if client_expiration.is_some_and(|expiration| expiration <= now) {
        return Err(AppError::BadRequest(
            "X-Expiration must be a future Unix timestamp".to_owned(),
        ));
    }
    Ok(client_expiration)
}

/// Render a blob expiration as an RFC 8594 `Sunset` HTTP-date.
#[must_use]
pub fn sunset_header(expiration: Option<u64>) -> Option<HeaderValue> {
    let expiration = i64::try_from(expiration?).ok()?;
    let timestamp = chrono::DateTime::from_timestamp(expiration, 0)?;
    HeaderValue::from_str(&timestamp.format("%a, %d %b %Y %H:%M:%S GMT").to_string()).ok()
}

/// How often the cached `Expires` value is re-rendered.
const EXPIRES_REFRESH: Duration = Duration::from_secs(60);

static EXPIRES_CACHE: LazyLock<RwLock<(Instant, HeaderValue)>> =
    LazyLock::new(|| RwLock::new((Instant::now(), render_immutable_expires())));

fn render_immutable_expires() -> HeaderValue {
    let expires = chrono::Utc::now() + chrono::Duration::days(365);
    HeaderValue::from_str(&expires.format("%a, %d %b %Y %H:%M:%S GMT").to_string())
        .expect("an RFC 7231 date is always a valid header value")
}

/// One-year `Expires` value for immutable blobs.
///
/// Recomputed at most once a minute. Formatting a date and allocating a
/// `HeaderValue` on every response is pure overhead when the timestamp is a
/// year out and the content is content-addressed. `HeaderValue` is
/// `Bytes`-backed, so the returned clone is a refcount bump.
pub fn immutable_expires_header() -> HeaderValue {
    {
        let cached = EXPIRES_CACHE
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if cached.0.elapsed() < EXPIRES_REFRESH {
            return cached.1.clone();
        }
    }

    let mut cached = EXPIRES_CACHE
        .write()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if cached.0.elapsed() >= EXPIRES_REFRESH {
        *cached = (Instant::now(), render_immutable_expires());
    }
    cached.1.clone()
}

/// Track download statistics
pub fn track_download_stats(state: &AppState, size: u64) {
    state.metrics.track_download(size);
}

/// Track upload statistics
pub fn track_upload_stats(state: &AppState) {
    state.metrics.track_upload();
}

/// Create a simple error response
#[allow(dead_code)]
pub fn create_error_response(status: StatusCode, message: String) -> Response<Body> {
    Response::builder()
        .status(status)
        .header(header::CONTENT_TYPE, "text/plain")
        .body(Body::from(message))
        .expect("Failed to build error response")
}

/// Create a JSON response
#[allow(dead_code)]
pub fn create_json_response<T: serde::Serialize>(data: T) -> Result<Response<Body>, StatusCode> {
    let body = serde_json::to_string(&data).map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)?;
    Response::builder()
        .status(StatusCode::OK)
        .header(header::CONTENT_TYPE, "application/json")
        .body(Body::from(body))
        .map_err(|_| StatusCode::INTERNAL_SERVER_ERROR)
}

/// Copy relevant headers from one `HeaderMap` to a reqwest request builder
pub fn copy_headers_to_reqwest(
    headers: &HeaderMap,
    mut request: reqwest::RequestBuilder,
) -> reqwest::RequestBuilder {
    if let Some(user_agent) = headers.get(header::USER_AGENT) {
        request = request.header(header::USER_AGENT, user_agent);
    }
    if let Some(accept) = headers.get(header::ACCEPT) {
        request = request.header(header::ACCEPT, accept);
    }
    if let Some(range) = headers.get(header::RANGE) {
        request = request.header(header::RANGE, range);
        info!(
            "Forwarding range request: {}",
            range.to_str().unwrap_or("invalid")
        );
    }
    if let Some(if_range) = headers.get(header::IF_RANGE) {
        request = request.header(header::IF_RANGE, if_range);
    }
    if let Some(if_match) = headers.get(header::IF_MATCH) {
        request = request.header(header::IF_MATCH, if_match);
    }
    if let Some(if_none_match) = headers.get(header::IF_NONE_MATCH) {
        request = request.header(header::IF_NONE_MATCH, if_none_match);
    }
    if let Some(if_modified_since) = headers.get(header::IF_MODIFIED_SINCE) {
        request = request.header(header::IF_MODIFIED_SINCE, if_modified_since);
    }
    if let Some(if_unmodified_since) = headers.get(header::IF_UNMODIFIED_SINCE) {
        request = request.header(header::IF_UNMODIFIED_SINCE, if_unmodified_since);
    }
    request
}

/// Copy relevant headers from reqwest response to axum response builder
pub fn copy_headers_from_reqwest(
    response: &reqwest::Response,
    mut response_builder: axum::http::response::Builder,
) -> axum::http::response::Builder {
    // Copy range-related headers from upstream
    if let Some(content_range) = response.headers().get(reqwest_header::CONTENT_RANGE) {
        response_builder = response_builder.header(header::CONTENT_RANGE, content_range);
    }
    if let Some(content_length) = response.headers().get(reqwest_header::CONTENT_LENGTH) {
        response_builder = response_builder.header(header::CONTENT_LENGTH, content_length);
    }
    if let Some(accept_ranges) = response.headers().get(reqwest_header::ACCEPT_RANGES) {
        response_builder = response_builder.header(header::ACCEPT_RANGES, accept_ranges);
    }
    if let Some(cache_control) = response.headers().get(reqwest_header::CACHE_CONTROL) {
        response_builder = response_builder.header(header::CACHE_CONTROL, cache_control);
    }
    if let Some(etag) = response.headers().get(reqwest_header::ETAG) {
        response_builder = response_builder.header(header::ETAG, etag);
    }
    if let Some(last_modified) = response.headers().get(reqwest_header::LAST_MODIFIED) {
        response_builder = response_builder.header(header::LAST_MODIFIED, last_modified);
    }
    response_builder
}

/// Normalize server URL by adding https:// if no protocol is specified
#[must_use]
pub fn normalize_server_url(url: &str) -> String {
    let url = url.trim();

    // Check if URL already has a protocol
    if url.starts_with("http://") || url.starts_with("https://") {
        url.to_string()
    } else {
        // Add https:// if no protocol is present
        format!("https://{}", url)
    }
}

/// Return HTTPS then HTTP candidates for a scheme-less BUD-10 `xs` server hint.
///
/// BUD-10 says `xs` SHOULD be a domain name only and clients SHOULD prefer HTTPS
/// but fall back to HTTP. An explicit scheme is an instruction, not a fallback.
#[must_use]
pub fn server_url_candidates(url: &str) -> Vec<String> {
    let url = url.trim();

    if url.starts_with("http://") || url.starts_with("https://") {
        vec![url.to_string()]
    } else {
        vec![format!("https://{}", url), format!("http://{}", url)]
    }
}

/// Build a public blob URL without duplicating the separator slash.
///
/// BUD-02 requires every descriptor URL to carry an extension. `bin` is the
/// stable fallback when no metadata-derived extension is available.
#[must_use]
pub fn build_public_blob_url(public_url: &str, sha256: &str, extension: Option<&str>) -> String {
    let base_url = public_url.trim_end_matches('/');
    let extension = extension.filter(|value| !value.is_empty()).unwrap_or("bin");
    format!("{base_url}/{sha256}.{extension}")
}

/// Combine and normalize server lists from multiple sources
/// Priority order: `xs_servers` (highest) -> `as_servers` -> `default_servers` (lowest)
/// Returns a deduplicated, normalized list of servers
/// URLs are normalized (https:// prefix added if missing) and deduplicated
/// Deduplication is case-insensitive and ignores trailing slashes
#[must_use]
pub fn combine_server_lists(
    xs_servers: Option<&[String]>,
    as_servers: Option<&[String]>,
    default_servers: &[String],
) -> Vec<String> {
    use std::collections::HashSet;

    let mut combined = Vec::new();
    let mut seen = HashSet::new();

    // Helper to normalize URL for comparison (case-insensitive, no trailing slash)
    let normalize_for_comparison =
        |url: &str| -> String { url.trim_end_matches('/').to_lowercase() };

    // Helper to add servers to combined list while deduplicating
    let mut add_servers = |servers: &[String]| {
        for server in servers {
            let normalized = normalize_server_url(server);
            // Normalize for comparison (remove trailing slashes, lowercase comparison)
            let key = normalize_for_comparison(&normalized);
            if seen.insert(key) {
                // Store the normalized URL (preserving original case, but with protocol)
                combined.push(normalized);
            }
        }
    };

    // Add servers in priority order: xs first, then as, then default
    if let Some(xs) = xs_servers {
        add_servers(xs);
    }

    if let Some(as_servers) = as_servers {
        add_servers(as_servers);
    }

    if !default_servers.is_empty() {
        add_servers(default_servers);
    }

    combined
}

#[cfg(test)]
mod tests {
    use super::{
        build_public_blob_url, combine_server_lists, copy_headers_to_reqwest, extract_content_type,
        extract_expiration, get_extension_from_mime, get_mime_type, immutable_expires_header,
        normalize_server_url, resolve_expiration, server_url_candidates, sunset_header,
    };
    use crate::error::AppError;
    use axum::http::{header, HeaderMap, HeaderValue};
    use std::path::Path;
    use std::time::{SystemTime, UNIX_EPOCH};

    #[test]
    fn build_public_blob_url_removes_duplicate_separator() {
        let url = build_public_blob_url(
            "http://npub1080hnas4cuhp7cwty4cayhfftvgtadueem9kwygu88mjy7ksgpgsswkgud.fips/",
            "77bb8bda6cc05efcbb8ee46840d7010df22f4379834ee817f22650ffa41c567e",
            Some("mp4"),
        );

        assert_eq!(
            url,
            "http://npub1080hnas4cuhp7cwty4cayhfftvgtadueem9kwygu88mjy7ksgpgsswkgud.fips/77bb8bda6cc05efcbb8ee46840d7010df22f4379834ee817f22650ffa41c567e.mp4"
        );
    }

    #[test]
    fn build_public_blob_url_preserves_scheme_separator() {
        let url = build_public_blob_url("https://example.com", "abc123", None);

        assert_eq!(url, "https://example.com/abc123.bin");
    }

    #[test]
    fn server_url_candidates_falls_back_to_http_for_scheme_less_hint() {
        assert_eq!(
            server_url_candidates("media.example.fips"),
            ["https://media.example.fips", "http://media.example.fips"]
        );
    }

    #[test]
    fn server_url_candidates_preserves_explicit_scheme() {
        assert_eq!(
            server_url_candidates("http://media.example.fips"),
            ["http://media.example.fips"]
        );
    }

    #[test]
    fn expiration_must_lie_in_the_future() {
        assert_eq!(resolve_expiration(100, Some(101)).unwrap(), Some(101));
        assert_eq!(resolve_expiration(100, None).unwrap(), None);
        assert!(resolve_expiration(100, Some(100)).is_err());
    }

    #[test]
    fn common_mime_types_get_their_canonical_extension() {
        use super::get_extension_from_mime as ext;
        assert_eq!(ext("text/plain; charset=utf-8").as_deref(), Some("txt"));
        assert_eq!(ext("audio/mpeg").as_deref(), Some("mp3"));
        assert_eq!(ext("text/xml").as_deref(), Some("xml"));
        assert_eq!(ext("image/png").as_deref(), Some("png"));
    }

    #[test]
    fn sunset_uses_an_http_date() {
        assert_eq!(
            sunset_header(Some(0)).unwrap(),
            "Thu, 01 Jan 1970 00:00:00 GMT"
        );
    }

    #[test]
    fn streaming_manifests_get_explicit_mime_types_case_insensitively() {
        assert_eq!(
            get_mime_type(Path::new("a/index.M3U8")),
            "application/vnd.apple.mpegurl"
        );
        assert_eq!(get_mime_type(Path::new("seg.ts")), "video/mp2t");
        assert_eq!(get_mime_type(Path::new("a.mpd")), "application/dash+xml");
        assert_eq!(get_mime_type(Path::new("a.png")), "image/png");
        // Unknown or missing extensions fall back to the generic binary type.
        assert_eq!(
            get_mime_type(Path::new("a.unknownext")),
            "application/octet-stream"
        );
        assert_eq!(
            get_mime_type(Path::new("noextension")),
            "application/octet-stream"
        );
    }

    #[test]
    fn every_hls_playlist_mime_maps_to_m3u8_and_parameters_are_ignored() {
        for mime in [
            "application/vnd.apple.mpegurl",
            "application/x-mpegurl",
            "audio/mpegurl",
            "audio/x-mpegurl; charset=utf-8",
        ] {
            assert_eq!(
                get_extension_from_mime(mime).as_deref(),
                Some("m3u8"),
                "{mime}"
            );
        }
        assert_eq!(get_extension_from_mime("video/mp2t").as_deref(), Some("ts"));
        assert_eq!(
            get_extension_from_mime("image/pjpeg").as_deref(),
            Some("jpg")
        );
        assert_eq!(
            get_extension_from_mime("application/octet-stream").as_deref(),
            Some("bin")
        );
        assert_eq!(get_extension_from_mime("not/a-real-type"), None);
    }

    #[test]
    fn a_missing_or_non_text_content_type_falls_back_to_octet_stream() {
        let mut headers = HeaderMap::new();
        assert_eq!(extract_content_type(&headers), "application/octet-stream");
        headers.insert(
            header::CONTENT_TYPE,
            HeaderValue::from_bytes(b"\xff\xfe").unwrap(),
        );
        assert_eq!(extract_content_type(&headers), "application/octet-stream");
        headers.insert(header::CONTENT_TYPE, HeaderValue::from_static("video/mp4"));
        assert_eq!(extract_content_type(&headers), "video/mp4");
    }

    #[test]
    fn x_expiration_header_is_parsed_and_validated_against_the_clock() {
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap()
            .as_secs();
        let mut headers = HeaderMap::new();
        assert_eq!(extract_expiration(&headers).unwrap(), None);

        headers.insert(
            "X-Expiration",
            HeaderValue::from_str(&(now + 3600).to_string()).unwrap(),
        );
        assert_eq!(extract_expiration(&headers).unwrap(), Some(now + 3600));

        // Past, non-numeric, negative and non-ASCII values are all client errors.
        for bad in [
            now.saturating_sub(10).to_string(),
            "soon".to_string(),
            "-5".to_string(),
        ] {
            headers.insert("X-Expiration", HeaderValue::from_str(&bad).unwrap());
            assert!(
                matches!(extract_expiration(&headers), Err(AppError::BadRequest(_))),
                "{bad}"
            );
        }
        headers.insert("X-Expiration", HeaderValue::from_bytes(b"\xff").unwrap());
        assert!(matches!(
            extract_expiration(&headers),
            Err(AppError::BadRequest(_))
        ));
    }

    #[test]
    fn sunset_rejects_timestamps_that_cannot_be_dates() {
        assert_eq!(sunset_header(None), None);
        assert_eq!(sunset_header(Some(u64::MAX)), None);
        assert_eq!(
            sunset_header(Some(1_700_000_000)).unwrap(),
            "Tue, 14 Nov 2023 22:13:20 GMT"
        );
    }

    #[test]
    fn immutable_expires_is_a_stable_future_http_date() {
        let first = immutable_expires_header();
        // Served from the cache inside its refresh window: identical value.
        assert_eq!(first, immutable_expires_header());
        let parsed = chrono::DateTime::parse_from_str(
            &format!("{} +0000", first.to_str().unwrap().trim_end_matches(" GMT")),
            "%a, %d %b %Y %H:%M:%S %z",
        )
        .unwrap();
        let days = (parsed.timestamp() - chrono::Utc::now().timestamp()) / 86_400;
        assert!((364..=365).contains(&days), "{days}");
    }

    #[test]
    fn server_urls_are_normalized_but_explicit_schemes_are_kept() {
        assert_eq!(
            normalize_server_url("  media.example.com "),
            "https://media.example.com"
        );
        assert_eq!(
            normalize_server_url("http://media.example.com"),
            "http://media.example.com"
        );
        assert_eq!(
            normalize_server_url("https://Media.Example.com/"),
            "https://Media.Example.com/"
        );
    }

    #[test]
    fn server_lists_keep_priority_order_and_drop_case_and_slash_duplicates() {
        let xs = vec!["A.example.com".to_string(), "b.example.com/".to_string()];
        let authors = vec![
            "https://a.EXAMPLE.com/".to_string(),
            "c.example.com".to_string(),
        ];
        let defaults = vec!["B.example.com".to_string(), "d.example.com".to_string()];

        // The first spelling of a duplicate wins, so the highest-priority source decides.
        assert_eq!(
            combine_server_lists(Some(&xs), Some(&authors), &defaults),
            [
                "https://A.example.com",
                "https://b.example.com/",
                "https://c.example.com",
                "https://d.example.com",
            ]
        );
        assert_eq!(combine_server_lists(None, None, &[]), Vec::<String>::new());
        assert_eq!(combine_server_lists(None, None, &defaults).len(), 2);
    }

    #[test]
    fn only_cache_and_range_headers_are_forwarded_to_upstream() {
        let mut incoming = HeaderMap::new();
        for (name, value) in [
            ("user-agent", "almond-test"),
            ("accept", "video/*"),
            ("range", "bytes=0-9"),
            ("if-range", "\"etag\""),
            ("if-match", "\"m\""),
            ("if-none-match", "\"n\""),
            ("if-modified-since", "Thu, 01 Jan 1970 00:00:00 GMT"),
            ("if-unmodified-since", "Thu, 01 Jan 1970 00:00:00 GMT"),
            // Credentials and unrelated headers must never leak to an upstream.
            ("authorization", "Nostr secret"),
            ("cookie", "session=1"),
            ("x-cashu", "cashuAtoken"),
        ] {
            incoming.insert(name, HeaderValue::from_static(value));
        }
        let request = copy_headers_to_reqwest(
            &incoming,
            reqwest::Client::new().get("http://upstream.invalid/blob"),
        )
        .build()
        .unwrap();

        let forwarded: Vec<&str> = request.headers().keys().map(|name| name.as_str()).collect();
        for name in [
            "user-agent",
            "accept",
            "range",
            "if-range",
            "if-match",
            "if-none-match",
            "if-modified-since",
            "if-unmodified-since",
        ] {
            assert!(forwarded.contains(&name), "{name} must be forwarded");
        }
        for name in ["authorization", "cookie", "x-cashu"] {
            assert!(!forwarded.contains(&name), "{name} must not be forwarded");
        }
        assert_eq!(request.headers()["range"], "bytes=0-9");
    }
}
