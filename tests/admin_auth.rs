use axum::{
    body::{to_bytes, Body},
    http::{Request, StatusCode},
    response::Response,
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use nostr_sdk::prelude::{EventBuilder, FinalizeEvent, Keys, Kind, Tag};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use tower::ServiceExt;

const BASE: &str = "http://127.0.0.1:3000";

fn authorization(
    keys: &Keys,
    url: &str,
    method: &str,
    body: &str,
    challenge: Option<&str>,
) -> String {
    let mut tags = vec![Tag::custom("u", [url]), Tag::custom("method", [method])];
    if !body.is_empty() {
        tags.push(Tag::custom(
            "payload",
            [hex::encode(Sha256::digest(body.as_bytes()))],
        ));
    }
    if let Some(challenge) = challenge {
        tags.push(Tag::custom("challenge", [challenge]));
    }
    let event = EventBuilder::new(Kind::Custom(27235), "")
        .tags(tags)
        .finalize(keys)
        .unwrap();
    format!(
        "Nostr {}",
        STANDARD.encode(serde_json::to_vec(&event).unwrap())
    )
}

async fn request(
    app: &Router,
    method: &str,
    path: &str,
    body: &str,
    auth: Option<&str>,
) -> Response {
    let mut builder = Request::builder()
        .method(method)
        .uri(path)
        .header("content-type", "application/json");
    if let Some(auth) = auth {
        builder = builder.header("authorization", auth);
    }
    app.clone()
        .oneshot(builder.body(Body::from(body.to_owned())).unwrap())
        .await
        .unwrap()
}

async fn json_body(response: Response) -> Value {
    serde_json::from_slice(&to_bytes(response.into_body(), usize::MAX).await.unwrap()).unwrap()
}

#[tokio::test]
async fn signed_admin_requests_enforce_authentication_and_revocation() {
    let root = std::env::temp_dir().join(format!("almond-admin-auth-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let admin = Keys::generate();
    let collaborator = Keys::generate();
    let stranger = Keys::generate();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.managed_config = Some(root.join("managed.json"));
    cfg.admin_npubs = vec![admin.public_key()];
    let app = almond::create_app(almond::build_state(&cfg).await.unwrap());

    let challenge = json_body(request(&app, "GET", "/admin/api/challenge", "", None).await).await
        ["challenge"]
        .as_str()
        .unwrap()
        .to_owned();
    let me = "/admin/api/me";
    let me_url = format!("{BASE}{me}");
    assert_eq!(
        request(&app, "GET", me, "", None).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let auth = authorization(&admin, &me_url, "GET", "", None);
    let response = request(&app, "GET", me, "", Some(&auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(
        json_body(response).await["pubkey"],
        admin.public_key().to_string()
    );
    let auth = authorization(&stranger, &me_url, "GET", "", None);
    assert_eq!(
        request(&app, "GET", me, "", Some(&auth)).await.status(),
        StatusCode::FORBIDDEN
    );
    let auth = authorization(&admin, &format!("{me_url}?wrong=1"), "GET", "", None);
    assert_eq!(
        request(&app, "GET", me, "", Some(&auth)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let auth = authorization(&admin, &me_url, "POST", "", None);
    assert_eq!(
        request(&app, "GET", me, "", Some(&auth)).await.status(),
        StatusCode::UNAUTHORIZED
    );

    let path = "/admin/api/collaborators";
    let url = format!("{BASE}{path}");
    let auth = authorization(&admin, &url, "GET", "", None);
    let revision = json_body(request(&app, "GET", path, "", Some(&auth)).await).await["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    let body = json!({"base_revision": revision, "collaborators": [collaborator.public_key().to_string()]}).to_string();
    let auth = authorization(&admin, &url, "PATCH", "different body", Some(&challenge));
    assert_eq!(
        request(&app, "PATCH", path, &body, Some(&auth))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let auth = authorization(&admin, &url, "PATCH", &body, None);
    assert_eq!(
        request(&app, "PATCH", path, &body, Some(&auth))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let auth = authorization(&admin, &url, "PATCH", &body, Some(&challenge));
    let response = request(&app, "PATCH", path, &body, Some(&auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let revision = json_body(response).await["revision"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        request(&app, "PATCH", path, &body, Some(&auth))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    let collab_auth = authorization(&collaborator, &me_url, "GET", "", None);
    assert_eq!(
        request(&app, "GET", me, "", Some(&collab_auth))
            .await
            .status(),
        StatusCode::OK
    );

    let body = json!({"base_revision": revision, "collaborators": []}).to_string();
    let revoke = authorization(&admin, &url, "PATCH", &body, Some(&challenge));
    assert_eq!(
        request(&app, "PATCH", path, &body, Some(&revoke))
            .await
            .status(),
        StatusCode::OK
    );
    assert_eq!(
        request(&app, "GET", me, "", Some(&collab_auth))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    let restarted = almond::create_app(almond::build_state(&cfg).await.unwrap());
    let new_challenge =
        json_body(request(&restarted, "GET", "/admin/api/challenge", "", None).await).await
            ["challenge"]
            .as_str()
            .unwrap()
            .to_owned();
    assert_ne!(challenge, new_challenge);
    assert_eq!(
        request(&restarted, "PATCH", path, &body, Some(&revoke))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );
    assert_eq!(
        request(&restarted, "GET", me, "", Some(&collab_auth))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );
    drop(restarted);
    drop(app);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn interrupted_activity_requires_explicit_reconciliation() {
    let root = std::env::temp_dir().join(format!("almond-admin-recovery-{}", uuid::Uuid::new_v4()));
    let admin = Keys::generate();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.admin_npubs = vec![admin.public_key()];
    let app = almond::create_app(almond::build_state(&cfg).await.unwrap());
    let dir = cfg.storage_path.join("admin-activity");
    tokio::fs::create_dir_all(&dir).await.unwrap();
    let id = uuid::Uuid::new_v4().to_string();
    tokio::fs::write(
        dir.join(format!("{id}.intent.json")),
        serde_json::to_vec(
            &json!({"id":id,"status":"pending","hash":"a".repeat(64),"action":"delete","time":1}),
        )
        .unwrap(),
    )
    .await
    .unwrap();
    let path = "/admin/api/activity";
    let auth = authorization(&admin, &format!("{BASE}{path}"), "GET", "", None);
    let list = json_body(request(&app, "GET", path, "", Some(&auth)).await).await;
    assert_eq!(list["items"][0]["outcome"]["status"], "uncertain");
    let challenge = json_body(request(&app, "GET", "/admin/api/challenge", "", None).await).await
        ["challenge"]
        .as_str()
        .unwrap()
        .to_owned();
    let path = format!("/admin/api/activity/{id}/reconcile");
    let body = r#"{"reason":"Inspected storage; outcome remains unknown"}"#;
    let auth = authorization(
        &admin,
        &format!("{BASE}{path}"),
        "POST",
        body,
        Some(&challenge),
    );
    let response = request(&app, "POST", &path, body, Some(&auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await["status"], "reconciled");
    drop(app);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn headless_mode_disables_all_admin_routes_and_setup() {
    let root = std::env::temp_dir().join(format!("almond-headless-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.admin_enabled = false;
    let state = almond::build_state(&cfg).await.unwrap();
    assert!(state.admin.setup_token().await.is_none());
    assert!(state.admin.managed_path().is_none());
    let app = almond::create_app(state);

    for path in [
        "/admin",
        "/admin/",
        "/admin/api/challenge",
        "/admin/api/setup",
        "/admin/api/me",
        "/admin/api/settings",
    ] {
        let status = request(&app, "GET", path, "", None).await.status();
        assert_eq!(status, StatusCode::NOT_FOUND, "{path} should be 404");
    }
    drop(app);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn first_run_setup_claims_root_admin_via_nostr_and_persists() {
    let root = std::env::temp_dir().join(format!("almond-setup-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let owner = Keys::generate();
    let stranger = Keys::generate();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.managed_config = Some(root.join("storage").join("config.json"));
    let state = almond::build_state(&cfg).await.unwrap();
    let token = state
        .admin
        .setup_token()
        .await
        .expect("setup token generated on first run");
    let app = almond::create_app(state);

    let setup = json_body(request(&app, "GET", "/admin/api/setup", "", None).await).await;
    assert_eq!(setup["setup_required"], true);

    let challenge = json_body(request(&app, "GET", "/admin/api/challenge", "", None).await).await
        ["challenge"]
        .as_str()
        .unwrap()
        .to_owned();
    let claim_path = "/admin/api/setup/claim";
    let claim_url = format!("{BASE}{claim_path}");

    // Wrong token is rejected.
    let bad_body = json!({"token": "wrong-token"}).to_string();
    let bad_auth = authorization(&owner, &claim_url, "POST", &bad_body, Some(&challenge));
    assert_eq!(
        request(&app, "POST", claim_path, &bad_body, Some(&bad_auth))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Valid token claims root admin.
    let body = json!({"token": token}).to_string();
    let auth = authorization(&owner, &claim_url, "POST", &body, Some(&challenge));
    let response = request(&app, "POST", claim_path, &body, Some(&auth)).await;
    assert_eq!(response.status(), StatusCode::OK);
    let claimed = json_body(response).await;
    assert_eq!(claimed["claimed"], true);
    assert_eq!(claimed["pubkey"], owner.public_key().to_string());

    // Setup is now complete and cannot be claimed again.
    let setup = json_body(request(&app, "GET", "/admin/api/setup", "", None).await).await;
    assert_eq!(setup["setup_required"], false);
    let retry_auth = authorization(&stranger, &claim_url, "POST", &body, Some(&challenge));
    assert_eq!(
        request(&app, "POST", claim_path, &body, Some(&retry_auth))
            .await
            .status(),
        StatusCode::CONFLICT
    );

    // Claimed owner can now call /admin/api/me as root; stranger is forbidden.
    let me_url = format!("{BASE}/admin/api/me");
    let owner_me = authorization(&owner, &me_url, "GET", "", None);
    let me = json_body(request(&app, "GET", "/admin/api/me", "", Some(&owner_me)).await).await;
    assert_eq!(me["pubkey"], owner.public_key().to_string());
    assert_eq!(me["role"], "root");

    let stranger_me = authorization(&stranger, &me_url, "GET", "", None);
    assert_eq!(
        request(&app, "GET", "/admin/api/me", "", Some(&stranger_me))
            .await
            .status(),
        StatusCode::FORBIDDEN
    );

    // Restarting with the persisted config.json skips setup and keeps owner as root.
    let restarted_state = almond::build_state(&cfg).await.unwrap();
    assert!(restarted_state.admin.setup_token().await.is_none());
    let restarted = almond::create_app(restarted_state);
    let owner_me = authorization(&owner, &me_url, "GET", "", None);
    assert_eq!(
        request(&restarted, "GET", "/admin/api/me", "", Some(&owner_me))
            .await
            .status(),
        StatusCode::OK
    );

    drop(app);
    drop(restarted);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn admin_status_breakdown_and_blob_sorting() {
    let root = std::env::temp_dir().join(format!("almond-stats-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let admin = Keys::generate();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.admin_npubs = vec![admin.public_key()];
    let state = almond::build_state(&cfg).await.unwrap();

    // Populate three blobs with different sizes, timestamps, and MIME types.
    let h_small = "1".repeat(64);
    let h_mid = "2".repeat(64);
    let h_large = "3".repeat(64);
    for (hash, mime, size, created_at, origin) in [
        (
            &h_small,
            "image/png",
            100u64,
            1_700_000_001u64,
            almond::models::BlobOrigin::Upload,
        ),
        (
            &h_mid,
            "video/mp4",
            5_000u64,
            1_700_000_003u64,
            almond::models::BlobOrigin::Upload,
        ),
        (
            &h_large,
            "image/webp",
            20_000u64,
            1_700_000_002u64,
            almond::models::BlobOrigin::UpstreamCache,
        ),
    ] {
        state
            .file_index
            .insert(
                hash.clone(),
                almond::models::FileMetadata {
                    location: almond::models::FileLocation::Local(
                        root.join("storage").join("uploads").join(hash),
                    ),
                    extension: None,
                    mime_type: Some(mime.to_owned()),
                    size,
                    created_at,
                    pubkey: None,
                    expiration: None,
                    origin,
                },
            )
            .await;
    }

    let app = almond::create_app(state);

    let status_path = "/admin/api/status";
    let auth = authorization(&admin, &format!("{BASE}{status_path}"), "GET", "", None);
    let status = json_body(request(&app, "GET", status_path, "", Some(&auth)).await).await;
    assert_eq!(status["blob_count"], 3);
    assert_eq!(status["total_bytes"], 25_100);
    assert_eq!(status["by_category"]["image"]["count"], 2);
    assert_eq!(status["by_category"]["image"]["bytes"], 20_100);
    assert_eq!(status["by_category"]["video"]["count"], 1);
    assert_eq!(status["by_origin"]["upload"]["count"], 2);
    assert_eq!(status["by_origin"]["upstream_cache"]["count"], 1);
    assert_eq!(status["by_mime_type"][0]["mime_type"], "image/webp");

    // Sort by largest with pagination.
    let largest_path = "/admin/api/blobs?sort=largest&limit=2";
    let auth = authorization(&admin, &format!("{BASE}{largest_path}"), "GET", "", None);
    let page1 = json_body(request(&app, "GET", largest_path, "", Some(&auth)).await).await;
    assert_eq!(page1["total_matched"], 3);
    assert_eq!(page1["items"][0]["hash"], h_large);
    assert_eq!(page1["items"][1]["hash"], h_mid);
    assert_eq!(page1["next_offset"], 2);

    // Offset page 2.
    let page2_path = "/admin/api/blobs?sort=largest&limit=2&offset=2";
    let auth = authorization(&admin, &format!("{BASE}{page2_path}"), "GET", "", None);
    let page2 = json_body(request(&app, "GET", page2_path, "", Some(&auth)).await).await;
    assert_eq!(page2["items"].as_array().unwrap().len(), 1);
    assert_eq!(page2["items"][0]["hash"], h_small);
    assert!(page2["next_offset"].is_null());

    // Sort by newest.
    let newest_path = "/admin/api/blobs?sort=newest";
    let auth = authorization(&admin, &format!("{BASE}{newest_path}"), "GET", "", None);
    let newest = json_body(request(&app, "GET", newest_path, "", Some(&auth)).await).await;
    assert_eq!(newest["items"][0]["hash"], h_mid);

    drop(app);
    tokio::fs::remove_dir_all(root).await.unwrap();
}

#[tokio::test]
async fn sessions_only_read_and_end_with_the_administrator() {
    let root = std::env::temp_dir().join(format!("almond-session-{}", uuid::Uuid::new_v4()));
    tokio::fs::create_dir_all(&root).await.unwrap();
    let admin = Keys::generate();
    let stranger = Keys::generate();
    let mut cfg = almond::Config::defaults();
    cfg.storage_path = root.join("storage");
    cfg.managed_config = Some(root.join("managed.json"));
    cfg.admin_npubs = vec![admin.public_key()];
    let app = almond::create_app(almond::build_state(&cfg).await.unwrap());
    let challenge = json_body(request(&app, "GET", "/admin/api/challenge", "", None).await).await
        ["challenge"]
        .as_str()
        .unwrap()
        .to_owned();

    let path = "/admin/api/session";
    let url = format!("{BASE}{path}");
    let auth = authorization(&stranger, &url, "POST", "", Some(&challenge));
    let refused = request(&app, "POST", path, "", Some(&auth)).await;
    assert_eq!(refused.status(), StatusCode::FORBIDDEN);
    let auth = authorization(&admin, &url, "POST", "", Some(&challenge));
    let session = json_body(request(&app, "POST", path, "", Some(&auth)).await).await;
    let token = format!("Bearer {}", session["token"].as_str().unwrap());

    let status = |method: &'static str, path: &'static str, body: &'static str, app: &Router| {
        let (app, token) = (app.clone(), token.clone());
        async move {
            request(&app, method, path, body, Some(&token))
                .await
                .status()
        }
    };
    assert_eq!(
        status("GET", "/admin/api/me", "", &app).await,
        StatusCode::OK
    );
    assert_eq!(
        status("GET", "/admin/api/settings", "", &app).await,
        StatusCode::OK
    );
    for (method, path) in [
        ("PATCH", "/admin/api/settings"),
        ("PATCH", "/admin/api/collaborators"),
        ("POST", "/admin/api/actions"),
        ("POST", "/admin/api/session"),
        ("GET", "/admin/withdraw/some-id"),
        ("POST", "/admin/withdraw"),
    ] {
        assert_eq!(
            status(method, path, "{}", &app).await,
            StatusCode::UNAUTHORIZED,
            "{method} {path}"
        );
    }
    assert_eq!(
        request(&app, "GET", "/admin/api/me", "", Some("Bearer nonsense"))
            .await
            .status(),
        StatusCode::UNAUTHORIZED
    );

    // Saving settings rebuilds the state: the session survives, unless its
    // owner is no longer an administrator.
    let rebuilt = almond::create_app(almond::build_state(&cfg).await.unwrap());
    assert_eq!(
        status("GET", "/admin/api/me", "", &rebuilt).await,
        StatusCode::OK
    );
    cfg.admin_npubs = vec![stranger.public_key()];
    let revoked = almond::create_app(almond::build_state(&cfg).await.unwrap());
    assert_eq!(
        status("GET", "/admin/api/me", "", &revoked).await,
        StatusCode::FORBIDDEN
    );

    assert_eq!(
        status("DELETE", "/admin/api/session", "", &app).await,
        StatusCode::NO_CONTENT
    );
    assert_eq!(
        status("GET", "/admin/api/me", "", &app).await,
        StatusCode::UNAUTHORIZED
    );
    tokio::fs::remove_dir_all(root).await.unwrap();
}
