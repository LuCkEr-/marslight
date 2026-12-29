//! Work that can take minutes, away from the few threads that GPUI shares.

/// Run work that can take minutes on a thread of its own. The shared pool has
/// few threads, and an attempt that nobody waits for any more keeps its thread
/// until the computer answers. Returns `None` if the work could not run.
pub(super) async fn on_own_thread<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Option<T> {
    let (sender, result) = smol::channel::bounded(1);
    std::thread::Builder::new()
        .name("marslight-host".into())
        .spawn(move || {
            let _ = sender.try_send(work());
        })
        .ok()?;
    result.recv().await.ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn work_on_its_own_thread_reports_back_or_reports_nothing() {
        assert_eq!(smol::block_on(on_own_thread(|| 7)), Some(7));
        let failed = on_own_thread(|| -> u32 { std::panic::resume_unwind(Box::new(())) });
        assert_eq!(smol::block_on(failed), None);
    }
}
