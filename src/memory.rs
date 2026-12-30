use std::{sync::Arc, time::Duration};

use crate::cache::CacheStore;

/// Aggressively return freed heap pages back to the OS kernel.
///
/// With `mimalloc` as the global allocator, `mi_collect(true)` purges unused
/// segments across all heaps (works on Linux, macOS, and Windows).
pub fn reclaim_heap_memory() {
    // SAFETY: `mi_collect` is thread-safe and has no preconditions.
    unsafe {
        libmimalloc_sys::mi_collect(true);
    }
}

/// Periodically unload idle cache state and purge freed heap pages back to
/// the OS once no cache/object activity has occurred for `idle_unload_secs`.
pub async fn run_idle_reclaimer(
    cache: Arc<dyn CacheStore>,
    idle_unload_secs: u64,
) {
    if idle_unload_secs == 0 {
        return;
    }
    let idle_for = Duration::from_secs(idle_unload_secs);
    let check_every = Duration::from_secs(idle_unload_secs.clamp(5, 30));
    let mut interval = tokio::time::interval(check_every);
    // Skip the immediate startup tick.
    interval.tick().await;

    loop {
        interval.tick().await;
        if cache.reclaim_if_idle(idle_for) {
            reclaim_heap_memory();
            tracing::info!(
                idle_unload_secs,
                "unloaded idle redb cache and reclaimed memory"
            );
        }
    }
}
