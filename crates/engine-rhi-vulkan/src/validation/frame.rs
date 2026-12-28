use super::{Access, ImageInfo, Key, Registry, ResourceValidation};
use crate::{CompiledPassSubmit, RhiFramePacket, mega::AccelerationBuild};
use anyhow::{Context, Result, ensure};
use ash::vk::{self, Handle};
use engine_rhi::{
    BufferHandle, DescriptorSetHandle, ImageHandle, ImageLayout, ImageViewHandle,
    ResourceAuditFrame, ResourceSiteDesc, WHOLE_SIZE,
};
use serde::Serialize;
use std::{
    collections::HashMap,
    ops::Range,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
    },
};

#[derive(Clone, Copy, Debug, Serialize)]
pub struct ResourceSite {
    pub system: &'static str,
    pub pass: &'static str,
    pub queue: &'static str,
}
impl ResourceSite {
    pub fn new(system: &'static str, pass: &'static str, queue: &'static str) -> Self {
        Self {
            system,
            pass,
            queue,
        }
    }
}
#[derive(Default)]
struct Usage {
    first_write: Option<ResourceSite>,
    last_read: Option<ResourceSite>,
    last: Option<ResourceSite>,
}
/// A manifest travels with the packet. It does not keep any GPU object alive.
/// Generations freeze when the graph imports the resource, before lowering.
pub struct ResourceFrame {
    registry: Arc<Mutex<Registry>>,
    frame: u64,
    set: DescriptorSetHandle,
    expected: HashMap<Key, u64>,
    image_children: HashMap<u64, Vec<Key>>,
    alias_heaps: HashMap<u32, u64>,
    uses: HashMap<u64, Usage>,
}
impl ResourceValidation {
    pub fn frame(&self, frame: u64, set: DescriptorSetHandle) -> Option<Box<ResourceFrame>> {
        Some(Box::new(ResourceFrame {
            registry: self.0.clone()?,
            frame,
            set,
            expected: HashMap::new(),
            image_children: HashMap::new(),
            alias_heaps: HashMap::new(),
            uses: HashMap::new(),
        }))
    }
    pub(crate) fn reserve(&self, packet: &mut RhiFramePacket, timeline: &AtomicU64) -> Result<u64> {
        let Some(registry) = &self.0 else {
            return Ok(timeline.fetch_add(1, Ordering::AcqRel) + 1);
        };
        let mut boxed: Box<dyn ResourceAuditFrame> = packet.resources.take().unwrap_or_else(|| {
            self.frame(packet.frame_index, DescriptorSetHandle::null())
                .unwrap()
        });
        let result = if let Some(frame) = boxed.as_any_mut().downcast_mut::<ResourceFrame>() {
            if Arc::ptr_eq(registry, &frame.registry) && frame.frame == packet.frame_index {
                frame
                    .inspect_commands(packet)
                    .and_then(|_| frame.commit(timeline))
            } else {
                Err(anyhow::anyhow!(
                    "resource manifest belongs to a different device or frame"
                ))
            }
        } else {
            Err(anyhow::anyhow!(
                "resource manifest is not a Vulkan ResourceFrame"
            ))
        };
        packet.resources = Some(boxed);
        result.inspect_err(|e| registry.lock().unwrap().reject(packet.frame_index, e))
    }
}
impl ResourceFrame {
    /// Keep rejected graph/submit checks in the report even if no signal was reserved.
    pub fn record_rejection(&self, error: &anyhow::Error) {
        self.registry.lock().unwrap().reject(self.frame, error);
    }
    fn image_info(&self, image: ImageHandle) -> Result<ImageInfo> {
        let id = self.expected[&Key::Image(image.as_raw())];
        self.registry
            .lock()
            .unwrap()
            .live
            .get(&id)
            .and_then(|v| v.image)
            .with_context(|| format!("image #{id} missing copy layout"))
    }
    pub fn import_buffer(&mut self, buffer: BufferHandle) {
        self.import_buffer_with_alias(buffer, None);
    }

