// SPDX-License-Identifier: GPL-3.0-or-later
//! UniFFI surface for the Android app. The only crate Kotlin sees.

use std::future::Future;
use std::sync::Arc;

use podist_core::net::{Http, NetError};
use tokio::runtime::{Handle, Runtime};

#[cfg(target_os = "android")]
mod android_init;

uniffi::setup_scaffolding!();

/// The podist version.
#[uniffi::export]
#[must_use]
pub fn version() -> String {
    podist_core::version().to_owned()
}

/// Settings Kotlin passes to [`App::new`]. Fields are added as features need them (01).
#[derive(Debug, uniffi::Record)]
pub struct AppConfig {
    pub user_agent: String,
}

/// The one error type Kotlin sees (01). Flat: Kotlin gets one exception class per kind,
/// with the `Display` text, which is safe to show to the user, as its `message`.
#[derive(Debug, thiserror::Error, uniffi::Error)]
#[uniffi(flat_error)]
pub enum AppError {
    #[error("{0}")]
    Network(String),
    #[error("internal error: {0}")]
    Internal(String),
}

impl From<NetError> for AppError {
    fn from(e: NetError) -> Self {
        Self::Network(e.to_string())
    }
}

/// The app's Rust side: created once in `Application.onCreate` and shared (01).
#[derive(Debug, uniffi::Object)]
pub struct App {
    /// Core's async work runs here (01 threads). Exported async functions only await a
    /// handle, so Kotlin can call them from any thread, the UI thread included, without
    /// network or TLS work (which can call back into Java) running on it.
    handle: Handle,
    /// Owned only so `Drop` can shut it down without blocking.
    runtime: Option<Runtime>,
    http: Http,
}

impl Drop for App {
    /// Kotlin may release `App` on any thread; never block it waiting for workers.
    fn drop(&mut self) {
        if let Some(runtime) = self.runtime.take() {
            runtime.shutdown_background();
        }
    }
}

#[uniffi::export]
impl App {
    /// # Errors
    /// Returns [`AppError`] if the HTTP client can't be built.
    #[uniffi::constructor]
    #[expect(
        clippy::needless_pass_by_value,
        reason = "UniFFI passes records by value"
    )]
    pub fn new(config: AppConfig) -> Result<Arc<Self>, AppError> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .thread_name("podist-core")
            .enable_all()
            .build()
            .map_err(|e| AppError::Internal(format!("can't start runtime: {e}")))?;
        Ok(Arc::new(Self {
            handle: runtime.handle().clone(),
            runtime: Some(runtime),
            http: Http::new(&config.user_agent)?,
        }))
    }

    /// M0 check that TLS works on the device: GET `url` and return the HTTP status code.
    ///
    /// # Errors
    /// Returns [`AppError::Network`] on connection or TLS failure.
    pub async fn http_status(&self, url: String) -> Result<u16, AppError> {
        let http = self.http.clone();
        self.run(async move { Ok(http.status(&url).await?) }).await
    }
}

impl App {
    /// Runs `work` on the core runtime and waits for it.
    async fn run<T, F>(&self, work: F) -> Result<T, AppError>
    where
        T: Send + 'static,
        F: Future<Output = Result<T, AppError>> + Send + 'static,
    {
        self.handle
            .spawn(work)
            .await
            .map_err(|e| AppError::Internal(format!("task failed: {e}")))?
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn app() -> Arc<App> {
        App::new(AppConfig {
            user_agent: "podist-test".into(),
        })
        .unwrap()
    }

    #[test]
    fn version_comes_from_core() {
        assert_eq!(version(), podist_core::version());
    }

    #[tokio::test]
    async fn http_status_returns_code() {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let mut buf = [0u8; 4096];
            let _ = sock.read(&mut buf).await.unwrap();
            sock.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await
                .unwrap();
        });
        assert_eq!(app().http_status(url).await.unwrap(), 200);
    }

    #[tokio::test]
    async fn work_runs_on_the_core_runtime() {
        let name = app()
            .run(async { Ok(std::thread::current().name().map(str::to_owned)) })
            .await
            .unwrap();
        assert_eq!(name.as_deref(), Some("podist-core"));
    }

    #[tokio::test]
    async fn panicking_work_is_an_internal_error() {
        let err = app()
            .run::<(), _>(async { panic!("boom") })
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Internal(m) if m.starts_with("task failed: ")),
            "{err}"
        );
        assert!(err.to_string().starts_with("internal error: "), "{err}");
    }

    #[tokio::test]
    async fn network_failure_maps_to_app_error() {
        let closed = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap();
        let err = app()
            .http_status(format!("http://{closed}/"))
            .await
            .unwrap_err();
        assert!(
            matches!(&err, AppError::Network(m) if m.starts_with("network error: ")),
            "{err:?}"
        );
        // Flat error: Kotlin's exception message is exactly this Display text.
        assert!(err.to_string().starts_with("network error: "), "{err}");
    }
}
