use openlang_core::{Error, Result};

/// Runs blocking work off the main thread.
pub async fn background<T: Send + 'static>(
    f: impl FnOnce() -> Result<T> + Send + 'static,
) -> Result<T> {
    tauri::async_runtime::spawn_blocking(f)
        .await
        .unwrap_or_else(|e| Err(Error::Provider(e.to_string())))
}
