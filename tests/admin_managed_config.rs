use base64::{engine::general_purpose::STANDARD, Engine};
use nostr_sdk::prelude::*;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    path::Path,
    process::{Child, Command},
    time::Duration,
};

struct Server(Child);
impl Drop for Server {
    fn drop(&mut self) {
        drop(self.0.kill());
        drop(self.0.wait());
    }
}

async fn start(root: &Path, origin: &str, keys: &Keys) -> Server {
    let address = origin.strip_prefix("http://").unwrap();
    let child = Command::new(env!("CARGO_BIN_EXE_almond"))
        .env_clear()
        .current_dir(root)
        .env("ALMOND_STORAGE_MAX_FILES", "22")
        .arg("--config")
        .arg(root.join("almond.env"))
        .arg("--managed-config")
        .arg(root.join("managed.json"))
        .arg("--storage-path")
        .arg(root.join("storage"))
        .arg("--admin-npubs")
        .arg(keys.public_key().to_bech32().unwrap())
        .arg("--bind-addr")
        .arg(address)
        .arg("--public-url")
        .arg(origin)
        .arg("--blob-max-size")
        .arg("400MiB")
        .spawn()
        .unwrap();
    let mut server = Server(child);
    let client = reqwest::Client::new();
    for _ in 0..100 {
        if client
            .get(format!("{origin}/admin/api/challenge"))
            .send()
            .await
            .is_ok()
        {
            return server;
        }
        assert!(
            server.0.try_wait().unwrap().is_none(),
            "server exited during startup"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("server did not start");
}

async fn request(
    client: &reqwest::Client,
    origin: &str,
    keys: &Keys,
    method: &str,
    body: Option<Value>,
) -> (reqwest::StatusCode, Value) {
    let path = "/admin/api/settings";
    let bytes = body
        .map(|v| serde_json::to_vec(&v).unwrap())
        .unwrap_or_default();
    let url = format!("{origin}{path}");
    let mut tags = vec![
        Tag::custom("u", [url.as_str()]),
        Tag::custom("method", [method]),
        Tag::custom("nonce", [uuid::Uuid::new_v4().to_string()]),
    ];
    if !bytes.is_empty() {
        let challenge: Value = client
            .get(format!("{origin}/admin/api/challenge"))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        tags.push(Tag::custom(
            "challenge",
            [challenge["challenge"].as_str().unwrap()],
        ));
        tags.push(Tag::custom(
            "payload",
            [hex::encode(Sha256::digest(&bytes))],
        ));
    }
    let event = EventBuilder::new(Kind::Custom(27235), "")
        .tags(tags)
        .finalize(keys)
        .unwrap();
    let response = client
        .request(method.parse().unwrap(), url)
        .header(
            "Authorization",
            format!(
                "Nostr {}",
                STANDARD.encode(serde_json::to_vec(&event).unwrap())
            ),
        )
        .header("Content-Type", "application/json")
        .body(bytes)
        .send()
        .await
        .unwrap();
    let status = response.status();
    (status, response.json().await.unwrap())
}

#[tokio::test]
async fn managed_precedence_revision_writes_and_restart() {
    let root = std::env::temp_dir().join(format!("almond-managed-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(
        root.join("almond.env"),
        "ALMOND_STORAGE_MAX_FILES=33\nALMOND_UPLOAD_MAX_AGE=3d\n",
    )
    .unwrap();
    let managed = root.join("managed.json");
    std::fs::write(&managed, serde_json::to_vec(&json!({"version":1,"settings":{
        "blob_max_size":"300MiB", "storage_max_files":11, "upload_max_age":"1d", "upstream_cache_ttl":"2d"
    },"collaborators":[]})).unwrap()).unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let keys = Keys::generate();
    let client = reqwest::Client::new();
    let server = start(&root, &origin, &keys).await;
    let (status, initial) = request(&client, &origin, &keys, "GET", None).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    let fields = &initial["settings"];
    for (name, source, value) in [
        ("blob_max_size", "cli", "400MiB"),
        ("storage_max_files", "environment", "22"),
        ("upload_max_age", "dotenv", "3d"),
        ("upstream_cache_ttl", "managed", "2d"),
    ] {
        assert_eq!(fields[name]["running_source"], source, "{name}");
        assert_eq!(fields[name]["running"], value, "{name}");
    }
    // Outside values are copied over whatever the file had, and stay read-only.
    assert_eq!(fields["storage_max_files"]["managed"], "22");
    assert_eq!(fields["storage_max_files"]["editable"], false);
    assert_eq!(
        fields["storage_max_files"]["set_by"],
        json!(["ALMOND_STORAGE_MAX_FILES"])
    );
    assert_eq!(fields["blob_max_size"]["managed"], "400MiB");
    assert_eq!(
        fields["blob_max_size"]["set_by"],
        json!(["--blob-max-size"])
    );
    assert_eq!(fields["upload_max_age"]["managed"], "3d");
    assert_eq!(fields["upstream_cache_ttl"]["set_by"], json!([]));
    assert!(fields["storage_path"]["managed"].is_null());
    let revision = initial["revision"].as_str().unwrap();
    let original = std::fs::read(&managed).unwrap();
    let (status, _) = request(
        &client,
        &origin,
        &keys,
        "PATCH",
        Some(json!({"base_revision":"stale","set":{"upstream_cache_ttl":"4d"}})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::PRECONDITION_FAILED);
    assert_eq!(std::fs::read(&managed).unwrap(), original);
    let (status, _) = request(
        &client,
        &origin,
        &keys,
        "PATCH",
        Some(json!({"base_revision":revision,"set":{"storage_max_files":99}})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::CONFLICT);
    assert_eq!(std::fs::read(&managed).unwrap(), original);
    let (status, _) = request(
        &client,
        &origin,
        &keys,
        "PATCH",
        Some(json!({"base_revision":revision,"set":{"upstream_cache_ttl":"not-a-duration"}})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::UNPROCESSABLE_ENTITY);
    assert_eq!(std::fs::read(&managed).unwrap(), original);
    let (status, saved) = request(
        &client,
        &origin,
        &keys,
        "PATCH",
        Some(json!({"base_revision":revision,"set":{"upstream_cache_ttl":"4d"},"reset":["storage_max_files"]})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(saved["applied"], true);
    assert_eq!(saved["restart_required"], false);
    assert_eq!(saved["reloading"], true);
    let persisted: Value = serde_json::from_slice(&std::fs::read(&managed).unwrap()).unwrap();
    assert_eq!(persisted["settings"]["upstream_cache_ttl"], "4d");
    assert!(persisted["settings"].get("storage_max_files").is_none());
    // Wait for the in-process reload to complete without restarting the child process.
    let mut reloaded = Value::Null;
    for _ in 0..60 {
        tokio::time::sleep(Duration::from_millis(50)).await;
        if let Ok(resp) = client
            .get(format!("{origin}/admin/api/challenge"))
            .send()
            .await
        {
            if resp.status().is_success() {
                let (st, body) = request(&client, &origin, &keys, "GET", None).await;
                if st == reqwest::StatusCode::OK
                    && body["settings"]["upstream_cache_ttl"]["running"] == "4d"
                {
                    reloaded = body;
                    break;
                }
            }
        }
    }
    assert_eq!(reloaded["settings"]["upstream_cache_ttl"]["running"], "4d");
    assert_eq!(
        reloaded["settings"]["upstream_cache_ttl"]["running_source"],
        "managed"
    );
    assert_eq!(
        reloaded["settings"]["upstream_cache_ttl"]["restart_required"],
        false
    );
    assert_eq!(reloaded["settings"]["storage_max_files"]["managed"], "22");
    assert_eq!(reloaded["settings"]["storage_max_files"]["running"], "22");
    let before_stale = std::fs::read(&managed).unwrap();
    let (status, _) = request(
        &client,
        &origin,
        &keys,
        "PATCH",
        Some(json!({"base_revision":revision,"reset":["upstream_cache_ttl"]})),
    )
    .await;
    assert_eq!(status, reqwest::StatusCode::PRECONDITION_FAILED);
    assert_eq!(std::fs::read(&managed).unwrap(), before_stale);
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

/// Poll until the running value of `name` is `expected`; panics after ~15s.
async fn wait_for_running(
    client: &reqwest::Client,
    origin: &str,
    keys: &Keys,
    name: &str,
    expected: &str,
) -> Value {
    for _ in 0..150 {
        tokio::time::sleep(Duration::from_millis(100)).await;
        let probe = client.get(format!("{origin}/admin/api/challenge")).send();
        if !probe.await.is_ok_and(|r| r.status().is_success()) {
            continue;
        }
        let (status, body) = request(client, origin, keys, "GET", None).await;
        if status == reqwest::StatusCode::OK && body["settings"][name]["running"] == expected {
            return body;
        }
    }
    panic!("{name} never became {expected}");
}

#[tokio::test]
async fn reload_survives_stalled_clients_and_unstartable_settings() {
    use std::io::Write;

    let root = std::env::temp_dir().join(format!("almond-reload-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join("almond.env"), "").unwrap();
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let keys = Keys::generate();
    let server = start(&root, &origin, &keys).await;
    // Pooled connections would be cut by the reload under test.
    let client = reqwest::Client::builder()
        .pool_max_idle_per_host(0)
        .build()
        .unwrap();

    // A client that never finishes sending its signed request body.
    let url = format!("{origin}/admin/api/settings");
    let event = EventBuilder::new(Kind::Custom(27235), "")
        .tags([
            Tag::custom("u", [url.as_str()]),
            Tag::custom("method", ["PATCH"]),
        ])
        .finalize(&keys)
        .unwrap();
    let mut stalled =
        std::net::TcpStream::connect(origin.strip_prefix("http://").unwrap()).unwrap();
    write!(
        stalled,
        "PATCH /admin/api/settings HTTP/1.1\r\nHost: almond\r\nContent-Length: 100\r\nAuthorization: Nostr {}\r\n\r\n{{",
        STANDARD.encode(serde_json::to_vec(&event).unwrap())
    )
    .unwrap();
    tokio::time::sleep(Duration::from_millis(200)).await;

    let (_, current) = request(&client, &origin, &keys, "GET", None).await;
    let change = json!({"base_revision": current["revision"], "set": {"upload_max_age": "9d"}});
    let (status, saved) = request(&client, &origin, &keys, "PATCH", Some(change)).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(saved["reloading"], true);
    let current = wait_for_running(&client, &origin, &keys, "upload_max_age", "9d").await;
    drop(stalled);

    // Valid on paper, but there is no certificate to start HTTPS with.
    let change = json!({"base_revision": current["revision"], "set": {
        "tls_enabled": "true", "upload_max_age": "10d"
    }});
    let (status, saved) = request(&client, &origin, &keys, "PATCH", Some(change)).await;
    assert_eq!(status, reqwest::StatusCode::OK);
    assert_eq!(saved["reloading"], true);
    tokio::time::sleep(Duration::from_millis(300)).await;
    let restored = wait_for_running(&client, &origin, &keys, "upload_max_age", "9d").await;
    assert_eq!(restored["revision"], current["revision"]);
    assert_eq!(restored["settings"]["tls_enabled"]["saved"], "false");

    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}

/// The path an operator takes from container variables to the console.
#[tokio::test]
async fn removed_variables_live_on_in_the_managed_file() {
    let root = std::env::temp_dir().join(format!("almond-adopt-{}", uuid::Uuid::new_v4()));
    std::fs::create_dir_all(&root).unwrap();
    let keys = Keys::generate();
    let client = reqwest::Client::new();
    let launch = |vars: &[(&str, &str)]| {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap().to_string();
        drop(listener);
        let origin = format!("http://{address}");
        let child = Command::new(env!("CARGO_BIN_EXE_almond"))
            .env_clear()
            .current_dir(&root)
            .env("ALMOND_ADMIN_NPUBS", keys.public_key().to_bech32().unwrap())
            .env("ALMOND_BIND_ADDR", address)
            // What docker-entrypoint.sh sets.
            .env("ALMOND_DEFAULT_PUBLIC_URL", &origin)
            .env("ALMOND_DEFAULT_CLEANUP_INTERVAL", "61s")
            .envs(vars.iter().copied())
            .spawn()
            .unwrap();
        (Server(child), origin)
    };

    // A saved price without a mint cannot start; the old "off" switch wins.
    std::fs::create_dir_all(root.join("files")).unwrap();
    std::fs::write(
        root.join("files/config.json"),
        r#"{"version":1,"settings":{"cashu_paid":"upload"}}"#,
    )
    .unwrap();
    let (server, origin) = launch(&[
        ("FEATURE_PAID_UPLOAD", "false"),
        ("MAX_TOTAL_SIZE", "150"),
        ("ALMOND_METRICS_TOKEN", "hunter2"),
        // Without its paths, a kept "true" would stop the next start.
        ("ALMOND_TLS_ENABLED", "false"),
        ("ALMOND_TLS_CERT", "/run/cert.pem"),
    ]);
    let first = wait_for_running(&client, &origin, &keys, "storage_max_size", "150MiB").await;
    let fields = &first["settings"];
    assert_eq!(fields["storage_max_size"]["editable"], false);
    assert_eq!(
        fields["storage_max_size"]["set_by"],
        json!(["MAX_TOTAL_SIZE"])
    );
    assert_eq!(fields["metrics_token"]["managed"]["configured"], true);
    assert!(!first.to_string().contains("hunter2"));
    assert!(fields["tls_enabled"]["managed"].is_null());
    assert!(fields["cashu_paid"]["managed"].is_null());
    assert_eq!(fields["cashu_paid"]["editable"], false);
    assert_eq!(
        fields["cashu_paid"]["set_by"],
        json!(["FEATURE_PAID_UPLOAD"])
    );
    // Image defaults neither lock a setting nor end up in the file.
    assert_eq!(fields["cleanup_interval"]["running"], "61s");
    assert_eq!(fields["cleanup_interval"]["default"], "61s");
    assert_eq!(fields["cleanup_interval"]["editable"], true);
    assert!(fields["cleanup_interval"]["managed"].is_null());
    assert_eq!(fields["public_url"]["editable"], true);
    drop(server);

    let (server, origin) = launch(&[]);
    let second = wait_for_running(&client, &origin, &keys, "storage_max_size", "150MiB").await;
    let fields = &second["settings"];
    assert_eq!(fields["storage_max_size"]["running_source"], "managed");
    assert_eq!(fields["storage_max_size"]["editable"], true);
    assert_eq!(fields["metrics_token"]["running"]["configured"], true);
    assert_eq!(second["revision"], first["revision"]);
    drop(server);
    std::fs::remove_dir_all(root).unwrap();
}
