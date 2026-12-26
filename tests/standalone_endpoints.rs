//! Standalone-only routes (`standalone_extras`): CORS policy, the web-of-trust
//! Bloom filter, metrics authentication and the BUD-14 inventory edges.

use almond::Config;
use axum::{
    body::{to_bytes, Body},
    http::{header, Method, Request, StatusCode},
    response::Response,
    Router,
};
use nostr_sdk::prelude::Keys;
use serde_json::Value;
use tower::ServiceExt;

const ORIGIN: &str = "https://app.example.com";

/// A router with the standalone routes merged in, plus the state that backs it.
async fn app(
    configure: impl FnOnce(&mut Config),
) -> (Router, almond::AppState, std::path::PathBuf) {
    let root = std::env::temp_dir().join(format!("almond-standalone-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config::defaults();
    cfg.storage_path = root.clone();
    configure(&mut cfg);
    let state = almond::build_state(&cfg).await.unwrap();
    let router = almond::create_app(state.clone()).merge(almond::standalone_extras(state.clone()));
    (router, state, root)
}

async fn send(app: &Router, request: Request<Body>) -> Response {
    app.clone().oneshot(request).await.unwrap()
}

fn request(method: Method, path: &str, origin: Option<&str>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(path);
    if let Some(origin) = origin {
        builder = builder.header(header::ORIGIN, origin);
    }
    builder.body(Body::empty()).unwrap()
}

fn header_of(response: &Response, name: header::HeaderName) -> Option<&str> {
    response.headers().get(name).and_then(|v| v.to_str().ok())
}

async fn json(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

#[tokio::test]
async fn blossom_endpoints_are_readable_from_any_origin_but_operator_pages_are_allowlisted() {
    let (app, _state, root) = app(|cfg| cfg.cors_origins = vec![ORIGIN.to_string()]).await;

    // Public Blossom surface: wildcard, whoever asks.
    for origin in [Some("https://anyone.example"), None] {
        let response = send(&app, request(Method::GET, "/inventory", origin)).await;
        assert_eq!(
            header_of(&response, header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some("*")
        );
        let exposed = header_of(&response, header::ACCESS_CONTROL_EXPOSE_HEADERS).unwrap();
        assert!(
            exposed.contains("ETag") && exposed.contains("Allow"),
            "{exposed}"
        );
    }

    // Operator pages only echo an allowlisted origin, never a wildcard.
    for path in ["/_wot", "/_upstream", "/metrics"] {
        let allowed = send(&app, request(Method::GET, path, Some(ORIGIN))).await;
        assert_eq!(
            header_of(&allowed, header::ACCESS_CONTROL_ALLOW_ORIGIN),
            Some(ORIGIN),
            "{path}"
        );

        let stranger = send(
            &app,
            request(Method::GET, path, Some("https://evil.example")),
        )
        .await;
        assert_eq!(
            header_of(&stranger, header::ACCESS_CONTROL_ALLOW_ORIGIN),
            None,
            "{path}"
        );

        let no_origin = send(&app, request(Method::GET, path, None)).await;
        assert_eq!(
            header_of(&no_origin, header::ACCESS_CONTROL_ALLOW_ORIGIN),
            None,
            "{path}"
        );
    }

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn preflight_is_answered_by_the_middleware_and_forbidden_for_unlisted_operator_origins() {
    let (app, _state, root) = app(|cfg| cfg.cors_origins = vec![ORIGIN.to_string()]).await;

    let public = send(
        &app,
        request(Method::OPTIONS, "/upload", Some("https://anyone.example")),
    )
    .await;
    assert_eq!(public.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        header_of(&public, header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some("*")
    );
    // BUD-01: `*` does not cover Authorization, so it must be listed literally.
    assert_eq!(
        header_of(&public, header::ACCESS_CONTROL_ALLOW_HEADERS),
        Some("Authorization, *")
    );
    assert_eq!(
        header_of(&public, header::ACCESS_CONTROL_MAX_AGE),
        Some("86400")
    );

    let allowed = send(&app, request(Method::OPTIONS, "/metrics", Some(ORIGIN))).await;
    assert_eq!(allowed.status(), StatusCode::NO_CONTENT);
    assert_eq!(
        header_of(&allowed, header::ACCESS_CONTROL_ALLOW_ORIGIN),
        Some(ORIGIN)
    );

    for origin in [Some("https://evil.example"), None] {
        let denied = send(&app, request(Method::OPTIONS, "/metrics", origin)).await;
        assert_eq!(denied.status(), StatusCode::FORBIDDEN, "{origin:?}");
        assert!(!denied
            .headers()
            .contains_key(header::ACCESS_CONTROL_ALLOW_ORIGIN));
    }

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn inventory_support_is_discoverable_before_any_snapshot_exists() {
    let (app, _state, root) = app(|_| {}).await;

    let response = send(&app, request(Method::OPTIONS, "/inventory", None)).await;
    assert_eq!(response.status(), StatusCode::NO_CONTENT);
    assert_eq!(header_of(&response, header::ALLOW), Some("GET, OPTIONS"));
    let methods = header_of(&response, header::ACCESS_CONTROL_ALLOW_METHODS).unwrap();
    assert!(
        methods.contains("GET") && methods.contains("OPTIONS"),
        "{methods}"
    );
    assert!(to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap()
        .is_empty());

    // Other paths must not claim the inventory's method list.
    let other = send(&app, request(Method::OPTIONS, "/upload", None)).await;
    assert!(!other.headers().contains_key(header::ALLOW));

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn inventory_revalidation_returns_304_with_validators_and_stale_etags_get_the_body() {
    let (app, _state, root) = app(|_| {}).await;

    let first = send(&app, request(Method::GET, "/inventory", None)).await;
    assert_eq!(first.status(), StatusCode::OK);
    let etag = header_of(&first, header::ETAG).unwrap().to_owned();
    let cache = header_of(&first, header::CACHE_CONTROL).unwrap().to_owned();
    assert!(cache.contains("no-transform"), "{cache}");
    assert_eq!(
        header_of(&first, header::CONTENT_TYPE),
        Some("application/octet-stream")
    );

    let conditional = |value: &str| {
        Request::get("/inventory")
            .header(header::IF_NONE_MATCH, value)
            .body(Body::empty())
            .unwrap()
    };
    // Lists and the wildcard both match.
    for value in [etag.clone(), format!("\"other\", {etag}"), "*".to_string()] {
        let response = send(&app, conditional(&value)).await;
        assert_eq!(response.status(), StatusCode::NOT_MODIFIED, "{value}");
        assert_eq!(header_of(&response, header::ETAG), Some(etag.as_str()));
        assert_eq!(
            header_of(&response, header::CACHE_CONTROL),
            Some(cache.as_str())
        );
        assert!(to_bytes(response.into_body(), usize::MAX)
            .await
            .unwrap()
            .is_empty());
    }
    // A weak validator is not a strong match for a strong ETag.
    let weak = send(&app, conditional(&format!("W/{etag}"))).await;
    assert_eq!(weak.status(), StatusCode::OK);
    let stale = send(&app, conditional("\"stale\"")).await;
    assert_eq!(stale.status(), StatusCode::OK);

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn web_of_trust_filter_reports_membership_and_validates_its_inputs() {
    let (app, state, root) = app(|_| {}).await;
    let member = Keys::generate().public_key();
    let stranger = Keys::generate().public_key();
    state.trusted_pubkeys.write().await.insert(member, 1);

    // Membership probe, case- and whitespace-insensitive.
    let probe = |key: &nostr_sdk::prelude::PublicKey| {
        format!("/_wot?test=%20{}%20", key.to_hex().to_uppercase())
    };
    let hit = send(&app, request(Method::GET, &probe(&member), None)).await;
    assert_eq!(hit.status(), StatusCode::OK);
    let body = json(hit).await;
    assert_eq!(body["maybe"], true);
    assert_eq!(body["test"], member.to_hex());
    assert_eq!(body["count"], 1);
    assert_eq!(body["fp"], 0.01);

    let miss = json(send(&app, request(Method::GET, &probe(&stranger), None)).await).await;
    assert_eq!(miss["maybe"], false);

    // Anything that is not exactly 64 hex characters is a client error with a reason.
    for bad in ["abc", &"g".repeat(64), &"a".repeat(65)] {
        let response = send(
            &app,
            request(Method::GET, &format!("/_wot?test={bad}"), None),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{bad}");
        assert!(json(response).await["error"]
            .as_str()
            .unwrap()
            .contains("64 hex"));
    }

    // Only the documented false-positive rates are accepted.
    for fp in ["0.001", "0.01", "0.1"] {
        let response = send(&app, request(Method::GET, &format!("/_wot?fp={fp}"), None)).await;
        assert_eq!(response.status(), StatusCode::OK, "{fp}");
    }
    for fp in ["0.5", "0", "nan", "-0.01"] {
        let response = send(&app, request(Method::GET, &format!("/_wot?fp={fp}"), None)).await;
        assert!(
            response.status().is_client_error(),
            "{fp}: {}",
            response.status()
        );
    }

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn web_of_trust_filter_formats_agree_on_size_and_an_empty_wot_still_serves() {
    use base64::{engine::general_purpose::STANDARD, Engine as _};
    let (app, state, root) = app(|_| {}).await;

    // No trusted keys yet: the filter is sized for one item rather than failing.
    let empty = json(send(&app, request(Method::GET, "/_wot", None)).await).await;
    assert_eq!(empty["count"], 1);

    state
        .trusted_pubkeys
        .write()
        .await
        .insert(Keys::generate().public_key(), 1);
    let as_json = send(&app, request(Method::GET, "/_wot?format=JSON", None)).await;
    assert_eq!(
        header_of(&as_json, header::CONTENT_TYPE),
        Some("application/json")
    );
    let body = json(as_json).await;
    let bits = STANDARD.decode(body["bits_b64"].as_str().unwrap()).unwrap();
    assert_eq!(body["m"].as_u64().unwrap(), bits.len() as u64 * 8);
    assert!(body["k"].as_u64().unwrap() >= 1);

    let binary = send(&app, request(Method::GET, "/_wot?format=bin", None)).await;
    assert_eq!(
        header_of(&binary, header::CONTENT_TYPE),
        Some("application/octet-stream")
    );
    let raw = to_bytes(binary.into_body(), usize::MAX).await.unwrap();
    // The Bloom seed is random per request, so the bits differ; the sizing must not.
    assert_eq!(
        raw.len(),
        bits.len(),
        "bin is the raw bitmap of the size json advertises"
    );

    // A test probe wins over the requested format.
    let probe = send(
        &app,
        request(
            Method::GET,
            &format!("/_wot?format=bin&test={}", "a".repeat(64)),
            None,
        ),
    )
    .await;
    assert_eq!(
        header_of(&probe, header::CONTENT_TYPE),
        Some("application/json")
    );

    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn metrics_are_hidden_without_a_token_and_require_the_exact_bearer_with_one() {
    let (disabled, _state, root_a) = app(|_| {}).await;
    let response = send(&disabled, request(Method::GET, "/metrics", None)).await;
    assert_eq!(
        response.status(),
        StatusCode::NOT_FOUND,
        "no token configured: endpoint does not exist"
    );

    let (app, _state, root_b) = app(|cfg| cfg.metrics_token = Some("s3cret".into())).await;
    let with = |value: Option<&str>| {
        let mut builder = Request::get("/metrics");
        if let Some(value) = value {
            builder = builder.header(header::AUTHORIZATION, value);
        }
        builder.body(Body::empty()).unwrap()
    };
    for value in [
        None,
        Some("Bearer wrong"),
        Some("s3cret"),
        Some("bearer s3cret"),
        Some("Bearer  s3cret"),
    ] {
        let response = send(&app, with(value)).await;
        assert_eq!(response.status(), StatusCode::UNAUTHORIZED, "{value:?}");
    }
    let ok = send(&app, with(Some("Bearer s3cret"))).await;
    assert_eq!(ok.status(), StatusCode::OK);
    assert!(header_of(&ok, header::CONTENT_TYPE)
        .unwrap()
        .starts_with("text/plain"));
    let text =
        String::from_utf8(to_bytes(ok.into_body(), usize::MAX).await.unwrap().to_vec()).unwrap();
    assert!(text.contains("almond_"), "{text}");

    // The same handler is mounted on both paths.
    let alias = Request::get("/_metrics")
        .header(header::AUTHORIZATION, "Bearer s3cret")
        .body(Body::empty())
        .unwrap();
    assert_eq!(send(&app, alias).await.status(), StatusCode::OK);

    for root in [root_a, root_b] {
        tokio::fs::remove_dir_all(root).await.unwrap();
    }
}

#[tokio::test]
async fn stored_pages_do_not_share_the_console_origin() {
    let root = std::env::temp_dir().join(format!("almond-sandbox-{}", uuid::Uuid::new_v4()));
    let blobs = [
        ("a", "html", true),
        ("b", "svg", true),
        ("c", "unknown", true),
        ("d", "png", false),
    ];
    for (digit, extension, _) in blobs {
        let dir = root.join("uploads").join(digit);
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(dir.join(format!("{}.{extension}", digit.repeat(64))), "x").unwrap();
    }
    let mut cfg = Config::defaults();
    cfg.storage_path = root.clone();
    let app = almond::create_app(almond::build_state(&cfg).await.unwrap());
    for (digit, extension, sandboxed) in blobs {
        let path = format!("/{}.{extension}", digit.repeat(64));
        let response = send(&app, request(Method::GET, &path, None)).await;
        assert_eq!(response.status(), StatusCode::OK, "{extension}");
        let policy = header_of(&response, header::CONTENT_SECURITY_POLICY);
        assert_eq!(
            policy.is_some_and(|p| p.starts_with("sandbox") && !p.contains("same-origin")),
            sandboxed,
            "{extension}: {policy:?}"
        );
    }
    std::fs::remove_dir_all(root).unwrap();
}
