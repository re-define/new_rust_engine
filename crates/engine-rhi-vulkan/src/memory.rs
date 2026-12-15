//! One allocation owner per device. Physical allocations are charged once,
//! including shared image heaps, and remain live through timeline retirement.
mod inventory;
pub use inventory::{GpuAllocationReport, GpuMemoryBlock, GpuMemoryChunk};
#[cfg(test)]
mod tests;

use crate::{VulkanDevice, vk};
use anyhow::{Context, Result};
use gpu_allocator::{
    MemoryLocation,
    vulkan::{Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc},
};
use std::sync::{Arc, Mutex};

/// Purpose is independent of memory placement. An upload may be device-local.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum MemoryClass {
    Scene,
    Geometry,
    GeometryPool,
    Texture,
    TexturePool,
    Shadow,
    Visibility,
    Frame,
    Target,
    Transient,
    RayTracing,
    Compute,
    Upload,
    Readback,
}

impl MemoryClass {
    pub const ALL: [Self; Self::Readback as usize + 1] = [
        Self::Scene,
        Self::Geometry,
        Self::GeometryPool,
        Self::Texture,
        Self::TexturePool,
        Self::Shadow,
        Self::Visibility,
        Self::Frame,
        Self::Target,
        Self::Transient,
        Self::RayTracing,
        Self::Compute,
        Self::Upload,
        Self::Readback,
    ];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct MemoryUsage {
    /// Bound allocation sizes, including Vulkan requirements but excluding
    /// padding before each suballocation in its parent memory block.
    pub bytes: u64,
    pub device_local_bytes: u64,
    pub peak_bytes: u64,
    pub allocations: u32,
}
impl MemoryUsage {
    fn add(&mut self, size: u64, local: bool) {
        self.bytes += size;
        self.peak_bytes = self.peak_bytes.max(self.bytes);
        if local {
            self.device_local_bytes += size;
        }
        self.allocations += 1;
    }

    fn remove(&mut self, size: u64, local: bool) {
        self.bytes -= size;
        if local {
            self.device_local_bytes -= size;
        }
        self.allocations -= 1;
    }
}

/// Allocator block capacity includes reusable space and all memory types.
/// Device-local bytes are a subset of live bytes, even on a unified GPU.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GpuMemoryStats {
    pub live: MemoryUsage,
    pub peak_device_local_bytes: u64,
    pub block_capacity_bytes: u64,
    /// Cumulative allocation traffic, including allocations that have since been freed.
    pub allocated_bytes_total: u64,
    pub allocations_total: u64,
    pub allocation_failures: u64,
    pub release_failures: u64,
    classes: [MemoryUsage; MemoryClass::ALL.len()],
}
impl GpuMemoryStats {
    pub fn usage(&self, class: MemoryClass) -> MemoryUsage {
        self.classes[class as usize]
    }

    fn charge(&mut self, class: MemoryClass, size: u64, local: bool) {
        self.live.add(size, local);
        self.allocated_bytes_total += size;
        self.allocations_total += 1;
        self.classes[class as usize].add(size, local);
        self.peak_device_local_bytes = self
            .peak_device_local_bytes
            .max(self.live.device_local_bytes);
    }

    fn release(&mut self, class: MemoryClass, size: u64, local: bool) {
        self.live.remove(size, local);
        self.classes[class as usize].remove(size, local);
    }
}

/// Physical heap telemetry. Driver usage includes resources outside this allocator.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeviceMemoryBudget {
    pub heap_bytes: u64,
    pub driver_budget_bytes: u64,
    pub driver_usage_bytes: u64,
}

impl DeviceMemoryBudget {
    fn from_heaps(
        heaps: &[vk::MemoryHeap],
        report: Option<&vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>>,
    ) -> Self {
        let mut result = Self::default();
        let mut complete = true;
        for (i, heap) in heaps.iter().enumerate() {
            if !heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL) {
                continue;
            }
            result.heap_bytes += heap.size;
            if let Some(budget) = report {
                complete &= budget.heap_budget[i] > 0;
                result.driver_usage_bytes += budget.heap_usage[i];
                result.driver_budget_bytes += budget.heap_budget[i];
            }
        }
        if !complete {
            result.driver_usage_bytes = 0;
            result.driver_budget_bytes = 0;
        }
        result
    }
}

struct State {
    allocator: Allocator,
    stats: GpuMemoryStats,
}

impl State {
    fn snapshot(&self) -> GpuMemoryStats {
        GpuMemoryStats {
            block_capacity_bytes: self.allocator.capacity(),
            ..self.stats
        }
    }
}

pub(crate) struct DeviceMemory {
    state: Mutex<Option<State>>,
    has_budget: bool,
}

