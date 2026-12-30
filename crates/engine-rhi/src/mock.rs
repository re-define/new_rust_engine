//! Headless backend-agnostic resource audit double for unit testing RDG manifests
//! without a Vulkan driver or GPU.

use crate::commands::{ResourceAuditFrame, ResourceSiteDesc};
use crate::handles::{BufferHandle, ImageHandle, ImageViewHandle};
use anyhow::{Result, ensure};
use std::any::Any;
use std::collections::HashMap;
use std::ops::Range;
use std::sync::Mutex;

/// Recorded image/buffer audit event observed by [`MockResourceAudit`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MockAuditAccess {
    pub site: ResourceSiteDesc,
    pub write: bool,
}

/// Physical transient alias span `(heap_id, byte_range)` recorded by [`MockResourceAudit`].
pub type AliasSpan = (u32, Range<u64>);

/// Headless [`ResourceAuditFrame`] double for validating RDG manifests without Vulkan.
#[derive(Debug, Default)]
pub struct MockResourceAudit {
    pub strict_imports: bool,
    pub imported_images: HashMap<ImageHandle, (ImageViewHandle, Option<AliasSpan>)>,
    pub imported_buffers: HashMap<BufferHandle, Option<AliasSpan>>,
    pub image_slots: Vec<(ImageHandle, u32, u32)>,
    pub image_audits: Vec<(ImageHandle, MockAuditAccess)>,
    pub buffer_audits: Vec<(BufferHandle, MockAuditAccess)>,
    pub rejections: Mutex<Vec<String>>,
    pub executed_signals: Mutex<Vec<u64>>,
}

impl MockResourceAudit {
    pub fn strict() -> Self {
        Self {
            strict_imports: true,
            ..Self::default()
        }
    }
}

impl ResourceAuditFrame for MockResourceAudit {
    fn as_any(&self) -> &dyn Any {
        self
    }

    fn as_any_mut(&mut self) -> &mut dyn Any {
        self
    }

    fn import_image(
        &mut self,
        image: ImageHandle,
        view: ImageViewHandle,
        alias: Option<(u32, Range<u64>)>,
    ) {
        self.imported_images.insert(image, (view, alias));
    }

    fn image_slot(&mut self, image: ImageHandle, binding: u32, slot: u32) {
        self.image_slots.push((image, binding, slot));
    }

    fn import_buffer(&mut self, buffer: BufferHandle, alias: Option<(u32, Range<u64>)>) {
        self.imported_buffers.insert(buffer, alias);
    }

    fn record_rejection(&self, error: &anyhow::Error) {
        self.rejections.lock().unwrap().push(error.to_string());
    }

    fn audit_image(
        &mut self,
        image: ImageHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        if self.strict_imports {
            ensure!(
                self.imported_images.contains_key(&image),
                "MockResourceAudit: image {image:?} used at {site:?} was never imported"
            );
        }
        self.image_audits
            .push((image, MockAuditAccess { site, write }));
        Ok(())
    }

    fn audit_buffer(
        &mut self,
        buffer: BufferHandle,
        site: ResourceSiteDesc,
        write: bool,
    ) -> Result<()> {
        if self.strict_imports {
            ensure!(
                self.imported_buffers.contains_key(&buffer),
                "MockResourceAudit: buffer {buffer:?} used at {site:?} was never imported"
            );
        }
        self.buffer_audits
            .push((buffer, MockAuditAccess { site, write }));
        Ok(())
    }

    fn audit_sampled_slot(&mut self, _slot: u32, _site: ResourceSiteDesc) -> Result<()> {
        Ok(())
    }

    fn audit_device_address(
        &mut self,
        _address: u64,
        _size: u64,
        _site: ResourceSiteDesc,
        _write: bool,
    ) -> Result<()> {
        Ok(())
    }

    fn before_execute(&self, signal: u64) -> Result<()> {
        self.executed_signals.lock().unwrap().push(signal);
        Ok(())
    }
}
