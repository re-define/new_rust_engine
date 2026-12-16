//! Lower the queue plan to Vulkan barriers, events and merged RHI commands.
use super::plan::GpuPlan;
use super::*;

/// Last users of an interval of transient memory. One image may have
/// users on both queues, or leave several disjoint live intervals.
#[derive(Clone, Copy)]
struct AliasOccupant {
    img_id: RdgImageId,
    region: RdgAliasRegion,
    stage: vk::PipelineStageFlags2,
    access: vk::AccessFlags2,
    queue: RhiQueueKind,
}

fn release_region(users: &mut Vec<AliasOccupant>, claimed: RdgAliasRegion) {
    // A small target may reuse just the middle of a large allocation.
    // Keep both sides for subsequent handoffs to different images.
    for index in (0..users.len()).rev() {
        if !users[index].region.overlaps(claimed) {
            continue;
        }
        let old = users.swap_remove(index);
        if old.region.byte_start < claimed.byte_start {
            let mut left = old;
            left.region.byte_end = claimed.byte_start;
            users.push(left);
        }
        if old.region.byte_end > claimed.byte_end {
            let mut right = old;
            right.region.byte_start = claimed.byte_end;
            users.push(right);
        }
    }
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
            ..
        } = plan;
        let executed = surviving.len();
        let mut surviving_opt: Vec<Option<GpuSystem>> = surviving.into_iter().map(Some).collect();
        let mut generated_image_barriers = 0usize;
        let mut generated_buffer_barriers = 0usize;
        let mut generated_aliasing_barriers = 0usize;
        let mut merged_read_barriers_saved = 0usize;
        let mut split_barrier_events = 0usize;
        let mut merged_render_passes = 0usize;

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
            let mut epilogue_split_sets: Vec<Vec<(u32, BarrierPlan)>> = vec![Vec::new(); num_local];
            let mut prologue_split_waits: Vec<Vec<(u32, BarrierPlan)>> =
                vec![Vec::new(); num_local];
            // Coalesce all Split Barrier resources sharing the same `(prod_pos, local_pos)` into 1 `VkEvent`!
            let mut split_pair_event: HashMap<(usize, usize), u32> = HashMap::new();
            let mut next_event_idx: u32 = 0;

            for (local_pos, &pi) in bplan.pass_indices.iter().enumerate() {
                let pass = surviving_opt[pi]
                    .take()
                    .expect("each surviving pass scheduled once");
                let mut barriers = BarrierPlan::default();

                // 5A. Per-Subresource Image Barriers + Read->Read Elision + Transient Aliasing Handoff
                for a in &pass.image_accesses {
                    let img_idx = a.id.0 as usize;
                    let total_mips = self.images[img_idx].res.mip_levels.max(1);
                    let (mb, me) = a.resolved_mip_range(total_mips);
                    let (dst_layout, dst_stage, dst_access) = a.usage.vk_state_for_queue(queue);

                    // Transient Heap Aliasing Handoff check (`VK_IMAGE_CREATE_ALIAS_BIT`):
                    if let Some(reg) = self.images[img_idx].alias {
                        let mut prev_stage = vk::PipelineStageFlags2::NONE;
                        let mut prev_access = vk::AccessFlags2::NONE;
                        let mut need_alias_mem = false;
                        for occ in &alias_occupants {
                            if occ.img_id != a.id && occ.region.overlaps(reg) {
                                if occ.queue == queue {
                                    prev_stage |= occ.stage;
                                    prev_access |= occ.access;
                                }
                                need_alias_mem = true;
                            }
                        }
                        if need_alias_mem {
                            barriers.memory_barriers.push(MemoryBarrierDesc {
                                src_stage: if prev_stage == vk::PipelineStageFlags2::NONE {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                } else {
                                    prev_stage
                                },
                                src_access: prev_access,
                                dst_stage,
                                // Aliases can be read through a different image view/cache.
                                // Cover those reads even for a write-only first use: waiting
                                // on a later split image barrier only scopes that image.
                                dst_access: dst_access | vk::AccessFlags2::MEMORY_READ,
                            });
                            generated_aliasing_barriers += 1;
                            // Reset subresource layouts to UNDEFINED since physical memory was overwritten
                            for sub in &mut self.images[img_idx].mips {
                                sub.layout = vk::ImageLayout::UNDEFINED;
                                // Also order the discard transition against old uses.
                                sub.stage = prev_stage | vk::PipelineStageFlags2::TOP_OF_PIPE;
                                sub.access = vk::AccessFlags2::NONE;
                                sub.visible_stages = vk::PipelineStageFlags2::NONE;
                                sub.visible_accesses = vk::AccessFlags2::NONE;
                                sub.ever_written = false;
                                sub.last_was_write = false;
                                sub.last_pass_in_batch = None;
                            }
                            release_region(&mut alias_occupants, reg);
                        }
                        if let Some(existing) = alias_occupants
                            .iter_mut()
                            .find(|occ| occ.img_id == a.id && occ.queue == queue)
                        {
                            existing.stage |= dst_stage;
                            existing.access |= dst_access;
                        } else {
                            alias_occupants.push(AliasOccupant {
                                img_id: a.id,
                                region: reg,
                                stage: dst_stage,
                                access: dst_access,
                                queue,
                            });
                        }
                    }

                    // Check if whole-image range has uniform state -> emit single coalesced barrier!
                    let full_range = mb == 0 && me == total_mips;
                    let uniform_state = full_range
                        && self.images[img_idx].mips[1..]
                            .iter()
                            .all(|s| *s == self.images[img_idx].mips[0]);

                    let mut emit_img_transition =
                        |sub: &mut SubresourceTrack,
                         base_mip: u32,
                         mip_count: u32,
                         img_handle: vk::Image,
                         aspect: vk::ImageAspectFlags,
                         barriers: &mut BarrierPlan,
                         epilogue_sets: &mut [Vec<(u32, BarrierPlan)>],
                         prologue_waits: &mut [Vec<(u32, BarrierPlan)>],
                         next_ev: &mut u32,
                         img_bar_cnt: &mut usize,
                         rr_saved: &mut usize,
                         split_cnt: &mut usize| {
                            // Same-queue consecutive batches (e.g. Graphics Batch 0 -> Graphics Batch 2 across a Fork)
                            // have NO semaphore between them, so barriers must still reference `sub.stage/access`!
                            // Opposite-queue transitions have a Timeline Semaphore guaranteeing memory visibility.
                            let same_batch = sub.last_batch_idx == Some(b_idx);
                            let same_queue = sub.last_queue == queue;
                            let already_visible = !sub.ever_written
                                || !same_queue
                                || (sub.visible_stages.contains(dst_stage)
                                    && sub.visible_accesses.contains(dst_access));
                            if sub.layout == dst_layout
                                && !sub.last_was_write
                                && !a.usage.is_write()
                                && already_visible
                            {
                                // Pure Read->Read in identical layout with already-visible cache scope: ZERO barrier!
                                *rr_saved += 1;
                                if same_queue && sub.last_batch_idx.is_some() {
                                    sub.stage |= dst_stage;
                                    sub.access |= dst_access;
                                } else {
                                    sub.stage = dst_stage;
                                    sub.access = dst_access;
                                }
                                sub.visible_stages |= dst_stage;
                                sub.visible_accesses |= dst_access;
                                sub.last_pass_in_batch = Some(local_pos);
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                                return;
                            }

                            let (src_stage, src_access) =
                                if !same_queue && sub.last_batch_idx.is_some() {
                                    // Cross-queue: Timeline Semaphore already made writes visible!
                                    (vk::PipelineStageFlags2::TOP_OF_PIPE, vk::AccessFlags2::NONE)
                                } else if sub.last_was_write {
                                    (sub.stage, sub.access)
                                } else {
                                    // WAR or initial UNDEFINED transition: execution dependency only
                                    (sub.stage, vk::AccessFlags2::NONE)
                                };

                            let desc = ImageBarrierDesc {
                                image: img_handle,
                                aspect,
                                base_mip,
                                mip_count,
                                base_layer: 0,
                                layer_count: vk::REMAINING_ARRAY_LAYERS,
                                src_stage,
                                src_access,
                                dst_stage,
                                dst_access,
                                old_layout: sub.layout,
                                new_layout: dst_layout,
                            };

                            // Promote distant same-batch RAW barriers (`local_pos >= prod + 2`) to coalesced Split Events!
                            let can_split = self.enable_split_barriers
                                && same_batch
                                && sub.last_was_write
                                && sub.layout != vk::ImageLayout::UNDEFINED
                                && src_stage != vk::PipelineStageFlags2::TOP_OF_PIPE
                                && matches!(sub.last_pass_in_batch, Some(p) if local_pos >= p + 2)
                                && (split_pair_event
                                    .contains_key(&(sub.last_pass_in_batch.unwrap(), local_pos))
                                    || (*next_ev as usize) < MAX_SPLIT_BARRIER_EVENTS);

                            if can_split {
                                let prod_pos = sub.last_pass_in_batch.unwrap();
                                if let Some(&ev) = split_pair_event.get(&(prod_pos, local_pos)) {
                                    if let Some((_, plan)) =
                                        epilogue_sets[prod_pos].iter_mut().find(|(e, _)| *e == ev)
                                    {
                                        plan.image_barriers.push(desc);
                                    }
                                    if let Some((_, plan)) =
                                        prologue_waits[local_pos].iter_mut().find(|(e, _)| *e == ev)
                                    {
                                        plan.image_barriers.push(desc);
                                    }
                                } else {
                                    let ev = *next_ev;
                                    *next_ev += 1;
                                    split_pair_event.insert((prod_pos, local_pos), ev);
                                    let mut sp = BarrierPlan::default();
                                    sp.image_barriers.push(desc);
                                    epilogue_sets[prod_pos].push((ev, sp.clone()));
                                    prologue_waits[local_pos].push((ev, sp));
                                    *split_cnt += 1;
                                }
                                *img_bar_cnt += 1;
                            } else {
                                barriers.image_barriers.push(desc);
                                *img_bar_cnt += 1;
                            }

                            sub.layout = dst_layout;
                            if a.usage.is_write() {
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.ever_written = true;
                                sub.visible_stages = vk::PipelineStageFlags2::NONE;
                                sub.visible_accesses = vk::AccessFlags2::NONE;
                            } else {
                                if !sub.last_was_write && same_queue && sub.last_batch_idx.is_some()
                                {
                                    sub.stage |= dst_stage;
                                    sub.access |= dst_access;
                                } else {
                                    sub.stage = dst_stage;
                                    sub.access = dst_access;
                                }
                                sub.visible_stages |= dst_stage;
                                sub.visible_accesses |= dst_access;
                            }
                            sub.last_was_write = a.usage.is_write();
                            sub.last_pass_in_batch = Some(local_pos);
                            sub.last_batch_idx = Some(b_idx);
                            sub.last_queue = queue;
                        };

                    let img_handle = self.images[img_idx].res.image;
                    let aspect = self.images[img_idx].res.aspect;
                    if uniform_state {
                        let mut rep = self.images[img_idx].mips[0];
                        emit_img_transition(
                            &mut rep,
                            0,
                            vk::REMAINING_MIP_LEVELS,
                            img_handle,
                            aspect,
                            &mut barriers,
                            &mut epilogue_split_sets,
                            &mut prologue_split_waits,
                            &mut next_event_idx,
                            &mut generated_image_barriers,
                            &mut merged_read_barriers_saved,
                            &mut split_barrier_events,
                        );
                        for sub in &mut self.images[img_idx].mips {
                            *sub = rep;
                        }
                    } else {
                        for m in mb..me {
                            let sub = &mut self.images[img_idx].mips[m as usize];
                            emit_img_transition(
                                sub,
                                m,
                                1,
                                img_handle,
                                aspect,
                                &mut barriers,
                                &mut epilogue_split_sets,
                                &mut prologue_split_waits,
                                &mut next_event_idx,
                                &mut generated_image_barriers,
                                &mut merged_read_barriers_saved,
                                &mut split_barrier_events,
                            );
                        }
                    }
                }

                // 5B. First-Class Automatic Buffer Barriers + Vulkan 1.3 Memory-Model Read->Read Elision!
                for &(bid, usage) in &pass.buffer_accesses {
                    let btrack = &mut self.buffers[bid.0 as usize];
                    let (dst_stage, dst_access) = usage.vk_state_for_queue(queue);
                    let same_queue = btrack.last_queue == queue;
                    let already_visible = !btrack.ever_written
                        || !same_queue
                        || (btrack.visible_stages.contains(dst_stage)
                            && btrack.visible_accesses.contains(dst_access));

                    if !btrack.last_was_write && !usage.is_write() && already_visible {
                        // Read->Read with already-visible stage/access scope (or static buffer): ZERO barrier!
                        if btrack.last_batch_idx.is_some() {
                            merged_read_barriers_saved += 1;
                        }
                        if same_queue && btrack.last_batch_idx.is_some() {
                            btrack.stage |= dst_stage;
                            btrack.access |= dst_access;
                        } else {
                            btrack.stage = dst_stage;
                            btrack.access = dst_access;
                        }
                        btrack.visible_stages |= dst_stage;
                        btrack.visible_accesses |= dst_access;
                        btrack.last_pass_in_batch = Some(local_pos);
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                        continue;
                    }

                    // UE 5.7 `BeginUAVOverlap`: consecutive `ComputeAtomicOverlap` passes on the same queue
                    // (e.g. `ClusterSoftRast || BrickSoftRast` atomic `InterlockedMax` on `vis64_buf`, or
                    // disjoint depth-bucket blocks) overlap concurrently on GPU SMs with ZERO WAW barrier!
                    let is_atomic_overlap = usage == RdgBufferUsage::ComputeAtomicOverlap;
                    if same_queue && btrack.last_was_atomic_overlap && is_atomic_overlap {
                        btrack.stage |= dst_stage;
                        btrack.access |= dst_access;
                        btrack.last_pass_in_batch = Some(local_pos);
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                        continue;
                    }

                    // Same-queue hazard (RAW, WAW, WAR, or new reader stage/access scope needing visibility!)
                    // Cross-queue hazard is already synchronized by the Fork/Join Timeline Semaphore.
                    let needs_bar =
                        same_queue && (btrack.last_batch_idx.is_some() || btrack.ever_written);
                    if needs_bar {
                        let desc = BufferBarrierDesc {
                            buffer: btrack.handle,
                            offset: 0,
                            size: vk::WHOLE_SIZE,
                            src_stage: btrack.stage,
                            src_access: if btrack.last_was_write {
                                btrack.access
                            } else {
                                vk::AccessFlags2::NONE
                            },
                            dst_stage,
                            dst_access,
                        };
                        // Batch SSBO buffer barriers directly into each pass's single `vkCmdPipelineBarrier2`
                        // (per NVIDIA Vulkan Best Practices: reserve GPU-only `VkEvent` Split Barriers for
                        // heavy RenderTarget/Image layout+ROP transitions so SSBOs don't emit dozens of events!).
                        barriers.buffer_barriers.push(desc);
                        generated_buffer_barriers += 1;
                    }

                    if usage.is_write() {
                        btrack.stage = dst_stage;
                        btrack.access = dst_access;
                        btrack.ever_written = true;
                        btrack.visible_stages = vk::PipelineStageFlags2::NONE;
                        btrack.visible_accesses = vk::AccessFlags2::NONE;
                    } else {
                        if !btrack.last_was_write && same_queue && btrack.last_batch_idx.is_some() {
                            btrack.stage |= dst_stage;
                            btrack.access |= dst_access;
                        } else {
                            btrack.stage = dst_stage;
                            btrack.access = dst_access;
                        }
                        btrack.visible_stages |= dst_stage;
                        btrack.visible_accesses |= dst_access;
                    }
                    btrack.last_was_write = usage.is_write();
                    btrack.last_was_atomic_overlap = is_atomic_overlap;
                    btrack.last_pass_in_batch = Some(local_pos);
                    btrack.last_batch_idx = Some(b_idx);
                    btrack.last_queue = queue;
                }

                // 5C. Emit CompiledPassSubmit
                let compiled = match pass.kind {
                    GpuCommand::External(dispatch) => CompiledPassSubmit::External {
                        name: pass.name,
                        barriers,
                        dispatch,
                        images: pass
                            .image_accesses
                            .iter()
                            .map(|a| {
                                let image = self.images[a.id.0 as usize].res;
                                (image.image, image.view, a.usage.is_write())
                            })
                            .collect(),
                    },
                    GpuCommand::Acceleration(build) => CompiledPassSubmit::Acceleration {
                        name: pass.name,
                        barriers,
                        build,
                    },
                    GpuCommand::GraphicsSecondary {
                        rendering,
                        secondary_cmds,
                    } => CompiledPassSubmit::GraphicsSecondary {
                        name: pass.name.into(),
                        barriers,
                        rendering,
                        secondary_cmds,
                    },
                    GpuCommand::RayQuery {
                        pipeline,
                        push_constants,
                        groups,
                    }
                    | GpuCommand::Compute {
                        pipeline,
                        push_constants,
                        groups,
                    } => CompiledPassSubmit::ComputeDispatch {
                        name: pass.name,
                        barriers,
                        pipeline,
                        push_constants,
                        groups,
                    },
                    GpuCommand::RayQueryIndirect {
                        pipeline,
                        push_constants,
                        args_buffer,
                        args_offset,
                    }
                    | GpuCommand::ComputeIndirect {
                        pipeline,
                        push_constants,
                        args_buffer,
                        args_offset,
                    } => CompiledPassSubmit::ComputeDispatchIndirect {
                        name: pass.name,
                        barriers,
                        pipeline,
                        push_constants,
                        args_buffer: self.buffers[args_buffer.0 as usize].handle,
                        args_offset,
                    },
                    GpuCommand::CopyImageToBuffer {
                        src_image,
                        dst_buffer,
                    } => {
                        let info = self.images[src_image.0 as usize].res;
                        CompiledPassSubmit::CopyImageToBuffer {
                            name: pass.name,
                            barriers,
                            src_image: info.image,
                            src_layout: vk::ImageLayout::TRANSFER_SRC_OPTIMAL,
                            dst_buffer: self.buffers[dst_buffer.0 as usize].handle,
                            extent: info.extent,
                        }
                    }
                    GpuCommand::FillBuffer { buffer, value } => CompiledPassSubmit::FillBuffer {
                        name: pass.name,
                        barriers,
                        buffer: self.buffers[buffer.0 as usize].handle,
                        value,
                    },
                    GpuCommand::CopyBuffer { src, dst, size } => CompiledPassSubmit::CopyBuffer {
                        name: pass.name,
                        barriers,
                        src: self.buffers[src.0 as usize].handle,
                        dst: self.buffers[dst.0 as usize].handle,
                        size,
                    },
                };
                local_compiled.push(compiled);
            }

            // 5D. Splice Split Barrier `SetSplitEvent` (Producer Epilogue) & `WaitSplitEvent` (Consumer Prologue),
            //     AND perform Automatic RenderPass Merging (`MergeRenderPasses`) on Graphics batches!
            let mut batch_passes: Vec<CompiledPassSubmit> =
                Vec::with_capacity(local_compiled.len() + (next_event_idx as usize) * 2);
            for (local_pos, pass_cmd) in local_compiled.into_iter().enumerate() {
                for (ev, sp) in std::mem::take(&mut prologue_split_waits[local_pos]) {
                    batch_passes.push(CompiledPassSubmit::WaitSplitEvent {
                        name: "RdgSplitBarrierWait",
                        event_idx: ev,
                        barriers: sp,
                    });
                }

                // Automatic UE 5.7 `MergeRenderPasses`: merge consecutive compatible `GraphicsSecondary`
                // passes when there are zero barriers between them and attachments match with `LOAD`!
                let merged = if queue == RhiQueueKind::Graphics
                    && let CompiledPassSubmit::GraphicsSecondary {
                        name: ref cur_name,
                        barriers: ref cur_bar,
                        rendering: ref cur_ren,
                        secondary_cmds: ref cur_cmds,
                        ..
                    } = pass_cmd
                    && cur_bar.is_empty()
                    && let Some(CompiledPassSubmit::GraphicsSecondary {
                        name: prev_name,
                        rendering: prev_ren,
                        secondary_cmds: prev_cmds,
                        ..
                    }) = batch_passes.last_mut()
                    && can_merge_dynamic_rendering(prev_ren, cur_ren)
                {
                    for (dst_att, src_att) in prev_ren
                        .color_attachments
                        .iter_mut()
                        .zip(&cur_ren.color_attachments)
                    {
                        dst_att.store_op = src_att.store_op;
                    }
                    if let (Some(dst_dep), Some(src_dep)) =
                        (prev_ren.depth_attachment.as_mut(), cur_ren.depth_attachment)
                    {
                        dst_dep.store_op = src_dep.store_op;
                    }
                    prev_name.to_mut().push_str(" + ");
                    prev_name.to_mut().push_str(cur_name);
                    prev_cmds.extend_from_slice(cur_cmds);
                    merged_render_passes += 1;
                    true
                } else {
                    false
                };
                if !merged {
                    batch_passes.push(pass_cmd);
                }

                for (ev, sp) in std::mem::take(&mut epilogue_split_sets[local_pos]) {
                    batch_passes.push(CompiledPassSubmit::SetSplitEvent {
                        name: "RdgSplitBarrierSet",
                        event_idx: ev,
                        barriers: sp,
                    });
                }
            }

            // 5E. Cross-Queue Epilogue Transitions (before Fork/Join Timeline Signal!)
            // Ensures images/buffers read on the opposite queue (or concurrently on BOTH queues) are
            // ALREADY transitioned & cache-visible before signaling the timeline semaphore!
            if !bplan.epilogue_read_images.is_empty() || !bplan.epilogue_read_buffers.is_empty() {
                let mut epi_bar = BarrierPlan::default();
                let (_, epi_img_stage, epi_img_access) =
                    RdgUsage::ShaderSampledRead.vk_state_for_queue(queue);
                for &img_id in &bplan.epilogue_read_images {
                    let img = &mut self.images[img_id.0 as usize];
                    let img_handle = img.res.image;
                    let aspect = img.res.aspect;
                    let uniform = img.mips[1..].iter().all(|s| *s == img.mips[0]);
                    if uniform {
                        let sub0 = img.mips[0];
                        if sub0.layout != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                            || sub0.last_was_write
                        {
                            epi_bar.image_barriers.push(ImageBarrierDesc::full_range(
                                img_handle,
                                aspect,
                                if sub0.last_queue == queue && sub0.last_batch_idx.is_some() {
                                    sub0.stage
                                } else {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                },
                                if sub0.last_queue == queue
                                    && sub0.last_batch_idx.is_some()
                                    && sub0.last_was_write
                                {
                                    sub0.access
                                } else {
                                    vk::AccessFlags2::NONE
                                },
                                epi_img_stage,
                                epi_img_access,
                                sub0.layout,
                                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                            ));
                            generated_image_barriers += 1;
                            for sub in &mut img.mips {
                                sub.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                                sub.stage = epi_img_stage;
                                sub.access = epi_img_access;
                                sub.visible_stages = epi_img_stage;
                                sub.visible_accesses = epi_img_access;
                                sub.last_was_write = false;
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                            }
                        }
                    } else {
                        for (m, sub) in img.mips.iter_mut().enumerate() {
                            if sub.layout != vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
                                || sub.last_was_write
                            {
                                epi_bar.image_barriers.push(ImageBarrierDesc {
                                    image: img_handle,
                                    aspect,
                                    base_mip: m as u32,
                                    mip_count: 1,
                                    base_layer: 0,
                                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                                    src_stage: if sub.last_queue == queue
                                        && sub.last_batch_idx.is_some()
                                    {
                                        sub.stage
                                    } else {
                                        vk::PipelineStageFlags2::TOP_OF_PIPE
                                    },
                                    src_access: if sub.last_queue == queue
                                        && sub.last_batch_idx.is_some()
                                        && sub.last_was_write
                                    {
                                        sub.access
                                    } else {
                                        vk::AccessFlags2::NONE
                                    },
                                    dst_stage: epi_img_stage,
                                    dst_access: epi_img_access,
                                    old_layout: sub.layout,
                                    new_layout: vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL,
                                });
                                generated_image_barriers += 1;
                                sub.layout = vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL;
                                sub.stage = epi_img_stage;
                                sub.access = epi_img_access;
                                sub.visible_stages = epi_img_stage;
                                sub.visible_accesses = epi_img_access;
                                sub.last_was_write = false;
                                sub.last_batch_idx = Some(b_idx);
                                sub.last_queue = queue;
                            }
                        }
                    }
                }
                let (epi_buf_stage, epi_buf_access) =
                    RdgBufferUsage::AllShaderStorageRead.vk_state_for_queue(queue);
                for &bid in &bplan.epilogue_read_buffers {
                    let btrack = &mut self.buffers[bid.0 as usize];
                    if btrack.last_was_write && btrack.last_queue == queue {
                        epi_bar.buffer_barriers.push(BufferBarrierDesc {
                            buffer: btrack.handle,
                            offset: 0,
                            size: vk::WHOLE_SIZE,
                            src_stage: btrack.stage,
                            src_access: btrack.access,
                            dst_stage: epi_buf_stage,
                            dst_access: epi_buf_access,
                        });
                        generated_buffer_barriers += 1;
                        btrack.stage = epi_buf_stage;
                        btrack.access = epi_buf_access;
                        btrack.visible_stages = epi_buf_stage;
                        btrack.visible_accesses = epi_buf_access;
                        btrack.last_was_write = false;
                        btrack.last_was_atomic_overlap = false;
                        btrack.last_batch_idx = Some(b_idx);
                        btrack.last_queue = queue;
                    }
                }
                if !epi_bar.is_empty() {
                    batch_passes.push(CompiledPassSubmit::BarrierOnly {
                        name: "RdgCrossQueueEpilogueTransition",
                        barriers: epi_bar,
                    });
                }
            }

            // 5F. Frame-End External Output Final Transitions (on the last Graphics batch)
            if b_idx == last_gfx_batch_idx && !self.external_final_usages.is_empty() {
                let mut final_bar = BarrierPlan::default();
                for &(img_id, final_usage) in &self.external_final_usages {
                    let img = &mut self.images[img_id.0 as usize];
                    let img_handle = img.res.image;
                    let aspect = img.res.aspect;
                    let (dst_layout, dst_stage, dst_access) =
                        final_usage.vk_state_for_queue(RhiQueueKind::Graphics);
                    let uniform = img.mips[1..].iter().all(|s| *s == img.mips[0]);
                    if uniform {
                        let sub0 = img.mips[0];
                        let needs = sub0.layout != dst_layout
                            || (sub0.last_was_write && sub0.last_batch_idx == Some(b_idx));
                        if needs {
                            final_bar.image_barriers.push(ImageBarrierDesc::full_range(
                                img_handle,
                                aspect,
                                if sub0.last_batch_idx == Some(b_idx) {
                                    sub0.stage
                                } else {
                                    vk::PipelineStageFlags2::TOP_OF_PIPE
                                },
                                if sub0.last_batch_idx == Some(b_idx) && sub0.last_was_write {
                                    sub0.access
                                } else {
                                    vk::AccessFlags2::NONE
                                },
                                dst_stage,
                                dst_access,
                                sub0.layout,
                                dst_layout,
                            ));
                            generated_image_barriers += 1;
                            for sub in &mut img.mips {
                                sub.layout = dst_layout;
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.last_was_write = false;
                            }
                        }
                    } else {
                        for (m, sub) in img.mips.iter_mut().enumerate() {
                            let needs = sub.layout != dst_layout
                                || (sub.last_was_write && sub.last_batch_idx == Some(b_idx));
                            if needs {
                                final_bar.image_barriers.push(ImageBarrierDesc {
                                    image: img_handle,
                                    aspect,
                                    base_mip: m as u32,
                                    mip_count: 1,
                                    base_layer: 0,
                                    layer_count: vk::REMAINING_ARRAY_LAYERS,
                                    src_stage: if sub.last_batch_idx == Some(b_idx) {
                                        sub.stage
                                    } else {
                                        vk::PipelineStageFlags2::TOP_OF_PIPE
                                    },
                                    src_access: if sub.last_batch_idx == Some(b_idx)
                                        && sub.last_was_write
                                    {
                                        sub.access
                                    } else {
                                        vk::AccessFlags2::NONE
                                    },
                                    dst_stage,
                                    dst_access,
                                    old_layout: sub.layout,
                                    new_layout: dst_layout,
                                });
                                generated_image_barriers += 1;
                                sub.layout = dst_layout;
                                sub.stage = dst_stage;
                                sub.access = dst_access;
                                sub.last_was_write = false;
                            }
                        }
                    }
                }
                if !final_bar.is_empty() {
                    batch_passes.push(CompiledPassSubmit::BarrierOnly {
                        name: "RdgExternalOutputsFinalTransition",
                        barriers: final_bar,
                    });
                }
            }

            compiled_batches.push(RhiSubmitBatch {
                queue,
                passes: batch_passes,
                wait_batches: bplan.wait_batches.clone(),
                needs_signal: bplan.needs_signal,
                used_split_events: next_event_idx,
            });
        }

        let generated_barriers =
            generated_image_barriers + generated_buffer_barriers + generated_aliasing_barriers;
        let submit_batches = compiled_batches.len();

        let report = RdgCompileReport {
            graph,
            total_declared_passes: total,
            executed_passes: executed,
            culled_dead_passes: total - executed,
            generated_barriers,
            generated_image_barriers,
            generated_buffer_barriers,
            generated_aliasing_barriers,
            merged_read_barriers_saved,
            split_barrier_events,
            merged_render_passes,
            async_compute_passes: async_count,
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

fn can_merge_dynamic_rendering(
    prev: &DynamicRenderingPassDesc,
    next: &DynamicRenderingPassDesc,
) -> bool {
    if prev.render_area != next.render_area
        || prev.color_attachments.len() != next.color_attachments.len()
    {
        return false;
    }
    for (a, b) in prev.color_attachments.iter().zip(&next.color_attachments) {
        if a.view != b.view || a.layout != b.layout || b.load_op != vk::AttachmentLoadOp::LOAD {
            return false;
        }
    }
    match (prev.depth_attachment, next.depth_attachment) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            a.view == b.view && a.layout == b.layout && b.load_op == vk::AttachmentLoadOp::LOAD
        }
        _ => false,
    }
}
