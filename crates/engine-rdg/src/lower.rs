//! Lower the compiled multi-queue RDG plan to backend-agnostic barriers, split events,
//! merged RenderPasses (with Prologue barrier hoisting), clobber poisons, and RHI batches.

mod alias;
mod buffers;
mod epilogue;
mod finalize;
mod images;
mod split;

use super::batches::{BatchPlan, CrossQueueFencePlan};
use super::plan::GpuPlan;
use super::*;
use alias::AliasOccupant;
use split::SplitEvents;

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

#[derive(Clone, Copy)]
struct PassLowerCtx {
    queue: RhiQueueKind,
    batch_idx: usize,
    local_pos: usize,
    debug: RdgDebugConfig,
}

struct PassOutput<'a> {
    barriers: &'a mut BarrierPlan,
    clobbers: &'a mut Vec<CompiledPassSubmit>,
    metrics: &'a mut LowerMetrics,
}

struct LowerState {
    surviving: Vec<Option<GpuSystem>>,
    local_compiled: Vec<finalize::LoweredPass>,
    metrics: LowerMetrics,
    alias_occupants: Vec<AliasOccupant<RdgImageId>>,
    alias_buf_occupants: Vec<AliasOccupant<RdgBufferId>>,
}

struct ReportSummary {
    graph: Option<Arc<RenderGraphCapture>>,
    total: usize,
    executed: usize,
    async_count: usize,
    transfer_count: usize,
    submit_batches: usize,
    cross_queue_fences: CrossQueueFencePlan,
    observed_lifetimes: ObservedPassLifetimes,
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
            systems: surviving,
            batches: batch_plans,
            async_count,
            transfer_count,
            cross_queue_fences,
            observed_lifetimes,
            ..
        } = plan;
        let executed = surviving.len();
        let largest_batch = batch_plans
            .iter()
            .map(|b| b.pass_indices.len())
            .max()
            .unwrap_or(0);
        let mut state = LowerState {
            surviving: surviving.into_iter().map(Some).collect(),
            local_compiled: Vec::with_capacity(largest_batch),
            metrics: LowerMetrics::default(),
            alias_occupants: Vec::new(),
            alias_buf_occupants: Vec::new(),
        };

        let last_gfx_batch_idx = batch_plans
            .iter()
            .rposition(|b| b.queue == RhiQueueKind::Graphics)
            .unwrap_or(0);

        let mut compiled_batches: Vec<RhiSubmitBatch> = Vec::with_capacity(batch_plans.len());
        for (b_idx, bplan) in batch_plans.into_iter().enumerate() {
            let batch = self.lower_batch(b_idx, bplan, b_idx == last_gfx_batch_idx, &mut state);
            compiled_batches.push(batch);
        }

        let report = self.build_compile_report(
            ReportSummary {
                graph,
                total,
                executed,
                async_count,
                transfer_count,
                submit_batches: compiled_batches.len(),
                cross_queue_fences,
                observed_lifetimes,
            },
            state.metrics,
        );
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

    fn lower_batch(
        &mut self,
        b_idx: usize,
        bplan: BatchPlan,
        is_last_gfx: bool,
        state: &mut LowerState,
    ) -> RhiSubmitBatch {
        let queue = bplan.queue;
        debug_assert!(state.local_compiled.is_empty());
        let mut splits = SplitEvents::default();
        // Each epilogue may append one command after the last ordinary pass.
        let mut extra_passes =
            usize::from(
                !bplan.epilogue_read_images.is_empty() || !bplan.epilogue_read_buffers.is_empty(),
            ) + usize::from(is_last_gfx && !self.external_final_usages.is_empty());

        for (local_pos, &pi) in bplan.pass_indices.iter().enumerate() {
            let pass = state.surviving[pi]
                .take()
                .expect("each surviving pass scheduled once");
            let mut barriers = BarrierPlan::default();
            let mut clobbers: Vec<CompiledPassSubmit> = Vec::new();
            let ctx = PassLowerCtx {
                queue,
                batch_idx: b_idx,
                local_pos,
                debug: self.debug,
            };
            let mut out = PassOutput {
                barriers: &mut barriers,
                clobbers: &mut clobbers,
                metrics: &mut state.metrics,
            };

            // 5A. Per-Subresource Image Barriers + Read->Read Elision + Transient Aliasing + Clobber
            images::lower_image_accesses(
                &self.images,
                &mut self.image_subresources,
                pass.image_slice(&self.pass_images),
                ctx,
                &mut state.alias_occupants,
                &mut splits,
                &mut out,
            );

            // 5B. First-Class Byte-Range Buffer Barriers + Buffer Aliasing Handoff + Clobber
            buffers::lower_buffer_accesses(
                &mut self.buffers,
                pass.buffer_slice(&self.pass_buffers),
                ctx,
                &mut state.alias_buf_occupants,
                &mut out,
            );

            // 5C. Lower command payload and record graphics resource handles for RenderPass merging
            extra_passes += clobbers.len();
            let compiled = finalize::lower_command(
                &self.images,
                &self.buffers,
                &self.pass_images,
                &self.pass_buffers,
                pass,
                barriers,
                clobbers,
            );
            state.local_compiled.push(compiled);
        }

        // 5D. Splice Split Barriers, Clobber passes & Automatic RenderPass Merging (with Hoisting)
        let mut batch_passes = finalize::splice_and_merge_passes(
            queue,
            self.debug.enable_render_pass_merge,
            &mut state.local_compiled,
            extra_passes,
            &mut splits,
            &mut state.metrics,
        );

        // 5E. Per-Subresource/Usage Cross-Queue Epilogue Transitions (before Fork/Join Signal)
        epilogue::emit_cross_queue_epilogue(
            &self.images,
            &mut self.image_subresources,
            &mut self.buffers,
            &bplan,
            b_idx,
            &mut batch_passes,
            &mut state.metrics,
        );

        // 5F. Frame-End External Output Final Transitions (on the last Graphics batch)
        if is_last_gfx {
            epilogue::emit_external_final_transitions(
                &self.images,
                &mut self.image_subresources,
                &self.external_final_usages,
                b_idx,
                &mut batch_passes,
                &mut state.metrics,
            );
        }

        state.metrics.split_barrier_events += splits.len();
        RhiSubmitBatch {
            queue,
            passes: batch_passes,
            wait_batches: bplan.wait_batches,
            needs_signal: bplan.needs_signal,
            used_split_events: splits.len() as u32,
        }
    }

    fn build_compile_report(
        &mut self,
        summary: ReportSummary,
        metrics: LowerMetrics,
    ) -> RdgCompileReport {
        let generated_barriers = metrics.generated_image_barriers
            + metrics.generated_buffer_barriers
            + metrics.generated_aliasing_barriers;
        let total_saved = self
            .telemetry
            .image_saved_bytes
            .saturating_add(self.telemetry.buffer_saved_bytes);

        RdgCompileReport {
            graph: summary.graph,
            total_declared_passes: summary.total,
            executed_passes: summary.executed,
            culled_dead_passes: summary.total - summary.executed,
            generated_barriers,
            generated_image_barriers: metrics.generated_image_barriers,
            generated_buffer_barriers: metrics.generated_buffer_barriers,
            generated_aliasing_barriers: metrics.generated_aliasing_barriers,
            merged_read_barriers_saved: metrics.merged_read_barriers_saved,
            split_barrier_events: metrics.split_barrier_events,
            merged_render_passes: metrics.merged_render_passes,
            merged_render_passes_hoisted: metrics.merged_render_passes_hoisted,
            async_compute_passes: summary.async_count,
            transfer_passes: summary.transfer_count,
            cross_queue_forks: summary.cross_queue_fences.fork_count(),
            cross_queue_joins: summary.cross_queue_fences.join_count(),
            submit_batches: summary.submit_batches,
            parallel_recorded_passes: 0,
            parallel_secondary_cmds: 0,
            clobber_passes_injected: metrics.clobber_passes_injected,
            transient_heap_saved_bytes: total_saved,
            transient_image_physical_bytes: self.telemetry.image_physical_bytes,
            transient_image_saved_bytes: self.telemetry.image_saved_bytes,
            transient_buffer_physical_bytes: self.telemetry.buffer_physical_bytes,
            transient_buffer_saved_bytes: self.telemetry.buffer_saved_bytes,
            placed_cache_hits: self.telemetry.placed_cache_hits,
            placed_cache_misses: self.telemetry.placed_cache_misses,
            gantt: std::mem::take(&mut self.telemetry.gantt_bars),
            observed_lifetimes: summary.observed_lifetimes,
        }
    }
}
