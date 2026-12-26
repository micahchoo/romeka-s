//! Binding the socket, the shutdown signal, and the two entry points.
//!
//! [`serve`] keeps the signature `omeka-cli` calls; [`serve_with_config`] reads
//! the whole config and installs the log subscriber. Both stop on SIGTERM or
//! SIGINT: axum stops accepting connections, gives the in-flight requests one
//! request timeout to finish, and the future resolves.

use std::future::Future;
use std::net::SocketAddr;

use omeka_api::jsonld::BaseUrl;
use omeka_db::DbPool;
use tokio::net::TcpListener;

use crate::config::Config;
use crate::logging::init_logging;
use crate::{FILES_ROOT, Services, file_store};

/// Bind `addr` and serve until the process stops.
///
/// The host, the port and the base URL come from the caller. Everything else
/// (the log level, the body cap, the request timeout) comes from the file and
/// the environment, through [`Config::load`].
///
/// # Errors
/// An [`std::io::Error`] when the config cannot be loaded, the address cannot be
/// bound, or the server fails.
pub async fn serve(
    addr: SocketAddr,
    pool: impl Into<DbPool>,
    base: BaseUrl,
) -> std::io::Result<()> {
    let mut config = Config::load().map_err(std::io::Error::other)?;
    config.set_address(addr);
    config.set_base_url(base);
    serve_with_config(config, pool).await
}

/// Bind the configured address and serve until a signal arrives.
///
/// # Errors
/// An [`std::io::Error`] when the store settings are invalid, the address
/// cannot be bound or the server fails.
pub async fn serve_with_config(config: Config, pool: impl Into<DbPool>) -> std::io::Result<()> {
    let services = Services::new(file_store(FILES_ROOT).map_err(std::io::Error::other)?);
    serve_with_services(config, pool, services).await
}

/// Bind the configured address and serve with the caller's file store and
/// job runner until a signal arrives.
///
/// # Errors
/// An [`std::io::Error`] when the address cannot be bound or the server fails.
pub async fn serve_with_services(
    config: Config,
    pool: impl Into<DbPool>,
    services: Services,
) -> std::io::Result<()> {
    init_logging(config.log_level);
    let listener = TcpListener::bind((config.host.as_str(), config.port)).await?;
    tracing::info!(
        host = %config.host,
        port = config.port,
        base_url = config.base_url.as_str(),
        "listening"
    );
    serve_listener(listener, pool.into(), &config, services, shutdown_signal()).await
}

/// Serve a bound listener until `shutdown` resolves, then let the requests in hand end. They get
/// the request timeout for that and no more: a slow upload or download may need minutes, and the
/// container's runtime kills the jobs that wait for their own TERM behind it.
async fn serve_listener<F>(
    listener: TcpListener,
    pool: DbPool,
    config: &Config,
    services: Services,
    shutdown: F,
) -> std::io::Result<()>
where
    F: Future<Output = ()> + Send + 'static,
{
    let app = crate::build_router_with_services(pool, config, services);
    // The connect info is what gives a handler the socket peer, which the
    // login limit counts when no proxy header names an address.
    let (stop, stopping) = tokio::sync::oneshot::channel();
    let served = axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
    .with_graceful_shutdown(async move {
        shutdown.await;
        let _ = stop.send(());
    });
    let drain = config.request_timeout;
    tokio::select! {
        served = served.into_future() => served,
        () = async {
            // The sender goes unsent only when `served` ended, and then this must not win.
            match stopping.await {
                Ok(()) => tokio::time::sleep(drain).await,
                Err(_) => std::future::pending().await,
            }
        } => Ok(()),
    }
}