    pub fn import_buffer_with_alias(
        &mut self,
        buffer: BufferHandle,
        alias: Option<(u32, Range<u64>)>,
    ) {
        let k = Key::Buffer(buffer.as_raw());
        let mut r = self.registry.lock().unwrap();
        let id = *self
            .expected
            .entry(k)
            .or_insert_with(|| r.current.get(&k).copied().unwrap_or(0));
        if id == 0 {
            return;
        }
        if let Some((shared_buffer, name, allocation, actual)) = r.live.get(&id).map(|rec| {
            (
                rec.shared_buffer,
                rec.name.clone(),
                rec.parent.unwrap_or(0),
                rec.offset..rec.offset + rec.bytes,
            )
        }) {
            if alias.is_none() && shared_buffer {
                r.fault(format!(
                    "frame {}: missing alias region for buffer #{id} ({name})",
                    self.frame
                ));
            }
            if let Some((heap, range)) = alias {
                if range != actual
                    || self
                        .alias_heaps
                        .get(&heap)
                        .is_some_and(|&v| v != allocation)
                    || self
                        .alias_heaps
                        .iter()
                        .any(|(&h, &a)| a == allocation && h != heap)
                {
                    let msg = format!(
                        "{name} #{id}: declared buffer heap {heap} {range:?}, bound allocation {allocation} {actual:?}",
                    );
                    r.fault(msg);
                }
                self.alias_heaps.insert(heap, allocation);
            }
        }
    }
    pub fn import_image(
        &mut self,
        image: ImageHandle,
        view: ImageViewHandle,
        alias: Option<(u32, Range<u64>)>,
    ) {
        let mut r = self.registry.lock().unwrap();
        let key = Key::Image(image.as_raw());
        let Some(&id) = r.current.get(&key) else {
            r.fault(format!("frame {}: import of unknown {key:?}", self.frame));
            return;
        };
        self.expected.entry(key).or_insert(id);
        if alias.is_none() && r.live[&id].shared_image {
            r.fault(format!(
                "frame {}: missing alias region for image #{id}",
                self.frame
            ));
        }
        if let Some((heap, range)) = alias {
            let record = &r.live[&id];
            let allocation = record.parent.unwrap();
            let actual = record.offset..record.offset + record.bytes;
            if range != actual
                || self
                    .alias_heaps
                    .get(&heap)
                    .is_some_and(|&v| v != allocation)
                || self
                    .alias_heaps
                    .iter()
                    .any(|(&h, &a)| a == allocation && h != heap)
            {
                let msg = format!(
                    "{} #{id}: declared heap {heap} {range:?}, bound allocation {allocation} {actual:?}",
                    record.name
                );
                r.fault(msg);
            }
            self.alias_heaps.insert(heap, allocation);
        }
        let vk = Key::View(view.as_raw());
        if let Some(&v) = r.current.get(&vk)
            && r.live[&v].parent == Some(id)
        {
            self.expected.entry(vk).or_insert(v);
            self.image_children.entry(id).or_default().push(vk);
        } else {
            r.fault(format!(
                "frame {}: wrong {vk:?} for {key:?} #{id}",
                self.frame
            ));
        }
    }
    pub fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32) {
        if slot == u32::MAX {
            return;
        }
        let mut r = self.registry.lock().unwrap();
        let key = Key::slot(self.set, binding, slot);
        let image_key = Key::Image(image.as_raw());
        if let Some(&id) = r.current.get(&key)
            && let Some(&target) = self.expected.get(&image_key)
            && let Some(view) = r.live[&id].parent.and_then(|v| r.live.get(&v))
            && view.parent == Some(target)
        {
            self.expected.entry(key).or_insert(id);
            self.image_children.entry(target).or_default().push(key);
        } else {
            r.fault(format!(
                "frame {}: {key:?} does not point into {image_key:?}",
                self.frame
            ));
        }
    }
    pub fn sampled_slot(&mut self, slot: u32, site: ResourceSite) -> Result<()> {
        self.touch(Key::slot(self.set, 0, slot), site, false)
            .map(|_| ())
    }
    fn touch(&mut self, key: Key, site: ResourceSite, write: bool) -> Result<u64> {
        let r = self.registry.lock().unwrap();
        let Some(&id) = r.current.get(&key) else {
            anyhow::bail!("frame {} {site:?}: use of unregistered {key:?}", self.frame)
        };
        let expected = *self.expected.entry(key).or_insert(id);
        ensure!(
            expected == id,
            "frame {} {site:?}: stale {key:?} #{expected}, now #{id}",
            self.frame
        );
        let mut next = Some(id);
        while let Some(generation) = next {
            let record = r.live.get(&generation).with_context(|| {
                format!(
                    "frame {} {site:?}: {key:?} lost parent #{generation}",
                    self.frame
                )
            })?;
            ensure!(
                record.retire_after.is_none(),
                "frame {} {site:?}: {} #{generation} retired at {:?}",
                self.frame,
                record.name,
                record.retire_after
            );
            let usage = self.uses.entry(generation).or_default();
            // Uploads are attached after graph lowering but execute first.
            if site.system == "Uploads" && usage.last.is_some() {
                if write {
                    usage.first_write = Some(site)
                } else {
                    usage.last_read.get_or_insert(site);
                }
            } else if site.system != "RHI" || usage.last.is_none() {
                if write {
                    usage.first_write.get_or_insert(site);
                } else {
                    usage.last_read = Some(site);
                }
                usage.last = Some(site);
            }
            next = record.parent;
        }
        Ok(id)
    }
    pub fn buffer(&mut self, handle: BufferHandle, site: ResourceSite, write: bool) -> Result<()> {
        self.touch(Key::Buffer(handle.as_raw()), site, write)
            .map(|_| ())
    }
    pub fn image(&mut self, handle: ImageHandle, site: ResourceSite, write: bool) -> Result<()> {
        let id = self.touch(Key::Image(handle.as_raw()), site, write)?;
        if let Some(children) = self.image_children.remove(&id) {
            for &child in &children {
                self.touch(child, site, write)?;
            }
            self.image_children.insert(id, children);
        }
        Ok(())
    }
    pub fn device_address(
        &mut self,
        address: u64,
        size: u64,
        site: ResourceSite,
        write: bool,
    ) -> Result<()> {
        let (key, offset) = {
            let r = self.registry.lock().unwrap();
            let (&base, &id) = r
                .addresses
                .range(..=address)
                .next_back()
                .with_context(|| format!("{site:?}: unknown device address {address:#x}"))?;
            (r.live[&id].key, address - base)
        };
        self.range(key, offset, size, site, write)
    }
    pub(crate) fn acceleration(
        &mut self,
        handle: vk::AccelerationStructureKHR,
        site: ResourceSite,
    ) -> Result<()> {
        self.touch(Key::Acceleration(handle.as_raw()), site, true)
            .map(|_| ())
    }
    fn range(
        &mut self,
        key: Key,
        offset: u64,
        size: u64,
        site: ResourceSite,
        write: bool,
    ) -> Result<()> {
        let id = self.touch(key, site, write)?;
        let r = self.registry.lock().unwrap();
        let record = r
            .live
            .get(&id)
            .context("resource disappeared during range validation")?;
        let effective_size = if size == WHOLE_SIZE {
            ensure!(
                offset < record.bytes,
                "frame {} {site:?}: {} #{id} WHOLE_SIZE offset {offset} >= {} bytes",
                self.frame,
                record.name,
                record.bytes
            );
            record.bytes - offset
        } else {
            size
        };
        ensure!(
            effective_size > 0
                && offset
                    .checked_add(effective_size)
                    .is_some_and(|end| end <= record.bytes),
            "frame {} {site:?}: {} #{id} range [{offset}, +{effective_size}) exceeds {} bytes",
            self.frame,
            record.name,
            record.bytes
        );
        Ok(())
    }
    fn inspect_commands(&mut self, packet: &RhiFramePacket) -> Result<()> {
        let copy = ResourceSite::new("Uploads", "BufferCopy", "Transfer");
        for c in &packet.transfer_copies {
            self.range(
                Key::Buffer(c.src_buffer.as_raw()),
                c.src_offset,
                c.size,
                copy,
                false,
            )?;
            self.range(
                Key::Buffer(c.dst_buffer.as_raw()),
                c.dst_offset,
                c.size,
                copy,
                true,
            )?;
        }
        for c in &packet.image_copies {
            let queue = if c.old_layout == ImageLayout::Undefined {
                "Transfer"
            } else {
                "Graphics"
            };
            let site = ResourceSite::new("Uploads", "ImageCopy", queue);
            self.image(c.dst_image, site, true)?;
            let layout = self.image_info(c.dst_image)?;
            ensure!(
                c.mip_levels <= layout.mips && !c.regions.is_empty(),
                "{site:?}: invalid mip range or empty upload"
            );
            for region in &c.regions {
                ensure!(
                    region.mip_level < c.mip_levels,
                    "{site:?}: invalid mip level {}",
                    region.mip_level
                );
                self.range(
                    Key::Buffer(c.src_buffer.as_raw()),
                    region.buffer_offset,
                    layout
                        .bytes(region.mip_level, region.dst_offset, region.extent)
                        .with_context(|| format!("{site:?} uploading {:?}", c.dst_image))?,
                    site,
                    false,
                )?;
            }
        }
        for batch in &packet.batches {
            for pass in &batch.passes {
                self.audit_compiled_pass(batch.queue, pass)?;
            }
        }
        if let Some((image, _)) = packet.present_blit_src {
            self.image(
                image,
                ResourceSite::new("Present", "Blit", "Graphics"),
                false,
            )?;
        }
        Ok(())
    }

    pub(crate) fn audit_compiled_pass(
        &mut self,
        queue_kind: crate::RhiQueueKind,
        pass: &CompiledPassSubmit,
    ) -> Result<()> {
        let queue = match queue_kind {
            crate::RhiQueueKind::Graphics => "Graphics",
            crate::RhiQueueKind::AsyncCompute => "Compute",
            crate::RhiQueueKind::Transfer => "Transfer",
        };
        let site = |name| ResourceSite::new("RHI", name, queue);
        use CompiledPassSubmit::*;
        match pass {
            External { name, images, .. } => {
                for &(image, view, write) in images {
                    self.image(image, site(name), write)?;
                    self.touch(Key::View(view.as_raw()), site(name), write)?;
                }
            }
            Acceleration { name, build, .. } => {
                let vk_build = build
                    .as_any()
                    .downcast_ref::<AccelerationBuild>()
                    .context("expected Vulkan AccelerationBuild")?;
                vk_build.validate(self, site(name))?;
            }
            GraphicsSecondary { rendering, .. } => {
                for a in rendering
                    .color_attachments
                    .iter()
                    .chain(rendering.depth_attachment.iter())
                {
                    self.touch(Key::View(a.view.as_raw()), site("Attachment"), true)?;
                }
            }
            ComputeDispatchIndirect {
                name,
                args_buffer,
                args_offset,
                ..
            } => {
                self.range(
                    Key::Buffer(args_buffer.as_raw()),
                    *args_offset,
                    12,
                    site(name),
                    false,
                )?;
            }
            CopyImageToBuffer {
                name,
                src_image,
                dst_buffer,
                extent,
                ..
            } => {
                self.image(*src_image, site(name), false)?;
                let bytes = self.image_info(*src_image)?.bytes(0, [0; 3], *extent)?;
                self.range(Key::Buffer(dst_buffer.as_raw()), 0, bytes, site(name), true)?;
            }
            ClearColorImage { name, image, .. } => {
                self.image(*image, site(name), true)?;
            }
            CopyBuffer {
                name,
                src,
                src_offset,
                dst,
                dst_offset,
                size,
                ..
            } => {
                self.range(
                    Key::Buffer(src.as_raw()),
                    *src_offset,
                    *size,
                    site(name),
                    false,
                )?;
                self.range(
                    Key::Buffer(dst.as_raw()),
                    *dst_offset,
                    *size,
                    site(name),
                    true,
                )?;
            }
            FillBuffer {
                name,
                buffer,
                offset,
                size,
                ..
            } => {
                if *offset == 0 && *size == WHOLE_SIZE {
                    self.buffer(*buffer, site(name), true)?;
                } else {
                    self.range(
                        Key::Buffer(buffer.as_raw()),
                        *offset,
                        *size,
                        site(name),
                        true,
                    )?;
                }
            }
            ComputeDispatch { .. }
            | ParallelSecondary { .. }
            | BarrierOnly { .. }
            | SetSplitEvent { .. }
            | WaitSplitEvent { .. } => {}
        }
        Ok(())
    }
    fn commit(&self, timeline: &AtomicU64) -> Result<u64> {
        let mut r = self.registry.lock().unwrap();
        r.check()?;
        for (&id, u) in &self.uses {
            let record = r.live.get(&id).with_context(|| {
                format!(
                    "frame {} {:?}: resource #{id} destroyed after recording",
                    self.frame, u.last
                )
            })?;
            ensure!(
                record.retire_after.is_none(),
                "frame {} {:?}: {} #{id} retired before submission",
                self.frame,
                u.last,
                record.name
            );
        }
        // Check the complete set before reserving a value. A rejected frame
        // must not leave an unsignallable hole in the graphics timeline.
        let signal = timeline.fetch_add(1, Ordering::AcqRel) + 1;
        let stamp = |site| Access {
            frame: self.frame,
            site,
            timeline: signal,
        };
        for (&id, u) in &self.uses {
            let record = r.live.get_mut(&id).unwrap();
            record.first_write = record.first_write.or_else(|| u.first_write.map(stamp));
            record.last_read = u.last_read.map(stamp).or(record.last_read);
            record.last_use = u.last.map(stamp);
        }
        r.checked_references += self.uses.len() as u64;
        r.submissions += 1;
        Ok(signal)
    }
    pub(crate) fn before_execute(&self, signal: u64) -> Result<()> {
        let r = self.registry.lock().unwrap();
        r.check()?;
        for (&id, u) in &self.uses {
            ensure!(
                r.live.get(&id).is_some_and(|rec| rec.protection() >= signal
                    && rec.retire_after.is_none_or(|t| t >= signal)),
                "frame {} {:?}: resource #{id} no longer protected through timeline {signal}",
                self.frame,
                u.last
            );
        }
        Ok(())
    }
}

