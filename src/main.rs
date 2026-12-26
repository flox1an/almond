//! The standalone almond server: every process-wide concern (allocator,
//! config file and env, tracing, crypto provider, TLS files, signals,
//! listener, and in-process reload loop) lives here; the library only builds
//! state and routers.

#![allow(clippy::let_underscore_must_use)]

use std::{sync::Arc, time::Duration};

use almond::{admin::AdminState, config, models::AppState, tls, Config};
use axum_server::tls_rustls::RustlsConfig;
use tokio::signal;
use tracing::{error, info, warn};

#[global_allocator]
static GLOBAL: mimalloc::MiMalloc = mimalloc::MiMalloc;

/// How long open transfers may continue once a reload has been requested.
const RELOAD_GRACE_PERIOD: Duration = Duration::from_secs(5);

fn exit_config_error(error: &config::ConfigError) -> ! {
    eprintln!("{}", error.cli_message());
    std::process::exit(2);
}

fn main() {
    // Config file and deprecated names go into the process environment, so
    // this must happen before the tokio runtime starts any thread.
    let legacy_warnings = match config::load_env_file() {
        Ok(warnings) => warnings,
        Err(error) => exit_config_error(&error),
    };

    // Parse and validate configuration — boot errors exit here.
    let cfg = match Config::load() {
        Ok(cfg) => cfg,
        Err(error) => exit_config_error(&error),
    };

    if cfg.check_config {
        for warning in &legacy_warnings {
            eprintln!("warning: {warning}");
        }
        println!("Configuration OK");
        return;
    }
    if cfg.print_config {
        for warning in &legacy_warnings {
            eprintln!("warning: {warning}");
        }
        print!("{}", cfg.render_effective_config());
        return;
    }

    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    for warning in legacy_warnings {
        warn!("⚠️ {warning}");
    }

    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .expect("Failed to build tokio runtime")
        .block_on(run(cfg));
}

async fn run(mut cfg: Config) {
    // Install default crypto provider for rustls (required for HTTPS)
    let _ = rustls::crypto::aws_lc_rs::default_provider().install_default();

    // Spawn a task to handle shutdown signals - exit immediately when received
    tokio::spawn(async move {
        let ctrl_c = async {
            signal::ctrl_c()
                .await
                .expect("failed to install Ctrl+C handler");
        };

        #[cfg(unix)]
        let terminate = async {
            signal::unix::signal(signal::unix::SignalKind::terminate())
                .expect("failed to install SIGTERM handler")
                .recv()
                .await;
        };

        #[cfg(not(unix))]
        let terminate = std::future::pending::<()>();

        tokio::select! {
            () = ctrl_c => {
                info!("🛑 Received SIGINT (Ctrl+C) - exiting immediately");
                std::process::exit(0);
            },
            () = terminate => {
                info!("🛑 Received SIGTERM - exiting immediately");
                std::process::exit(0);
            },
        }
    });

    // Administrative state of the last configuration that started, kept only to
    // undo a managed change the server cannot start with.
    let mut last_good: Option<(Config, Arc<AdminState>)> = None;

    loop {
        let (state, tls_config) = match start(&cfg).await {
            Ok(started) => started,
            Err(error) => {
                error!("❌ Startup failed: {error}");
                let Some((previous, admin)) = last_good.take() else {
                    std::process::exit(1);
                };
                if let Err(error) = admin.restore_running_settings().await {
                    error!("❌ Failed to roll back managed settings: {error}");
                }
                warn!("↩️ Rolled back to the previous configuration");
                cfg = previous;
                continue;
            }
        };
        last_good = Some((cfg.clone(), Arc::clone(&state.admin)));

        match state.admin.adopt_deployment_settings().await {
            Ok(names) if !names.is_empty() => info!(
                "💾 Copied to config.json, used once they are no longer set outside: {}",
                names.join(", ")
            ),
            Ok(_) => {}
            Err(error) => warn!("⚠️ Could not copy settings to config.json: {error}"),
        }

        state.admin.enable_auto_reload();
        if let Some(token) = state.admin.setup_token().await {
            let admin_url = format!("{}/admin/", state.public_url.trim_end_matches('/'));
            info!("🔑 First-run admin setup required");
            info!("🔑 Open {admin_url} and claim admin access with token: {token}");
        } else if !cfg.admin_enabled {
            info!("🔒 Admin UI and REST API disabled (headless mode)");
        }

        // Named binding: dropping the set aborts every background job on reload.
        let tasks = almond::spawn_background_tasks(&state);
        let reload = state.admin.reload_notifier();
        let shutdown = state.shutdown.clone();
        let app = almond::create_app(state.clone())
            .merge(almond::standalone_extras(state))
            .into_make_service();

        let addr = cfg.bind_addr;
        let listener = match std::net::TcpListener::bind(addr) {
            Ok(listener) => listener,
            Err(error) => {
                error!("❌ Failed to bind to {addr}: {error}");
                std::process::exit(1);
            }
        };

        // Open transfers get a grace period and are then cut off: a stalled
        // download must not hold up a reload, and an upload must not finish
        // into the index that is about to be replaced.
        let handle = axum_server::Handle::new();
        let shutdown_handle = handle.clone();
        let reload_task = tokio::spawn(async move {
            reload.notified().await;
            shutdown_handle.graceful_shutdown(Some(RELOAD_GRACE_PERIOD));
        });

        let served = if let Some(tls_config) = tls_config {
            info!("🎧 blossom server listening on https://{addr}");
            match axum_server::from_tcp_rustls(listener, tls_config) {
                Ok(server) => server.handle(handle).serve(app).await,
                Err(error) => Err(error),
            }
        } else {
            info!("🎧 blossom server listening on http://{addr}");
            match axum_server::from_tcp(listener) {
                Ok(server) => server.handle(handle).serve(app).await,
                Err(error) => Err(error),
            }
        };
        reload_task.abort();
        if let Err(error) = served {
            error!("❌ Server error: {error}");
            std::process::exit(1);
        }

        shutdown.cancel();
        drop(tasks);
        info!("🔄 Reloading Almond configuration...");
        match almond::admin::reload_config(&cfg) {
            Ok(reloaded) => cfg = reloaded,
            Err(e) => {
                error!("❌ Failed to reload configuration, keeping previous settings: {e}");
            }
        }
    }
}

/// Everything that can fail because of the configuration, before listening.
async fn start(
    cfg: &Config,
) -> Result<(AppState, Option<RustlsConfig>), Box<dyn std::error::Error + Send + Sync>> {
    let tls_config = if cfg.tls_enabled {
        info!("🔐 HTTPS enabled");
        tls::ensure_tls_certificates(&cfg.tls_cert, &cfg.tls_key, cfg.tls_self_signed)
            .map_err(|e| format!("Failed to setup TLS certificates: {e}"))?;
        Some(
            tls::load_tls_config(&cfg.tls_cert, &cfg.tls_key)
                .await
                .map_err(|e| format!("Failed to load TLS configuration: {e}"))?,
        )
    } else {
        info!("⚠️  HTTPS disabled - running in HTTP mode");
        None
    };
    Ok((almond::build_state(cfg).await?, tls_config))
}
