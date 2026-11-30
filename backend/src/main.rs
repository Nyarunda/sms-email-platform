//! ============================================================================
//! SMS & EMAIL PLATFORM — ENTRY POINT
//!
//! `main()` does six things, in order:
//!   1. Load settings (from environment variables / the .env file)
//!   2. Connect to PostgreSQL and create tables if needed
//!   3. Start the background workers (senders, balance alerts, maintenance)
//!   4. Start TWO web servers:
//!      - the PUBLIC API for clients        (BIND_ADDRESS, e.g. 0.0.0.0:8080)
//!      - the ADMIN API for us, kept private (ADMIN_BIND_ADDRESS, 127.0.0.1:8081)
//!   5. When asked to stop (Ctrl+C or a deploy), finish current work
//!   6. Exit cleanly
//!
//! ============================================================================

use std::net::SocketAddr;
use std::time::Duration;

use sqlx::postgres::PgPoolOptions;
use tokio::net::TcpListener;
use tokio::sync::watch;
use tracing::info;
use tracing_subscriber::EnvFilter;

use sms_email_platform::config::Config;
use sms_email_platform::models::Channel;
use sms_email_platform::routes::topups;
use sms_email_platform::{alerts, routes, scheduler, security, webhooks, worker, AppState};

#[tokio::main]
async fn main() -> Result<(), Box<dyn std::error::Error>> {
    // ---- 1. Settings and logging -------------------------------------------
    dotenvy::dotenv().ok();
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info")),
        )
        .init();

    let config = Config::from_env()?;

    // ---- 2. Database --------------------------------------------------------
    // Use `?sslmode=require` in DATABASE_URL in production so database traffic is encrypted.
    let db = PgPoolOptions::new()
        .max_connections(config.db_max_connections)
        .acquire_timeout(Duration::from_secs(5))
        .connect(&config.database_url)
        .await?;
    sqlx::migrate!("./migrations").run(&db).await?;
    info!("database ready");

    // First run: create the platform owner if there are no staff yet.
    if let (Some(email), Some(password)) = (
        &config.bootstrap_owner_email,
        &config.bootstrap_owner_password,
    ) {
        if routes::staff::bootstrap_owner(&db, email, password)
            .await
            .map_err(|e| format!("could not create the first owner: {e}"))?
        {
            info!("created the first owner account ({email}). Remove BOOTSTRAP_OWNER_* from the environment now.");
        }
    }

    let state = AppState::new(db, config).await;

    // ---- 3. Background tasks ------------------------------------------------
    // A "watch channel" is like a light switch everyone can look at. When we
    // flip it to `true`, every task finishes what it's doing and stops.
    let (stop_tx, stop_rx) = watch::channel(false);
    let mut background = Vec::new();

    // Several workers per channel = more messages sent in parallel.
    for _ in 0..state.config.workers_per_channel {
        background.push(tokio::spawn(worker::run(
            state.clone(),
            Channel::Sms,
            stop_rx.clone(),
        )));
        background.push(tokio::spawn(worker::run(
            state.clone(),
            Channel::Email,
            stop_rx.clone(),
        )));
        background.push(tokio::spawn(worker::run(
            state.clone(),
            Channel::Whatsapp,
            stop_rx.clone(),
        )));
    }
    background.push(tokio::spawn(alerts::run(state.clone(), stop_rx.clone())));
    background.push(tokio::spawn(topups::run_reconciler(
        state.clone(),
        stop_rx.clone(),
    )));
    background.push(tokio::spawn(security::run_maintenance(
        state.clone(),
        stop_rx.clone(),
    )));
    background.push(tokio::spawn(scheduler::run(state.clone(), stop_rx.clone())));
    background.push(tokio::spawn(
        sms_email_platform::routes::payments::run_reconciler(state.clone(), stop_rx.clone()),
    ));
    background.push(tokio::spawn(webhooks::run(state.clone(), stop_rx.clone())));
    // SMTP submission for software that sends email by SMTP (off unless
    // configured). It refuses to start without a TLS certificate.
    if !state.config.smtp_bind_address.is_empty() {
        let tls = sms_email_platform::smtp::load_tls(
            &state.config.smtp_tls_cert_path,
            &state.config.smtp_tls_key_path,
        )
        .map_err(|why| format!("SMTP: {why} (set SMTP_TLS_CERT_PATH and SMTP_TLS_KEY_PATH)"))?;
        let listener = TcpListener::bind(&state.config.smtp_bind_address).await?;
        background.push(tokio::spawn(sms_email_platform::smtp::serve(
            listener,
            state.clone(),
            tls,
            sms_email_platform::smtp::Settings {
                hostname: state.config.smtp_hostname.clone(),
                max_message_bytes: state.config.smtp_max_message_bytes,
            },
            stop_rx.clone(),
        )));
    }
    // SMPP for companies whose software speaks it (off unless configured).
    if !state.config.smpp_bind_address.is_empty() {
        let listener = TcpListener::bind(&state.config.smpp_bind_address).await?;
        background.push(tokio::spawn(sms_email_platform::smpp::serve(
            listener,
            state.clone(),
            stop_rx.clone(),
        )));
    }

    // ---- 4. Web servers -----------------------------------------------------
    let public_listener = TcpListener::bind(&state.config.bind_address).await?;
    let admin_listener = TcpListener::bind(&state.config.admin_bind_address).await?;
    info!("public API on http://{}", state.config.bind_address);
    info!(
        "admin API on http://{} (keep this private!)",
        state.config.admin_bind_address
    );

    tokio::spawn(async move {
        wait_for_stop_signal().await;
        info!("stop signal received — finishing current work, please wait...");
        let _ = stop_tx.send(true);
    });

    // `into_make_service_with_connect_info` lets handlers see the caller's IP
    // address (needed for blocking API-key guessing).
    let mut public_stop = stop_rx.clone();
    let public_server = axum::serve(
        public_listener,
        routes::public_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = public_stop.changed().await;
    });

    let mut admin_stop = stop_rx.clone();
    let admin_server = axum::serve(
        admin_listener,
        routes::admin_router(state.clone()).into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        let _ = admin_stop.changed().await;
    });

    // Run both servers until both have stopped.
    let (public_result, admin_result) = tokio::join!(public_server, admin_server);
    public_result?;
    admin_result?;

    // ---- 5. Let workers finish the messages they are sending ---------------
    for task in background {
        let _ = task.await;
    }
    info!("stopped cleanly");
    Ok(())
}

/// Waits until the operating system asks us to stop.
/// - Ctrl+C in a terminal sends "SIGINT".
/// - Docker, Kubernetes and systemd send "SIGTERM" during deploys.
async fn wait_for_stop_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to listen for Ctrl+C");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to listen for SIGTERM")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        _ = ctrl_c => {},
        _ = terminate => {},
    }
}