impl ResourceAuditFrame for ResourceFrame {
    fn as_any(&self) -> &dyn std::any::Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn std::any::Any {
        self
    }

    fn import_image(
        &mut self,
        image: ImageHandle,
        view: ImageViewHandle,
        alias: Option<(u32, Range<u64>)>,
    ) {
        ResourceFrame::import_image(self, image, view, alias);
    }

    fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32) {
        ResourceFrame::image_slot(self, image, binding, slot);
    }

    fn import_buffer(&mut self, buffer: BufferHandle, alias: Option<(u32, Range<u64>)>) {
        ResourceFrame::import_buffer_with_alias(self, buffer, alias);
    }

    fn record_rejection(&self, error: &anyhow::Error) {
        ResourceFrame::record_rejection(self, error);
    }

    fn audit_image(
        &mut self,
        image: ImageHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        ResourceFrame::image(
            self,
            image,
            ResourceSite::new(site.system, site.pass, site.queue),
            write,
        )
    }

    fn audit_buffer(
        &mut self,
        buffer: BufferHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        ResourceFrame::buffer(
            self,
            buffer,
            ResourceSite::new(site.system, site.pass, site.queue),
            write,
        )
    }

    fn audit_sampled_slot(&mut self, slot: u32, site: ResourceSiteDesc) -> Result<()> {
        ResourceFrame::sampled_slot(
            self,
            slot,
            ResourceSite::new(site.system, site.pass, site.queue),
        )
    }

    fn audit_device_address(
        &mut self,
        address: u64,
        size: u64,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        ResourceFrame::device_address(
            self,
            address,
            size,
            ResourceSite::new(site.system, site.pass, site.queue),
            write,
        )
    }

    fn audit_pass(&mut self, queue: crate::RhiQueueKind, pass: &CompiledPassSubmit) -> Result<()> {
        ResourceFrame::audit_compiled_pass(self, queue, pass)
    }

    fn before_execute(&self, signal: u64) -> Result<()> {
        ResourceFrame::before_execute(self, signal)
    }
}