/// Resolve on SIGINT or SIGTERM, the two signals a container runtime sends.
pub async fn shutdown_signal() {
    let interrupt = async {
        let _ = tokio::signal::ctrl_c().await;
    };
    #[cfg(unix)]
    let terminate = async {
        match tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate()) {
            Ok(mut signal) => {
                signal.recv().await;
            }
            Err(_) => std::future::pending::<()>().await,
        }
    };
    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();
    tokio::select! {
        () = interrupt => {}
        () = terminate => {}
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used)]

    use super::*;
    use std::time::Duration;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn the_server_answers_until_the_shutdown_future_resolves() {
        let pool = omeka_db::open_memory().await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        let config = Config::default();
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel();
        let server = tokio::spawn(async move {
            let services = Services::new(crate::local_store(FILES_ROOT));
            serve_listener(listener, pool.into(), &config, services, async move {
                let _ = stopped.await;
            })
            .await
        });

        let answer = get(addr, "/health").await;
        assert!(
            answer.contains("200 OK"),
            "health before shutdown: {answer}"
        );

        stop.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(10), server)
            .await
            .expect("the server stops when the signal resolves")
            .expect("the server task does not panic");
        assert!(outcome.is_ok(), "the server returns cleanly: {outcome:?}");

        assert!(
            tokio::net::TcpStream::connect(addr).await.is_err(),
            "the listener is closed after shutdown"
        );
    }

    /// An upload may take minutes on a slow line. The jobs get their TERM only once the server
    /// returned, so a stop must not wait for it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_stop_does_not_wait_for_a_slow_upload() {
        let pool = omeka_db::open_memory().await.unwrap();
        omeka_db::migrate(&pool).await.unwrap();
        let key = admin_key(&pool).await;
        let config = Config {
            request_timeout: Duration::from_millis(500),
            ..Config::default()
        };
        let files = tempfile::tempdir().unwrap();
        let store = omeka_media::store::FileStore::new(files.path(), crate::FILES_URI);
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(async move {
            let services = Services::new(std::sync::Arc::new(store));
            serve_listener(listener, pool.into(), &config, services, async move {
                let _ = stopped.await;
            })
            .await
        });

        let length = 1024 * 1024 * 1024;
        let made = ask(
            addr,
            &format!(
                "POST /api/romeka/uploads?{key} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\
                 Tus-Resumable: 1.0.0\r\nUpload-Length: {length}\r\n\
                 Upload-Metadata: filename YS50eHQ=\r\n\r\n"
            ),
        )
        .await;
        let upload = made.split("location: ").nth(1).expect("a location");
        let upload = upload.lines().next().unwrap();
        let mut line = tokio::net::TcpStream::connect(addr).await.unwrap();
        let head = format!(
            "PATCH {upload}?{key} HTTP/1.1\r\nHost: localhost\r\nTus-Resumable: 1.0.0\r\n\
             Content-Type: application/offset+octet-stream\r\nUpload-Offset: 0\r\n\
             Content-Length: 60000000\r\n\r\n"
        );
        line.write_all(head.as_bytes()).await.unwrap();
        let sending = tokio::spawn(async move {
            while line.write_all(&[b'x'; 64 * 1024]).await.is_ok() {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!sending.is_finished(), "the upload outlives the timeout");

        stop.send(()).unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(10), server).await;
        sending.abort();
        let outcome = outcome.expect("the server returns while the upload still moves");
        assert!(outcome.unwrap().is_ok());
    }

    /// An administrator's API key, as the query of a request.
    async fn admin_key(pool: &sqlx::SqlitePool) -> String {
        let user = omeka_db::repos::UserRepo::new(pool)
            .create(&omeka_db::rows::NewUser {
                email: "admin@example.com".to_string(),
                name: "Admin".to_string(),
                password_hash: None,
                role: "global_admin".to_string(),
                is_active: true,
                created: None,
            })
            .await
            .unwrap();
        let (identity, credential) = ("0123456789abcdef0123456789abcdef", "made-up");
        omeka_db::repos::ApiKeyRepo::new(pool)
            .create(&omeka_db::rows::NewApiKey {
                id: identity.to_string(),
                owner_id: user.id,
                label: "test".to_string(),
                credential_hash: bcrypt::hash(credential, 4).unwrap(),
                last_ip: None,
                last_accessed: None,
                created: None,
            })
            .await
            .unwrap();
        format!("key_identity={identity}&key_credential={credential}")
    }

    async fn get(addr: SocketAddr, path: &str) -> String {
        let request =
            format!("GET {path} HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
        ask(addr, &request).await
    }

    async fn ask(addr: SocketAddr, request: &str) -> String {
        let mut stream = tokio::net::TcpStream::connect(addr).await.unwrap();
        stream.write_all(request.as_bytes()).await.unwrap();
        let mut response = String::new();
        stream.read_to_string(&mut response).await.unwrap();
        response
    }
}
