pub use engine_telemetry::DeletionStats;
use std::sync::Mutex;

#[derive(Default)]
struct Deletions {
    items: Vec<(u64, Box<dyn Send + 'static>)>,
    drained_total: u64,
}

/// Timeline-gated deferred deletion queue owned by the RHI Thread.
/// Prevents GPU use-after-free when destroying buffers, images, or pipelines.
#[derive(Default)]
pub struct DeferredDeletionQueue {
    queue: Mutex<Deletions>,
}

impl DeferredDeletionQueue {
    pub fn push<T: Send + 'static>(&self, retire_timeline: u64, resource: T) {
        self.queue
            .lock()
            .unwrap()
            .items
            .push((retire_timeline, Box::new(resource)));
    }

    pub fn stats(&self) -> DeletionStats {
        let queue = self.queue.lock().unwrap();
        DeletionStats {
            pending: queue.items.len(),
            drained_total: queue.drained_total,
        }
    }

    pub fn collect(&self, completed_timeline: u64) -> usize {
        // Dropping a resource may acquire the device allocator lock or queue
        // another retirement. Release the queue lock before running destructors.
        let mut queue = self.queue.lock().unwrap();
        let retired: Vec<_> = queue
            .items
            .extract_if(.., |(tl, _)| *tl <= completed_timeline)
            .collect();
        queue.drained_total += retired.len() as u64;
        drop(queue);
        retired.len()
    }
}
