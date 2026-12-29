use super::{MockCmd, MockImmediateEncoder};
use crate::{BufferHandle, ImageHandle, ImageLayout, ImageViewHandle, ImmediateEncoder};
use anyhow::{Result, ensure};
use std::sync::Mutex;
use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Headless mock buffer implementing [`crate::RhiBuffer`] for zero-GPU unit tests.
pub struct MockRhiBuffer {
    pub name: String,
    pub handle: BufferHandle,
    pub device_address: u64,
    pub bytes: Vec<u8>,
}

impl crate::RhiBuffer for MockRhiBuffer {
    fn handle(&self) -> BufferHandle {
        self.handle
    }
    fn device_address(&self) -> u64 {
        self.device_address
    }
    fn size(&self) -> u64 {
        self.bytes.len() as u64
    }
    fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        ensure!(
            offset <= self.bytes.len() && data.len() <= self.bytes.len() - offset,
            "MockRhiBuffer '{}' write out of bounds: {offset} + {} > {}",
            self.name,
            data.len(),
            self.bytes.len()
        );
        self.bytes[offset..offset + data.len()].copy_from_slice(data);
        Ok(())
    }
}

/// Headless mock 2D image implementing [`crate::RhiImage`] for zero-GPU unit tests.
pub struct MockRhiImage {
    pub name: String,
    pub handle: ImageHandle,
    pub view: ImageViewHandle,
    pub extent: crate::Extent3D,
    pub format: crate::Format,
    pub aspect: crate::ImageAspect,
    pub mip_levels: u32,
}

impl crate::RhiImage for MockRhiImage {
    fn handle(&self) -> ImageHandle {
        self.handle
    }
    fn view(&self) -> ImageViewHandle {
        self.view
    }
    fn extent(&self) -> crate::Extent3D {
        self.extent
    }
    fn format(&self) -> crate::Format {
        self.format
    }
    fn aspect(&self) -> crate::ImageAspect {
        self.aspect
    }
    fn mip_levels(&self) -> u32 {
        self.mip_levels
    }
}

/// Headless mock [`crate::RhiDevice`] assigning deterministic handles, BDAs, and bindless slots.
pub struct MockRhiDevice {
    capabilities: crate::DeviceCapabilities,
    next_id: AtomicU64,
    next_address: AtomicU64,
    next_sampled: AtomicU32,
    next_storage: AtomicU32,
    pub immediate_cmds: Mutex<Vec<MockCmd>>,
}

impl Default for MockRhiDevice {
    fn default() -> Self {
        Self::new(crate::DeviceCapabilities::default())
    }
}

impl MockRhiDevice {
    pub fn new(capabilities: crate::DeviceCapabilities) -> Self {
        Self {
            capabilities,
            next_id: AtomicU64::new(1),
            next_address: AtomicU64::new(0x1000_0000),
            next_sampled: AtomicU32::new(0),
            next_storage: AtomicU32::new(0),
            immediate_cmds: Mutex::new(Vec::new()),
        }
    }
}

impl crate::RhiDevice for MockRhiDevice {
    fn capabilities(&self) -> crate::DeviceCapabilities {
        self.capabilities
    }

    fn create_buffer(&self, desc: crate::RhiBufferDesc<'_>) -> Result<Box<dyn crate::RhiBuffer>> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let size = usize::try_from(desc.size.max(16))?;
        let mut bytes = Vec::new();
        bytes.try_reserve_exact(size)?;
        bytes.resize(size, 0);
        // Reserve the entire buffer footprint, including its last partial page.
        let device_address = self
            .next_address
            .fetch_add((size as u64).next_multiple_of(4096), Ordering::Relaxed);
        Ok(Box::new(MockRhiBuffer {
            name: desc.name.to_owned(),
            handle: BufferHandle::from_raw(id),
            device_address,
            bytes,
        }))
    }

    fn create_image_2d(&self, desc: crate::RhiImageDesc<'_>) -> Result<Box<dyn crate::RhiImage>> {
        let id = self.next_id.fetch_add(2, Ordering::Relaxed);
        Ok(Box::new(MockRhiImage {
            name: desc.name.to_owned(),
            handle: ImageHandle::from_raw(id),
            view: ImageViewHandle::from_raw(id + 1),
            extent: crate::Extent3D {
                width: desc.width,
                height: desc.height,
                depth: 1,
            },
            format: desc.format,
            aspect: desc.aspect,
            mip_levels: desc.mip_levels,
        }))
    }

    fn register_sampled_image(&self, _view: ImageViewHandle, _layout: ImageLayout) -> u32 {
        self.next_sampled.fetch_add(1, Ordering::Relaxed)
    }

    fn register_storage_image(&self, _view: ImageViewHandle) -> u32 {
        self.next_storage.fetch_add(1, Ordering::Relaxed)
    }

    fn retire_sampled_image(&self, _slot: u32, _retire_timeline: u64) {}

    fn retire_storage_image(&self, _slot: u32, _retire_timeline: u64) {}

    fn immediate_submit(&self, record: &mut dyn FnMut(&dyn ImmediateEncoder)) -> Result<()> {
        let enc = MockImmediateEncoder::new();
        record(&enc);
        self.immediate_cmds
            .lock()
            .unwrap()
            .extend(enc.take_commands());
        Ok(())
    }
}
