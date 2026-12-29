//! Optional device-local lifetime ledger. IDs are monotonically allocated
//! generations. A recycled Vulkan handle or descriptor never inherits an ID.
mod audit;
mod frame;
mod images;
pub use frame::{ResourceFrame, ResourceSite};
use images::ImageInfo;
#[cfg(test)]
mod tests;
use anyhow::{Result, ensure};
use ash::vk::{self, Handle};
use engine_rhi::{BufferHandle, DescriptorSetHandle, ImageHandle, ImageViewHandle};
use serde::Serialize;
use std::{
    collections::{BTreeMap, HashMap, VecDeque},
    io::Write,
    sync::{Arc, Mutex},
};

#[derive(Clone, Default)]
pub struct ResourceValidation(Option<Arc<Mutex<Registry>>>);

impl std::fmt::Debug for ResourceValidation {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ResourceValidation")
            .field(&self.enabled())
            .finish()
    }
}
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
enum Key {
    Allocation(u64),
    Buffer(u64),
    Image(u64),
    View(u64),
    Acceleration(u64),
    Descriptor { set: u64, binding: u32, slot: u32 },
}
impl Key {
    fn slot(set: DescriptorSetHandle, binding: u32, slot: u32) -> Self {
        Self::Descriptor {
            set: set.as_raw(),
            binding,
            slot,
        }
    }
}

#[derive(Clone, Copy, Serialize, Debug)]
struct Access {
    frame: u64,
    site: ResourceSite,
    timeline: u64,
}
#[derive(Serialize)]
struct Record {
    id: u64,
    key: Key,
    name: String,
    parent: Option<u64>,
    offset: u64,
    bytes: u64,
    shared_image: bool,
    shared_buffer: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    image: Option<ImageInfo>,
    device_address: u64,
    first_write: Option<Access>,
    last_read: Option<Access>,
    last_use: Option<Access>,
    retire_after: Option<u64>,
    destroyed_at: Option<u64>,
}
impl Record {
    fn protection(&self) -> u64 {
        self.last_use.map_or(0, |u| u.timeline)
    }
}
#[derive(Default, Serialize)]
struct Registry {
    next_id: u64,
    submissions: u64,
    checked_references: u64,
    destroyed: u64,
    #[serde(skip)]
    current: HashMap<Key, u64>,
    #[serde(skip)]
    addresses: BTreeMap<u64, u64>,
    live: BTreeMap<u64, Record>,
    recent: VecDeque<Record>,
    faults: u64,
    errors: Vec<String>,
}
impl Registry {
    fn fault(&mut self, msg: String) {
        self.faults += 1;
        if self.errors.len() < 32 {
            eprintln!("[resource validation] {msg}");
            self.errors.push(msg);
        }
    }
    fn reject(&mut self, frame: u64, e: &anyhow::Error) {
        // Error propagation through later validation gates must not count
        // the same failed frame or shadow the original resource violation.
        if self.faults == 0 {
            self.fault(format!("frame {frame} rejected: {e:#}"));
        }
    }
    fn check(&self) -> Result<()> {
        if let Some(first) = self.errors.first() {
            anyhow::bail!(
                "{} resource lifetime violations, first: {first}",
                self.faults
            )
        }
        Ok(())
    }
    fn create(
        &mut self,
        key: Key,
        name: &str,
        parent: Option<u64>,
        offset: u64,
        bytes: u64,
        address: u64,
    ) -> u64 {
        if let Some(id) = self.current.get(&key) {
            self.fault(format!("{name}: duplicate live {key:?} generation {id}"));
            return 0;
        }
        if let Some(id) = parent
            && !self.live.contains_key(&id)
        {
            self.fault(format!(
                "{name}: unknown parent generation {id} for {key:?}"
            ));
            return 0;
        }
        self.next_id += 1;
        let id = self.next_id;
        self.current.insert(key, id);
        if address != 0 && matches!(key, Key::Buffer(_)) {
            self.addresses.insert(address, id);
        }
        self.live.insert(
            id,
            Record {
                id,
                key,
                name: name.into(),
                parent,
                offset,
                bytes,
                shared_image: false,
                shared_buffer: false,
                image: None,
                device_address: address,
                first_write: None,
                last_read: None,
                last_use: None,
                retire_after: None,
                destroyed_at: None,
            },
        );
        id
    }
    fn child(&mut self, key: Key, name: &str, parent: Key) {
        if let Some(&id) = self.current.get(&parent) {
            self.create(key, name, Some(id), 0, 0, 0);
        } else {
            self.fault(format!("{name}: {key:?} references unknown {parent:?}"));
        }
    }
    fn retire(&mut self, key: Key, timeline: u64) -> bool {
        let Some(&id) = self.current.get(&key) else {
            self.fault(format!("retiring unknown {key:?}"));
            return false;
        };
        let r = self.live.get_mut(&id).unwrap();
        if r.retire_after.is_some() || r.protection() > timeline {
            let msg = format!(
                "{} #{id} {key:?}: invalid retirement {timeline}, prior {:?}, last {:?}",
                r.name, r.retire_after, r.last_use
            );
            self.fault(msg);
            return false;
        }
        r.retire_after = Some(timeline);
        true
    }
    fn destroy(&mut self, key: Key, completed: u64) {
        let Some(id) = self.current.remove(&key) else {
            self.fault(format!("destroying unknown {key:?}"));
            return;
        };
        let mut r = self.live.remove(&id).unwrap();
        if r.device_address != 0 && matches!(key, Key::Buffer(_)) {
            self.addresses.remove(&r.device_address);
        }
        if r.protection() > completed || r.retire_after.is_some_and(|n| n > completed) {
            self.fault(format!(
                "{} #{id} {key:?} destroyed at {completed}, retired {:?}, last use {:?}",
                r.name, r.retire_after, r.last_use
            ));
        }
        self.destroyed += 1;
        r.destroyed_at = Some(completed);
        if self.recent.len() == 4096 {
            self.recent.pop_front();
        }
        self.recent.push_back(r);
    }
}

