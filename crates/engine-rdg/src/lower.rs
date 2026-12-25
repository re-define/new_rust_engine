//! Lower the compiled multi-queue RDG plan to backend-agnostic barriers, split events,
//! merged RenderPasses (with Prologue barrier hoisting), clobber poisons, and RHI batches.

mod buffers;
mod finalize;
mod images;

use super::plan::GpuPlan;
use super::*;
use buffers::AliasBufferOccupant;
use images::{AliasOccupant, SplitEvents};

#[derive(Default)]
struct LowerMetrics {
    generated_image_barriers: usize,
    generated_buffer_barriers: usize,
    generated_aliasing_barriers: usize,
    merged_read_barriers_saved: usize,
    split_barrier_events: usize,
    merged_render_passes: usize,
    merged_render_passes_hoisted: usize,
    clobber_passes_injected: usize,
}

impl GpuSystemGraph {
    pub(super) fn lower(
        &mut self,
        frame_index: u64,
        transfer_copies: Vec<StagingCopyCmd>,
        plan: GpuPlan,
        graph: Option<Arc<RenderGraphCapture>>,
    ) -> (RhiFramePacket, RdgCompileReport) {
        let GpuPlan {
            total,
            deferred_skipped,
            systems: surviving,
            batches: batch_plans,
            async_count,
            transfer_count,
            cross_queue_fences,
            observed_lifetimes,
            ..
        } = plan;
        let executed = surviving.len();
        let mut surviving_opt: Vec<Option<GpuSystem>> = surviving.into_iter().map(Some).collect();
        let mut metrics = LowerMetrics::default();
        let mut alias_occupants: Vec<AliasOccupant> = Vec::new();
        let mut alias_buf_occupants: Vec<AliasBufferOccupant> = Vec::new();

        let last_gfx_batch_idx = batch_plans
            .iter()
            .rposition(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap_or(0);

        let mut compiled_batches: Vec<RhiSubmitBatch> = Vec::with_capacity(batch_plans.len());

        for (b_idx, bplan) in batch_plans.iter().enumerate() {
            let queue = bplan.queue;
            let num_local = bplan.pass_indices.len();
            let mut local_compiled: Vec<finalize::LoweredPass> = Vec::with_capacity(num_local);
            let mut splits = SplitEvents::new(num_local);

            for (local_pos, &pi) in bplan.pass_indices.iter().enumerate() {
                let pass = surviving_opt[pi]
                    .take()
                    .expect("each surviving pass scheduled once");
                let mut barriers = BarrierPlan::default();
                let mut clobbers: Vec<CompiledPassSubmit> = Vec::new();

                // 5A. Per-Subresource Image Barriers + Read->Read Elision + Transient Aliasing + Clobber
                images::lower_image_accesses(
                    &mut self.images,
                    &mut self.image_subresources,
                    pass.image_slice(&self.pass_images),
                    queue,
                    b_idx,
                    local_pos,
                    self.debug,
                    &mut alias_occupants,
                    &mut splits,
                    &mut barriers,
                    &mut clobbers,
                    &mut metrics,
                );

                // 5B. First-Class Byte-Range Buffer Barriers + Buffer Aliasing Handoff + Clobber
                buffers::lower_buffer_accesses(
                    &mut self.buffers,
                    pass.buffer_slice(&self.pass_buffers),
                    queue,
                    b_idx,
                    local_pos,
                    self.debug.clobber_resources,
                    &mut alias_buf_occupants,
                    &mut barriers,
                    &mut clobbers,
                    &mut metrics,
                );

                // 5C. Evaluate Deferred callback (if any) and emit LoweredPass
                let compiled = finalize::lower_command(
                    &self.images,
                    &self.buffers,
                    &self.pass_images,
                    &self.pass_buffers,
                    pass,
                    barriers,
                    clobbers,
                );
                local_compiled.push(compiled);
            }

            // 5D. Splice Split Barriers, Clobber passes & Automatic RenderPass Merging (with Hoisting)
            let mut batch_passes = finalize::splice_and_merge_passes(
                queue,
                self.debug.enable_render_pass_merge,
                local_compiled,
                &mut splits,
                &mut metrics,
            );

            // 5E. Per-Subresource/Usage Cross-Queue Epilogue Transitions (before Fork/Join Signal!)
            finalize::emit_cross_queue_epilogue(
                &mut self.images,
                &mut self.image_subresources,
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
                    &mut self.image_subresources,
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
        let total_saved = self
            .transient_image_saved_bytes
            .saturating_add(self.transient_buffer_saved_bytes);

        let report = RdgCompileReport {
            graph,
            total_declared_passes: total,
            executed_passes: executed,
            culled_dead_passes: total - executed,
            deferred_passes_skipped: deferred_skipped,
            generated_barriers,
            generated_image_barriers: metrics.generated_image_barriers,
            generated_buffer_barriers: metrics.generated_buffer_barriers,
            generated_aliasing_barriers: metrics.generated_aliasing_barriers,
            merged_read_barriers_saved: metrics.merged_read_barriers_saved,
            split_barrier_events: metrics.split_barrier_events,
            merged_render_passes: metrics.merged_render_passes,
            merged_render_passes_hoisted: metrics.merged_render_passes_hoisted,
            async_compute_passes: async_count,
            transfer_passes: transfer_count,
            cross_queue_forks: cross_queue_fences.fork_count(),
            cross_queue_joins: cross_queue_fences.join_count(),
            submit_batches,
            parallel_recorded_passes: 0,
            parallel_secondary_cmds: 0,
            clobber_passes_injected: metrics.clobber_passes_injected,
            transient_heap_saved_bytes: total_saved,
            transient_image_physical_bytes: self.transient_image_physical_bytes,
            transient_image_saved_bytes: self.transient_image_saved_bytes,
            transient_buffer_physical_bytes: self.transient_buffer_physical_bytes,
            transient_buffer_saved_bytes: self.transient_buffer_saved_bytes,
            placed_cache_hits: self.placed_cache_hits,
            placed_cache_misses: self.placed_cache_misses,
            gantt: std::mem::take(&mut self.gantt_bars),
            observed_lifetimes,
        };
        let packet = RhiFramePacket {
            resources: self.resources.take(),
            frame_index,
            transfer_copies,
            image_copies: Vec::new(),
            batches: compiled_batches,
            present_blit_src: None,
        };
        (packet, report)
    }
}
