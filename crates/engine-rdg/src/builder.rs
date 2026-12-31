//! Resource registration, external output declarations, and GPU command builders on
//! [`GpuSystemGraph`].

use super::*;

/// Byte-range descriptor for [`GpuSystemGraph::copy_buffer_range`].
#[derive(Clone, Copy, Debug)]
pub struct BufferCopyRange {
    pub src: RdgBufferId,
    pub src_offset: DeviceSize,
    pub dst: RdgBufferId,
    pub dst_offset: DeviceSize,
    pub size: DeviceSize,
}

impl GpuSystemGraph {
    pub fn register_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register (or look up existing) persistent `ImageHandle` as a deduplicated RDG resource
    /// so multiple passes (e.g. RVT tile baking + vertex/fragment sampling) share one `RdgImageId`
    /// and automatic Sync2 layout/memory barriers.
    pub fn track_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
    ) -> RdgImageId {
        if let Some(&id) = self.image_lookup.get(&res.image) {
            return id;
        }
        self.register_image_with_alias(res, initial_layout, None)
    }

    /// Register a transient image backed by a shared `TransientMemoryHeap`.
    /// The RDG compiler validates zero byte-range lifetime overlap and inserts exact aliasing barriers.
    pub fn register_aliased_image(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
        alias: RdgAliasRegion,
    ) -> RdgImageId {
        self.register_image_with_alias(res, initial_layout, Some(alias))
    }

    fn register_image_with_alias(
        &mut self,
        res: RenderImageResource,
        initial_layout: ImageLayout,
        alias: Option<RdgAliasRegion>,
    ) -> RdgImageId {
        if let Some(frame) = &mut self.resources {
            frame.import_image(
                res.image,
                res.view,
                alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)),
            );
            frame.image_slot(res.image, 0, res.sampled_slot);
            frame.image_slot(res.image, 1, res.storage_slot);
        }
        let id = RdgImageId(self.images.len() as u32);
        let mips = res.mip_levels.max(1);
        let layers = res.array_layers.max(1);
        let sub_start = self.image_subresources.len() as u32;
        self.image_subresources.resize(
            self.image_subresources.len() + (mips as usize) * (layers as usize),
            SubresourceTrack::new(initial_layout),
        );
        let sub_end = self.image_subresources.len() as u32;
        self.images.push(ImageStateTrack {
            res: RenderImageResource {
                mip_levels: mips,
                array_layers: layers,
                ..res
            },
            subresources: sub_start..sub_end,
            alias,
            label: None,
        });
        self.image_lookup.insert(res.image, id);
        id
    }

    /// Register (or look up existing) `BufferHandle` as a first-class RDG resource for automatic
    /// buffer barriers, Dead-Pass Culling, and multi-queue dependency tracking.
    pub fn track_buffer(&mut self, handle: BufferHandle) -> RdgBufferId {
        self.track_buffer_with_alias(handle, None, None)
    }

    /// Register a transient buffer backed by a shared linear `TransientMemoryHeap`.
    /// Validates zero lifetime overlap and inserts exact aliasing barriers on physical handoff.
    pub fn register_aliased_buffer(
        &mut self,
        handle: BufferHandle,
        alias: RdgAliasRegion,
        label: &'static str,
    ) -> RdgBufferId {
        self.track_buffer_with_alias(handle, Some(alias), Some(label))
    }

    fn track_buffer_with_alias(
        &mut self,
        handle: BufferHandle,
        alias: Option<RdgAliasRegion>,
        label: Option<&'static str>,
    ) -> RdgBufferId {
        if let Some(&id) = self.buffer_lookup.get(&handle) {
            let b = &mut self.buffers[id.0 as usize];
            if b.alias.is_none() && alias.is_some() {
                b.alias = alias;
            }
            if b.label.is_none() && label.is_some() {
                b.label = label;
            }
            return id;
        }
        if let Some(frame) = &mut self.resources {
            frame.import_buffer(handle, alias.map(|a| (a.heap_id, a.byte_start..a.byte_end)));
        }
        let id = RdgBufferId(self.buffers.len() as u32);
        self.buffers.push(BufferStateTrack {
            handle,
            alias,
            label,
            whole: BufferSubrangeTrack::whole_default(),
            subranges: Vec::new(),
        });
        self.buffer_lookup.insert(handle, id);
        id
    }

    /// Import a persistent buffer whose last use was compute on Graphics.
    /// The next frame can start before the previous GPU dispatch has retired.
    pub fn import_graphics_compute(&mut self, handle: BufferHandle, indirect: bool) -> RdgBufferId {
        let id = self.track_buffer(handle);
        let b = &mut self.buffers[id.0 as usize].whole;
        b.stage = StageFlags::COMPUTE_SHADER;
        b.access = AccessFlags::SHADER_STORAGE_WRITE;
        if indirect {
            b.stage |= StageFlags::DRAW_INDIRECT;
            b.access |= AccessFlags::INDIRECT_COMMAND_READ;
        }
        b.ever_written = true;
        b.last_was_write = true;
        id
    }

    pub fn image_info(&self, id: RdgImageId) -> RenderImageResource {
        self.images[id.0 as usize].res
    }

    /// A declared logical output can disappear when its last writer is disabled
    /// or replaced. Never present an imported image left over from another frame.
    pub fn writes_image(&self, id: RdgImageId) -> bool {
        self.passes.iter().rev().any(|system| {
            system
                .image_slice(&self.pass_images)
                .iter()
                .any(|a| a.id == id && a.usage.is_write())
        })
    }

    pub fn mark_external_output(&mut self, id: RdgImageId) {
        self.external_outputs.insert(id);
    }

    /// Mark an external image output AND declare its required final layout/usage at frame end.
    pub fn mark_external_output_with_usage(&mut self, id: RdgImageId, final_usage: RdgUsage) {
        self.external_outputs.insert(id);
        if let Some(entry) = self
            .external_final_usages
            .iter_mut()
            .find(|(existing, _)| *existing == id)
        {
            entry.1 = final_usage;
        } else {
            self.external_final_usages.push((id, final_usage));
        }
    }

    /// Mark a GPU buffer as a graph output so Dead-Pass Culling preserves its producer chain.
    pub fn mark_external_buffer_output(&mut self, id: RdgBufferId) {
        self.external_buffer_outputs.insert(id);
    }

    /// Graphics-queue systems with whole-image accesses.
    pub fn add_image_system(
        &mut self,
        name: &'static str,
        accesses: Vec<(RdgImageId, RdgUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        self.append_system(
            name,
            RdgQueue::Graphics,
            accesses.into_iter().map(RdgImageAccess::from),
            [],
            kind,
            pinned,
        );
    }

    /// Transfer systems infer all accesses from the typed operands.
    pub fn fill_buffer(&mut self, name: &'static str, buffer: RdgBufferId, value: u32) {
        self.fill_buffer_range(name, RdgQueue::Graphics, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        value: u32,
    ) {
        self.fill_buffer_range(name, queue, buffer, 0, WHOLE_SIZE, value);
    }

    pub fn fill_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        buffer: RdgBufferId,
        offset: DeviceSize,
        size: DeviceSize,
        value: u32,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                value,
            },
            false,
        );
    }

    pub fn copy_buffer(
        &mut self,
        name: &'static str,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.copy_buffer_on_queue(name, RdgQueue::Graphics, src, dst, size);
    }

    pub fn copy_buffer_on_queue(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        src: RdgBufferId,
        dst: RdgBufferId,
        size: u64,
    ) {
        self.copy_buffer_range(
            name,
            queue,
            BufferCopyRange {
                src,
                src_offset: 0,
                dst,
                dst_offset: 0,
                size,
            },
        );
    }

    pub fn copy_buffer_range(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        copy: BufferCopyRange,
    ) {
        self.add_system_ranged(
            name,
            queue,
            Vec::new(),
            Vec::new(),
            GpuCommand::CopyBuffer {
                src: copy.src,
                src_offset: copy.src_offset,
                dst: copy.dst,
                dst_offset: copy.dst_offset,
                size: copy.size,
            },
            false,
        );
    }

    pub fn copy_image_to_buffer(
        &mut self,
        name: &'static str,
        src_image: RdgImageId,
        dst_buffer: RdgBufferId,
    ) {
        self.add_system_ranged(
            name,
            RdgQueue::Graphics,
            Vec::new(),
            Vec::new(),
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            },
            false,
        );
    }

    /// Declare one schedulable GPU operation with whole-buffer accesses.
    pub fn add_system(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<(RdgBufferId, RdgBufferUsage)>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        self.append_system(
            name,
            queue,
            image_accesses,
            buffer_accesses.into_iter().map(RdgBufferRange::from),
            kind,
            pinned,
        );
    }

    /// Declare one schedulable GPU operation with full subresource image accesses and
    /// byte-range buffer accesses.
    pub fn add_system_ranged(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: Vec<RdgImageAccess>,
        buffer_accesses: Vec<RdgBufferRange>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        self.append_system(name, queue, image_accesses, buffer_accesses, kind, pinned);
    }

    // Expand whole-resource shorthand directly into the reused declaration arenas.
    fn append_system(
        &mut self,
        name: &'static str,
        queue: RdgQueue,
        image_accesses: impl IntoIterator<Item = RdgImageAccess>,
        buffer_accesses: impl IntoIterator<Item = RdgBufferRange>,
        kind: GpuCommand,
        pinned: bool,
    ) {
        let img_start = self.pass_images.len() as u32;
        self.pass_images.extend(image_accesses);
        let buf_start = self.pass_buffers.len() as u32;
        self.pass_buffers.extend(buffer_accesses);
        self.declare_operands(buf_start as usize, &kind);
        let img_end = self.pass_images.len() as u32;
        let buf_end = self.pass_buffers.len() as u32;
        self.passes.push(GpuSystem {
            group: self.group,
            name,
            image_accesses: img_start..img_end,
            buffer_accesses: buf_start..buf_end,
            kind,
            queue,
            pinned,
        });
    }

    fn declare_operands(&mut self, buf_start: usize, kind: &GpuCommand) {
        use RdgBufferUsage::*;
        match *kind {
            GpuCommand::FillBuffer {
                buffer,
                offset,
                size,
                ..
            } => self.pass_buffers.push(
                RdgBufferRange::range(buffer, TransferDst, offset, size)
                    .with_overwrite(offset == 0 && size == WHOLE_SIZE),
            ),
            GpuCommand::CopyBuffer {
                src,
                src_offset,
                dst,
                dst_offset,
                size,
            } => {
                self.pass_buffers.extend([
                    RdgBufferRange::range(src, TransferSrc, src_offset, size),
                    RdgBufferRange::range(dst, TransferDst, dst_offset, size),
                ]);
            }
            GpuCommand::CopyImageToBuffer {
                src_image,
                dst_buffer,
            } => {
                self.pass_images
                    .push(RdgImageAccess::all(src_image, RdgUsage::TransferSrc));
                self.pass_buffers
                    .push(RdgBufferRange::whole(dst_buffer, TransferDst));
            }
            GpuCommand::Dispatch {
                size:
                    DispatchSize::Indirect {
                        args_buffer,
                        args_offset,
                    },
                ..
            } => self.declare_dispatch_args(buf_start, args_buffer, args_offset),
            _ => {}
        }
    }

    fn declare_dispatch_args(&mut self, start: usize, buffer: RdgBufferId, offset: DeviceSize) {
        use RdgBufferUsage::*;
        let args = RdgBufferRange::dispatch_args(buffer, offset);
        let mut declared = false;
        for entry in self.pass_buffers[start..]
            .iter_mut()
            .filter(|r| r.id == buffer)
        {
            declared = true;
            if !entry.overlaps(args) {
                continue;
            }
            // Keep the indirect scope on overlapping shader accesses as well, including
            // a partial declaration that would otherwise consume a prior writer's state.
            entry.usage = match entry.usage {
                ComputeStorageRead | AllShaderStorageRead => IndirectAndComputeRead,
                ComputeStorageWrite | ComputeStorageReadWrite | ComputeAtomicOverlap => {
                    IndirectAndComputeReadWrite
                }
                IndirectArgsRead | IndirectAndComputeRead | IndirectAndComputeReadWrite => {
                    entry.usage
                }
                _ => return, // Pre-cull command validation reports the conflicting usage.
            };
            if entry.covers(args) {
                return;
            }
        }
        self.pass_buffers.push(if declared {
            args
        } else {
            // Preserve the whole-buffer fast path when no shader range was declared.
            RdgBufferRange::whole(buffer, IndirectArgsRead)
        });
    }
}
