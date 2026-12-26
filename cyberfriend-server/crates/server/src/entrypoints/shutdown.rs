//! Being asked to stop.
use tokio::signal::unix::{SignalKind, signal};

/// Returns once the process is asked to stop, by an interrupt or by whoever runs the container.
///
/// The first process of a container gets no default handling: without this a stop would be ignored
/// until it is killed.
pub async fn requested() -> std::io::Result<()> {
    let mut terminate = signal(SignalKind::terminate())?;
    tokio::select! {
        _ = terminate.recv() => Ok(()),
        interrupted = tokio::signal::ctrl_c() => interrupted,
    }
}
