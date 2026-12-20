//! Lower the queue plan to Vulkan barriers, events and merged RHI commands.

mod buffers;
mod finalize;
mod images;

use super::plan::GpuPlan;
use super::*;
use images::{AliasOccupant, SplitEvents};

#[derive(Default)]
struct LowerMetrics {
    generated_image_barriers: usize,
    generated_buffer_barriers: usize,
    generated_aliasing_barriers: usize,
    merged_read_barriers_saved: usize,
    split_barrier_events: usize,
    merged_render_passes: usize,
}

impl GpuSystemGraph {
    pub(super) fn lower(
        mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
        plan: GpuPlan,
        graph: Option<Arc<RenderGraphCapture>>,
    ) -> (RhiFramePacket, RdgCompileReport) {
        let GpuPlan {
            total,
            systems: surviving,
            batches: batch_plans,
            async_count,
            cross_queue_fences,
            ..
        } = plan;
        let executed = surviving.len();
        let mut surviving_opt: Vec<Option<GpuSystem>> = surviving.into_iter().map(Some).collect();
        let mut metrics = LowerMetrics::default();
        let mut alias_occupants: Vec<AliasOccupant> = Vec::new();

        let last_gfx_batch_idx = batch_plans
            .iter()
            .rposition(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap_or(0);

        let mut compiled_batches: Vec<RhiSubmitBatch> = Vec::with_capacity(batch_plans.len());

        for (b_idx, bplan) in batch_plans.iter().enumerate() {
            let queue = bplan.queue;
            let num_local = bplan.pass_indices.len();
            let mut local_compiled: Vec<CompiledPassSubmit> = Vec::with_capacity(num_local);
            let mut splits = SplitEvents::new(num_local);

            for (local_pos, &pi) in bplan.pass_indices.iter().enumerate() {
                let pass = surviving_opt[pi]
                    .take()
                    .expect("each surviving pass scheduled once");
                let mut barriers = BarrierPlan::default();

                // 5A. Per-Subresource Image Barriers + Read->Read Elision + Transient Aliasing Handoff
                images::lower_image_accesses(
                    &mut self.images,
                    &pass.image_accesses,
                    queue,
                    b_idx,
                    local_pos,
                    self.enable_split_barriers,
                    &mut alias_occupants,
                    &mut splits,
                    &mut barriers,
                    &mut metrics,
                );

                // 5B. First-Class Automatic Buffer Barriers + Vulkan 1.3 Memory-Model Read->Read Elision!
                buffers::lower_buffer_accesses(
                    &mut self.buffers,
                    &pass.buffer_accesses,
                    queue,
                    b_idx,
                    local_pos,
                    &mut barriers,
                    &mut metrics,
                );

                // 5C. Emit CompiledPassSubmit
                let compiled = finalize::lower_command(&self.images, &self.buffers, pass, barriers);
                local_compiled.push(compiled);
            }

            // 5D. Splice Split Barriers & perform Automatic RenderPass Merging (`MergeRenderPasses`)
            let mut batch_passes =
                finalize::splice_and_merge_passes(queue, local_compiled, &mut splits, &mut metrics);

            // 5E. Cross-Queue Epilogue Transitions (before Fork/Join Timeline Signal!)
            finalize::emit_cross_queue_epilogue(
                &mut self.images,
                &mut self.buffers,
                bplan,
                b_idx,
                queue,
                &mut batch_passes,
                &mut metrics,
            );

            // 5F. Frame-End External Output Final Transitions (on the last Graphics batch)
            if b_idx == last_gfx_batch_idx {
                finalize::emit_external_final_transitions(
                    &mut self.images,
                    &self.external_final_usages,
                    b_idx,
                    &mut batch_passes,
                    &mut metrics,
                );
            }

            compiled_batches.push(RhiSubmitBatch {
                queue,
                passes: batch_passes,
                wait_batches: bplan.wait_batches.clone(),
                needs_signal: bplan.needs_signal,
                used_split_events: splits.next_event_idx,
            });
        }

        let generated_barriers = metrics.generated_image_barriers
            + metrics.generated_buffer_barriers
            + metrics.generated_aliasing_barriers;
        let submit_batches = compiled_batches.len();

        let report = RdgCompileReport {
            graph,
            total_declared_passes: total,
            executed_passes: executed,
            culled_dead_passes: total - executed,
            generated_barriers,
            generated_image_barriers: metrics.generated_image_barriers,
            generated_buffer_barriers: metrics.generated_buffer_barriers,
            generated_aliasing_barriers: metrics.generated_aliasing_barriers,
            merged_read_barriers_saved: metrics.merged_read_barriers_saved,
            split_barrier_events: metrics.split_barrier_events,
            merged_render_passes: metrics.merged_render_passes,
            async_compute_passes: async_count,
            cross_queue_forks: cross_queue_fences.fork_count(),
            cross_queue_joins: cross_queue_fences.join_count(),
            submit_batches,
            transient_heap_saved_bytes: self.transient_saved_bytes,
        };
        let packet = RhiFramePacket {
            resources: self.resources,
            frame_index,
            transfer_copies,
            image_copies: Vec::new(),
            batches: compiled_batches,
            present_blit_src: None,
        };
        (packet, report)
    }
}