#[derive(Debug, Default, Clone, Copy, Serialize)]
pub struct ValidationStats {
    pub created: u64,
    pub live: usize,
    pub destroyed: u64,
    pub submissions: u64,
    pub checked_references: u64,
    pub faults: u64,
}
impl ResourceValidation {
    pub fn capture() -> Self {
        Self(Some(Arc::default()))
    }
    #[inline]
    pub fn enabled(&self) -> bool {
        self.0.is_some()
    }
    pub fn stats(&self) -> ValidationStats {
        self.0
            .as_ref()
            .map(|state| {
                let r = state.lock().unwrap();
                ValidationStats {
                    created: r.next_id,
                    live: r.live.len(),
                    destroyed: r.destroyed,
                    submissions: r.submissions,
                    checked_references: r.checked_references,
                    faults: r.faults,
                }
            })
            .unwrap_or_default()
    }
    /// Run only once all runtime/device owners have been dropped.
    pub fn finish(&self) -> Result<()> {
        if let Some(state) = &self.0 {
            let r = state.lock().unwrap();
            r.check()?;
            ensure!(
                r.live.is_empty(),
                "{} tracked GPU resources still alive, first: {:?}",
                r.live.len(),
                r.live.values().next().map(|v| (&v.name, v.id))
            );
        }
        Ok(())
    }
    pub fn report(&self, mut writer: impl Write) -> Result<()> {
        if let Some(state) = &self.0 {
            serde_json::to_writer(&mut writer, &*state.lock().unwrap())?;
            writer.flush()?;
        }
        Ok(())
    }
    pub(crate) fn allocation(&self, name: &str, offset: u64, bytes: u64) -> u64 {
        self.0.as_ref().map_or(0, |state| {
            let mut r = state.lock().unwrap();
            let id = r.next_id + 1;
            r.create(Key::Allocation(id), name, None, offset, bytes, 0)
        })
    }
    pub(crate) fn bind_buffer(&self, buffer: &crate::GpuBuffer, name: &str, allocation: u64) {
        if let Some(state) = &self.0 {
            state.lock().unwrap().create(
                Key::Buffer(buffer.handle.as_raw()),
                name,
                Some(allocation),
                0,
                buffer.size,
                buffer.device_address,
            );
        }
    }
    pub(crate) fn bind_aliased_buffer(
        &self,
        buffer: &crate::GpuBuffer,
        name: &str,
        allocation: u64,
        offset: u64,
        bytes: u64,
    ) {
        if let Some(state) = &self.0 {
            let mut r = state.lock().unwrap();
            let key = Key::Buffer(buffer.handle.as_raw());
            // Pass address = 0 so distinct aliased VkBuffers sharing a physical offset
            // never collide in the unique BDA lookup table `r.addresses`.
            let id = r.create(key, name, Some(allocation), offset, bytes, 0);
            if let Some(record) = r.live.get_mut(&id) {
                record.shared_buffer = true;
            }
        }
    }
    pub(crate) fn bind_image(
        &self,
        image: &crate::GpuImage,
        name: &str,
        allocation: u64,
        offset: u64,
        bytes: u64,
    ) {
        if let Some(state) = &self.0 {
            let mut r = state.lock().unwrap();
            let key = Key::Image(image.handle.as_raw());
            let id = r.create(key, name, Some(allocation), offset, bytes, 0);
            if let Some(record) = r.live.get_mut(&id) {
                record.shared_image = image.transient_heap().is_some();
                record.image = Some(ImageInfo::new(image.format, image.extent, image.mip_levels));
            }
            r.create(Key::View(image.view.as_raw()), name, Some(id), 0, 0, 0);
        }
    }
    pub(crate) fn view(&self, image: ImageHandle, view: ImageViewHandle) {
        if let Some(state) = &self.0 {
            state.lock().unwrap().child(
                Key::View(view.as_raw()),
                "mip view",
                Key::Image(image.as_raw()),
            );
        }
    }
    pub(crate) fn acceleration(
        &self,
        accel: vk::AccelerationStructureKHR,
        buffer: BufferHandle,
        label: &'static str,
    ) {
        if let Some(state) = &self.0 {
            state.lock().unwrap().child(
                Key::Acceleration(accel.as_raw()),
                label,
                Key::Buffer(buffer.as_raw()),
            );
        }
    }
    pub(crate) fn binding(
        &self,
        set: DescriptorSetHandle,
        binding: u32,
        slot: u32,
        view: ImageViewHandle,
    ) {
        if let Some(state) = &self.0 {
            state.lock().unwrap().child(
                Key::slot(set, binding, slot),
                "bindless",
                Key::View(view.as_raw()),
            );
        }
    }
    pub(crate) fn retire(
        &self,
        set: DescriptorSetHandle,
        binding: u32,
        slot: u32,
        at: u64,
    ) -> bool {
        self.0
            .as_ref()
            .is_none_or(|r| r.lock().unwrap().retire(Key::slot(set, binding, slot), at))
    }
    pub(crate) fn reclaim(
        &self,
        set: DescriptorSetHandle,
        binding: u32,
        slot: u32,
        completed: u64,
    ) {
        if let Some(r) = &self.0 {
            r.lock()
                .unwrap()
                .destroy(Key::slot(set, binding, slot), completed);
        }
    }
}
impl crate::VulkanDevice {
    fn at_release(&self, f: impl FnOnce(&mut Registry, u64)) {
        if let Some(state) = &self.validation.0 {
            let completed = self.completed_graphics_timeline().unwrap_or(0);
            f(&mut state.lock().unwrap(), completed);
        }
    }
    pub(crate) fn release_allocation(&self, id: u64) {
        if id != 0 {
            self.at_release(|r, t| r.destroy(Key::Allocation(id), t))
        }
    }
    pub(crate) fn release_buffer(&self, buffer: BufferHandle) {
        self.at_release(|r, t| r.destroy(Key::Buffer(buffer.as_raw()), t));
    }
    pub(crate) fn release_image(&self, image: ImageHandle, view: ImageViewHandle) {
        self.at_release(|r, t| {
            r.destroy(Key::View(view.as_raw()), t);
            r.destroy(Key::Image(image.as_raw()), t);
        });
    }
    pub(crate) fn release_view(&self, view: ImageViewHandle) {
        self.at_release(|r, t| r.destroy(Key::View(view.as_raw()), t));
    }
    pub(crate) fn release_acceleration(&self, accel: vk::AccelerationStructureKHR) {
        self.at_release(|r, t| r.destroy(Key::Acceleration(accel.as_raw()), t));
    }
    pub(crate) fn release_heap(&self, heap: DescriptorSetHandle) {
        self.at_release(|r, t| {
            let slots: Vec<_> = r
                .current
                .keys()
                .filter(|k| matches!(k,Key::Descriptor{set,..} if *set==heap.as_raw()))
                .copied()
                .collect();
            for key in slots {
                r.destroy(key, t);
            }
        });
    }
}