impl DeviceMemory {
    pub(crate) fn new(
        instance: &ash::Instance,
        device: &ash::Device,
        physical_device: vk::PhysicalDevice,
        extensions: &[vk::ExtensionProperties],
    ) -> Result<Self> {
        let has_budget = extensions.iter().any(|ext| {
            ext.extension_name_as_c_str()
                .is_ok_and(|name| name == vk::EXT_MEMORY_BUDGET_NAME)
        });
        let allocator = Allocator::new(&AllocatorCreateDesc {
            instance: instance.clone(),
            device: device.clone(),
            physical_device,
            debug_settings: Default::default(),
            buffer_device_address: true,
            allocation_sizes: Default::default(),
        })
        .context("initialize Vulkan memory allocator")?;
        Ok(Self {
            state: Mutex::new(Some(State {
                allocator,
                stats: GpuMemoryStats::default(),
            })),
            has_budget,
        })
    }

    pub(crate) fn shutdown(&mut self) {
        self.state.get_mut().unwrap().take();
    }
}

impl VulkanDevice {
    /// On-demand names, offsets and blocks. This walks the allocator and
    /// allocates host memory for the result, so keep it off the frame path.
    pub fn allocation_report(&self) -> Result<GpuAllocationReport> {
        let (stats, allocator) = {
            let guard = self.memory.state.lock().unwrap();
            let state = guard.as_ref().context("allocator dropped")?;
            (state.snapshot(), state.allocator.generate_report())
        };
        GpuAllocationReport::from_snapshot(stats, allocator)
    }

    /// Snapshot without walking or cloning the live allocation list.
    pub fn memory_stats(&self) -> GpuMemoryStats {
        self.memory
            .state
            .lock()
            .unwrap()
            .as_ref()
            .expect("live device")
            .snapshot()
    }

    /// Call at a coarse cadence. An unavailable or incomplete extension report
    /// leaves both driver fields at zero, never a mixture of two sources.
    pub fn memory_budget(&self) -> DeviceMemoryBudget {
        let mut budget = vk::PhysicalDeviceMemoryBudgetPropertiesEXT::default();
        let mut query = vk::PhysicalDeviceMemoryProperties2::default();
        if self.memory.has_budget {
            query = query.push_next(&mut budget);
        }
        unsafe {
            self.instance
                .get_physical_device_memory_properties2(self.physical_device, &mut query)
        };
        let props = query.memory_properties;
        DeviceMemoryBudget::from_heaps(
            &props.memory_heaps[..props.memory_heap_count as usize],
            self.memory.has_budget.then_some(&budget),
        )
    }

    pub(crate) fn allocate(
        self: &Arc<Self>,
        class: MemoryClass,
        name: &str,
        requirements: vk::MemoryRequirements,
        location: MemoryLocation,
        linear: bool,
    ) -> Result<DeviceAllocation> {
        let mut guard = self.memory.state.lock().unwrap();
        let state = guard.as_mut().context("allocator dropped")?;
        let desc = AllocationCreateDesc {
            name,
            requirements,
            location,
            linear,
            allocation_scheme: AllocationScheme::GpuAllocatorManaged,
        };
        let raw = state.allocator.allocate(&desc).with_context(|| {
            state.stats.allocation_failures += 1;
            let size = requirements.size;
            let live = state.stats.live.device_local_bytes;
            format!("allocating {class:?} '{name}' ({size} bytes, {location:?}, {live} device-local bytes live)")
        })?;
        state.stats.charge(class, raw.size(), is_local(&raw));
        Ok(DeviceAllocation {
            id: self.validation.allocation(name, raw.offset(), raw.size()),
            device: self.clone(),
            raw: Some(raw),
            class,
        })
    }
}

fn is_local(allocation: &Allocation) -> bool {
    allocation
        .memory_properties()
        .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
}

/// The owning buffer/image destroys its Vulkan handle before this field drops.
/// A failed bind or view creation follows the same path as a successful resource.
pub(crate) struct DeviceAllocation {
    pub(crate) id: u64,
    device: Arc<VulkanDevice>,
    raw: Option<Allocation>,
    class: MemoryClass,
}

impl DeviceAllocation {
    pub(crate) fn class(&self) -> MemoryClass {
        self.class
    }

    pub(crate) fn raw(&self) -> &Allocation {
        self.raw.as_ref().unwrap()
    }
    pub(crate) fn mapped_slice_mut(&mut self) -> Option<&mut [u8]> {
        self.raw.as_mut()?.mapped_slice_mut()
    }
}

impl Drop for DeviceAllocation {
    fn drop(&mut self) {
        self.device.release_allocation(self.id);
        let raw = self.raw.take().unwrap();
        let (size, local) = (raw.size(), is_local(&raw));
        let mut guard = self.device.memory.state.lock().unwrap();
        let state = guard.as_mut().expect("allocation retains device");
        match state.allocator.free(raw) {
            Ok(()) => state.stats.release(self.class, size, local),
            Err(error) => {
                state.stats.release_failures += 1;
                eprintln!(
                    "Failed to free {:?} allocation ({size} bytes): {error}",
                    self.class
                );
            }
        }
    }
}
