// ============================================================================
// runtime.rs — ONE shared async runtime for all blocking pipeline work.
//
// The old code created a brand-new Tokio runtime for every research / video /
// publish call, and one Telegram command called them from INSIDE an already
// running async task — which panics ("cannot start a runtime from within a
// runtime"). Now:
//   * `block_on` uses the single shared runtime (call it from plain threads
//     such as the scheduler thread or a spawn_blocking task),
//   * `spawn_blocking` is the safe way to run pipeline work from async code.
// ============================================================================

use std::future::Future;
use std::sync::OnceLock;
use tokio::runtime::Runtime;

fn rt() -> &'static Runtime {
    static RT: OnceLock<Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()
            .expect("failed to start async runtime")
    })
}

/// Run a future to completion. Must NOT be called from inside async code.
pub fn block_on<F: Future>(fut: F) -> F::Output {
    rt().block_on(fut)
}

/// Run blocking pipeline work from async code without blocking the executor.
pub fn spawn_blocking<F, T>(f: F) -> tokio::task::JoinHandle<T>
where
    F: FnOnce() -> T + Send + 'static,
    T: Send + 'static,
{
    rt().spawn_blocking(f)
}

/// A reqwest client with sane timeouts (the old `Client::new()` had none, so a
/// stuck connection could freeze the whole pipeline forever).
pub fn http_client() -> reqwest::Client {
    reqwest::Client::builder()
        .connect_timeout(std::time::Duration::from_secs(15))
        .timeout(std::time::Duration::from_secs(120))
        .build()
        .unwrap_or_else(|_| reqwest::Client::new())
}

/// Start a long-running async task (like the Telegram poller) on the shared runtime.
pub fn spawn<F>(fut: F) -> tokio::task::JoinHandle<F::Output>
where
    F: Future + Send + 'static,
    F::Output: Send + 'static,
{
    rt().spawn(fut)
}
