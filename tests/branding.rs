use almond::{models::FeatureMode, Config};
use axum::{body::Body, http::Request};
use tower::ServiceExt;

#[tokio::test]
async fn favicon_shares_homepage_visibility() {
    let root = std::env::temp_dir().join(format!("almond-branding-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config::defaults();
    cfg.storage_path = root.clone();
    let mut state = almond::build_state(&cfg).await.unwrap();

    for enabled in [true, false] {
        state.feature_homepage_enabled = enabled;
        let app = almond::create_app(state.clone()).merge(almond::standalone_extras(state.clone()));
        for path in ["/", "/index.html", "/favicon.ico"] {
            let response = app
                .clone()
                .oneshot(Request::get(path).body(Body::empty()).unwrap())
                .await
                .unwrap();
            assert_eq!(
                response.status(),
                if enabled { 200 } else { 404 },
                "{path}, homepage enabled: {enabled}"
            );
        }
    }

    tokio::fs::remove_dir_all(root).await.unwrap();
}

async fn get(state: &almond::models::AppState, path: &str) -> (u16, String) {
    let app = almond::create_app(state.clone()).merge(almond::standalone_extras(state.clone()));
    let response = app
        .oneshot(Request::get(path).body(Body::empty()).unwrap())
        .await
        .unwrap();
    let status = response.status().as_u16();
    let body = axum::body::to_bytes(response.into_body(), 1 << 20)
        .await
        .unwrap();
    (status, String::from_utf8(body.to_vec()).unwrap())
}

#[tokio::test]
async fn homepage_states_the_rules_that_are_in_force() {
    let root = std::env::temp_dir().join(format!("almond-homepage-{}", uuid::Uuid::new_v4()));
    let mut cfg = Config::defaults();
    cfg.storage_path = root.clone();
    let mut state = almond::build_state(&cfg).await.unwrap();

    state.max_blob_size_bytes = 3 << 29;
    state.max_file_age_secs = 0;
    let (_, body) = get(&state, "/").await;
    assert!(!body.contains("{{"), "unfilled placeholder: {body}");
    assert!(body.contains("Anyone with a Nostr account."));
    assert!(body.contains("1.5 GB"));
    assert!(body.contains("No fixed end date"));
    assert!(!body.contains("/renew"));
    assert_eq!(get(&state, "/renew").await.0, 404);

    state.feature_upload_enabled = FeatureMode::Off;
    state.max_file_age_secs = 30 * 86_400;
    assert!(get(&state, "/").await.1.contains("Up to 30 days."));
    state.feature_paid_upload = true;
    let (_, body) = get(&state, "/").await;
    assert!(body.contains("As long as they are paid for"));
    assert!(body.contains("Nobody."));
    assert!(!body.contains("To upload"));
    assert!(body.contains("/renew"));
    let (status, body) = get(&state, "/renew").await;
    assert_eq!(status, 200);
    assert!(!body.contains("{{"));

    state.feature_homepage_enabled = false;
    assert_eq!(get(&state, "/renew").await.0, 404);

    tokio::fs::remove_dir_all(root).await.unwrap();
}
