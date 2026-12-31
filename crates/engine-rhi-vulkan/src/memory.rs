//! One allocation owner per device. Physical allocations are charged once,
//! including shared image heaps, and remain live through timeline retirement.
mod inventory;
pub use inventory::{GpuAllocationReport, GpuMemoryBlock, GpuMemoryChunk};
#[cfg(test)]
mod tests;

use crate::VulkanDevice;
use crate::convert::gpu_memory_location;
use anyhow::{Context, Result};
use ash::vk::{self, TaggedStructure as _};
use engine_rhi::MemoryLocation;
use gpu_allocator::vulkan::{
    Allocation, AllocationCreateDesc, AllocationScheme, Allocator, AllocatorCreateDesc,
};
use std::sync::{Arc, Mutex};

pub use engine_telemetry::{DeviceMemoryBudget, GpuMemoryStats, MemoryClass, MemoryUsage};

fn from_heaps(
    heaps: &[vk::MemoryHeap],
    report: Option<&vk::PhysicalDeviceMemoryBudgetPropertiesEXT<'_>>,
) -> DeviceMemoryBudget {
    let mut result = DeviceMemoryBudget::default();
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

struct State {
    allocator: Allocator,
    stats: GpuMemoryStats,
}

impl State {
    fn snapshot(&self) -> GpuMemoryStats {
        let mut stats = self.stats;
        stats.block_capacity_bytes = self.allocator.capacity();
        stats
    }
}

pub(crate) struct DeviceMemory {
    state: Mutex<Option<State>>,
    has_budget: bool,
    device_local_types: u32,
}

impl DeviceMemory {
    pub(crate) fn new(
        instance: &ash::Instance,
        device: &ash::Device,
        physical_device: vk::PhysicalDevice,
        extensions: &[vk::ExtensionProperties],
    ) -> Result<Self> {
        let has_budget = crate::device::has_extension(extensions, vk::EXT_MEMORY_BUDGET_NAME);
        let props = unsafe { instance.get_physical_device_memory_properties(physical_device) };
        let mut device_local_types = 0;
        for (index, ty) in props.memory_types[..props.memory_type_count as usize]
            .iter()
            .enumerate()
        {
            if ty
                .property_flags
                .contains(vk::MemoryPropertyFlags::DEVICE_LOCAL)
            {
                device_local_types |= 1 << index;
            }
        }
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
            device_local_types,
        })
    }

    /// Match gpu-allocator's first compatible GpuOnly type. Pin the request to this
    /// bit because Allocation exposes its properties but not the selected type index.
    pub(crate) fn transient_type_bit(&self, candidates: u32) -> u32 {
        (candidates & self.device_local_types).isolate_lowest_one()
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
            query = query.push(&mut budget);
        }
        unsafe {
            self.instance
                .get_physical_device_memory_properties2(self.physical_device, &mut query)
        };
        let props = query.memory_properties;
        from_heaps(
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
            location: gpu_memory_location(location),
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
    pub(crate) fn belongs_to(&self, device: &Arc<VulkanDevice>) -> bool {
        Arc::ptr_eq(&self.device, device)
    }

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
