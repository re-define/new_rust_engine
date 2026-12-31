//! Backend-agnostic 3-queue vector-clock verification of the compiled queue schedule
//! and resource manifest (zero `engine-rhi-vulkan` dependencies).
use super::{batches::BatchPlan, plan::GpuPlan, *};
use anyhow::{Result, ensure};
use engine_core::system_graph::Dependencies;

fn queue_id(queue: RhiQueueKind) -> usize {
    match queue {
        RhiQueueKind::Graphics => 0,
        RhiQueueKind::AsyncCompute => 1,
        RhiQueueKind::Transfer => 2,
    }
}

/// Each entry is the last completed submission on each of the 3 hardware queues (index + 1).
/// Same-queue FIFO order and explicit timeline waits are the only sources of visibility.
fn verify_waits(batches: &[BatchPlan], deps: &Dependencies, n: usize) -> Result<()> {
    let mut clocks = Vec::<[usize; 3]>::with_capacity(batches.len());
    let mut state = [[0usize; 3]; 3];
    let mut owners = vec![None; n];
    for (index, batch) in batches.iter().enumerate() {
        let q = queue_id(batch.queue);
        let mut seen = state[q];
        for &(source, stage) in &batch.wait_batches {
            ensure!(
                source < index && batches[source].needs_signal && !stage.is_empty(),
                "GPU batch {index} waits on invalid signal from {source}"
            );
            for (a, b) in seen.iter_mut().zip(clocks[source]) {
                *a = (*a).max(b)
            }
        }
        for &pass in &batch.pass_indices {
            ensure!(
                pass < n && owners[pass].is_none(),
                "duplicate or invalid GPU system {pass}"
            );
            for &producer in deps.predecessors(pass) {
                let Some((queue, signal)) = owners[producer] else {
                    anyhow::bail!("GPU system {pass} scheduled before dependency {producer}")
                };
                ensure!(
                    signal == index + 1 || seen[queue] >= signal,
                    "GPU system {pass} (batch {index}) missing wait for system {producer} (batch {})",
                    signal - 1
                );
            }
            owners[pass] = Some((q, index + 1));
        }
        seen[q] = index + 1;
        state[q] = seen;
        clocks.push(seen);
    }
    ensure!(
        owners.iter().all(Option::is_some),
        "GPU plan missed a live system"
    );
    Ok(())
}

impl GpuSystemGraph {
    pub fn validate_resources(&mut self, resources: Option<Box<dyn ResourceAuditFrame>>) {
        self.resources = resources;
    }

    pub fn resources_mut(&mut self) -> Option<&mut (dyn ResourceAuditFrame + 'static)> {
        self.resources.as_deref_mut()
    }

    pub(super) fn manifest(&mut self, plan: &GpuPlan) -> Result<()> {
        // The final graphics join alone cannot prove the order of intermediate DMA and
        // compute batches. Check mixed offload plans even when handle auditing is disabled.
        if self.resources.is_some() || (plan.async_count != 0 && plan.transfer_count != 0) {
            verify_waits(&plan.batches, &plan.dependencies, plan.systems.len())?;
        }
        let Some(frame) = &mut self.resources else {
            return Ok(());
        };
        for batch in &plan.batches {
            let queue = match batch.queue {
                RhiQueueKind::Graphics => "Graphics",
                RhiQueueKind::AsyncCompute => "Compute",
                RhiQueueKind::Transfer => "Transfer",
            };
            for &i in &batch.pass_indices {
                let sys = &plan.systems[i];
                let site = ResourceSiteDesc::new(sys.group, sys.name, queue);
                for access in sys.image_slice(&self.pass_images) {
                    let image = self.images[access.id.0 as usize].res;
                    frame.audit_image(image.image, site, access.usage.is_write())?;
                }
                for br in sys.buffer_slice(&self.pass_buffers) {
                    frame.audit_buffer(
                        self.buffers[br.id.0 as usize].handle,
                        site,
                        br.usage.is_write(),
                    )?;
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn consumer_needs_a_real_cross_queue_path() -> Result<()> {
        use RhiQueueKind::*;
        let batch = |queue, id| BatchPlan {
            queue,
            pass_indices: vec![id],
            needs_signal: true,
            wait_batches: vec![],
            epilogue_read_buffers: vec![],
            epilogue_read_images: vec![],
        };
        let mut deps = Dependencies::new(4);
        deps.add(0, 1);
        deps.add(1, 3);
        let mut batches = vec![
            batch(Graphics, 0),
            batch(AsyncCompute, 1),
            batch(Graphics, 2),
            batch(Graphics, 3),
        ];
        let stage = StageFlags::ALL_COMMANDS;
        batches[1].wait_batches.push((0, stage));
        assert!(
            verify_waits(&batches, &deps, 4)
                .unwrap_err()
                .to_string()
                .contains("missing wait")
        );
        batches[2].wait_batches.push((1, stage));
        verify_waits(&batches, &deps, 4)?;
        batches[1].needs_signal = false;
        assert!(verify_waits(&batches, &deps, 4).is_err());
        Ok(())
    }
}
