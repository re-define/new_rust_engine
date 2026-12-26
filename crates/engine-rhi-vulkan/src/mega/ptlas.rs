//! `VK_NV_partitioned_acceleration_structure` revision 1 Vulkan ABI, device loader & PTLAS wrapper.
//!
//! Partitioned TLAS (PTLAS) divides top-level ray-tracing instances into spatial partitions
//! (e.g. 128 m World Partition cells) plus a `PTLAS_PARTITION_GLOBAL` dynamic partition.
//! Incremental builds only touch dirty partitions (`src_as = dst_as`) with zero full-scene
//! TLAS rebuild spikes, and `PtlasTopLevel::address` is consumed directly by `RayQuery` via
//! `OpConvertUToAccelerationStructureKHR` with zero shader changes.

use super::abi::{storage, upload};
use super::build::{AccelerationBuild, Build, BuildResources};
use crate::device::has_extension;
use crate::{GpuBuffer, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::{
    ffi::{CStr, c_void},
    sync::Arc,
};

const PTLAS_BASE: i32 = 1_000_570_000;
const EXT: &CStr = c"VK_NV_partitioned_acceleration_structure";

/// Sentinel partition index for global dynamic instances (`VK_PARTITIONED_ACCELERATION_STRUCTURE_PARTITION_INDEX_GLOBAL_NV`).
pub const PTLAS_PARTITION_GLOBAL: u32 = u32::MAX;

/// `VkPartitionedAccelerationStructureOpTypeNV`.
#[repr(u32)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PtlasOp {
    WriteInstance = 0,
    UpdateInstance = 1,
    WritePartitionTranslation = 2,
}

/// `VkPartitionedAccelerationStructureInstanceFlagBitsNV`.
pub mod ptlas_instance_flags {
    pub const TRIANGLE_FACING_CULL_DISABLE: u32 = 0x0000_0001;
    pub const TRIANGLE_FLIP_FACING: u32 = 0x0000_0002;
    pub const FORCE_OPAQUE: u32 = 0x0000_0004;
    pub const FORCE_NO_OPAQUE: u32 = 0x0000_0008;
    pub const ENABLE_EXPLICIT_AABB: u32 = 0x0000_0010;
}

#[repr(C)]
pub(crate) struct PtlasFeatures {
    ty: i32,
    next: *mut c_void,
    enabled: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceFeatures2 for PtlasFeatures {}

impl PtlasFeatures {
    pub fn new() -> Self {
        Self {
            ty: PTLAS_BASE,
            next: std::ptr::null_mut(),
            enabled: 0,
        }
    }

    pub fn probe(
        &mut self,
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        available: &[vk::ExtensionProperties],
        names: &mut Vec<*const i8>,
    ) -> bool {
        if !has_extension(available, EXT) {
            return false;
        }
        let mut f = vk::PhysicalDeviceFeatures2::default().push_next(self);
        unsafe { instance.get_physical_device_features2(physical, &mut f) };
        self.next = std::ptr::null_mut();
        if self.enabled == 0 {
            return false;
        }
        names.push(EXT.as_ptr());
        true
    }
}

#[repr(C)]
struct PtlasProperties {
    ty: i32,
    next: *mut c_void,
    max_partition_count: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceProperties2 for PtlasProperties {}

/// `VkPartitionedAccelerationStructureInstancesInputNV` (40 B on 64-bit).
#[repr(C)]
#[derive(Clone, Copy)]
struct PtlasInstancesInput {
    ty: i32,
    next: *const c_void,
    flags: vk::BuildAccelerationStructureFlagsKHR,
    instance_count: u32,
    max_instance_per_partition_count: u32,
    partition_count: u32,
    max_instance_in_global_partition_count: u32,
}

/// `VkBuildPartitionedAccelerationStructureInfoNV` (96 B on 64-bit).
#[repr(C)]
struct PtlasBuildInfo {
    ty: i32,
    next: *const c_void,
    input: PtlasInstancesInput,
    src_as_data: u64,
    dst_as_data: u64,
    scratch_data: u64,
    src_infos: u64,
    src_infos_count: u64,
}

/// `VkBuildPartitionedAccelerationStructureIndirectCommandNV` (24 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct PtlasIndirectCommand {
    pub op_type: u32,
    pub arg_count: u32,
    pub arg_start_address: u64,
    pub arg_stride_bytes: u64,
}

/// `VkPartitionedAccelerationStructureWriteInstanceDataNV` (104 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct PtlasWriteInstance {
    pub transform: [f32; 12],
    pub explicit_aabb: [f32; 6],
    pub instance_id: u32,
    pub instance_mask: u32,
    pub sbt_offset: u32,
    pub instance_flags: u32,
    pub instance_index: u32,
    pub partition_index: u32,
    pub blas: u64,
}

/// `VkPartitionedAccelerationStructureUpdateInstanceDataNV` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct PtlasUpdateInstance {
    pub instance_index: u32,
    pub sbt_offset: u32,
    pub blas: u64,
}

/// `VkPartitionedAccelerationStructureWritePartitionTranslationDataNV` (16 B).
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
pub struct PtlasWritePartitionTranslation {
    pub partition_index: u32,
    pub translation: [f32; 3],
}

const _: () = assert!(
    size_of::<PtlasInstancesInput>() == 40
        && size_of::<PtlasBuildInfo>() == 96
        && size_of::<PtlasIndirectCommand>() == 24
        && size_of::<PtlasWriteInstance>() == 104
        && size_of::<PtlasUpdateInstance>() == 16
        && size_of::<PtlasWritePartitionTranslation>() == 16
);

type PtlasSizesFn = unsafe extern "system" fn(
    vk::Device,
    *const PtlasInstancesInput,
    *mut vk::AccelerationStructureBuildSizesInfoKHR<'_>,
);
type PtlasCmdBuildFn = unsafe extern "system" fn(vk::CommandBuffer, *const PtlasBuildInfo);

pub struct PtlasDevice {
    sizes: PtlasSizesFn,
    record: PtlasCmdBuildFn,
    pub max_partition_count: u32,
    pub scratch_alignment: u64,
}

impl PtlasDevice {
    pub(crate) fn load(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Result<Self> {
        let mut p = PtlasProperties {
            ty: PTLAS_BASE + 1,
            next: std::ptr::null_mut(),
            max_partition_count: 0,
        };
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut p)
            .push_next(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        let get = |name: &CStr| {
            unsafe { instance.get_device_proc_addr(device.handle(), name.as_ptr()) }
                .with_context(|| format!("missing {name:?}"))
        };
        let sizes = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), PtlasSizesFn>(get(
                c"vkGetPartitionedAccelerationStructuresBuildSizesNV",
            )?)
        };
        let record = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), PtlasCmdBuildFn>(get(
                c"vkCmdBuildPartitionedAccelerationStructuresNV",
            )?)
        };
        Ok(Self {
            sizes,
            record,
            max_partition_count: p.max_partition_count,
            scratch_alignment: u64::from(
                khr.min_acceleration_structure_scratch_offset_alignment
                    .max(256),
            ),
        })
    }
}

/// Partitioning dimensions for one `PtlasTopLevel` instance.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PtlasConfig {
    pub instance_count: u32,
    pub max_instance_per_partition: u32,
    pub partition_count: u32,
    pub max_instance_in_global_partition: u32,
    pub fast_build: bool,
}

impl PtlasConfig {
    fn to_vk(self) -> PtlasInstancesInput {
        let flags = if self.fast_build {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
                | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE
        } else {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
                | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE
        };
        PtlasInstancesInput {
            ty: PTLAS_BASE + 3,
            next: std::ptr::null(),
            flags,
            instance_count: self.instance_count,
            max_instance_per_partition_count: self.max_instance_per_partition,
            partition_count: self.partition_count,
            max_instance_in_global_partition_count: self.max_instance_in_global_partition,
        }
    }
}

#[derive(Clone)]
pub(super) struct PtlasBuild {
    pub(super) config: PtlasConfig,
    pub(super) src_as: u64,
    pub(super) dst_as: u64,
    pub(super) dst_as_bytes: u64,
    pub(super) scratch: u64,
    pub(super) scratch_bytes: u64,
    pub(super) src_infos: u64,
    pub(super) src_infos_bytes: u64,
    pub(super) src_infos_count: u64,
}

impl PtlasBuild {
    pub(super) fn validate(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        if self.src_as != 0 {
            frame.device_address(self.src_as, self.dst_as_bytes.max(1), site, false)?;
        }
        frame.device_address(self.dst_as, self.dst_as_bytes.max(1), site, true)?;
        frame.device_address(self.scratch, self.scratch_bytes.max(1), site, true)?;
        if self.src_infos != 0 && self.src_infos_bytes > 0 {
            frame.device_address(self.src_infos, self.src_infos_bytes, site, false)?;
        }
        frame.device_address(self.src_infos_count, 4, site, false)
    }

    pub(super) fn record(&self, d: &VulkanDevice, cmd: vk::CommandBuffer) {
        let ext = d
            .ptlas
            .as_ref()
            .expect("enabled partitioned acceleration structure");
        let info = PtlasBuildInfo {
            ty: PTLAS_BASE + 4,
            next: std::ptr::null(),
            input: self.config.to_vk(),
            src_as_data: self.src_as,
            dst_as_data: self.dst_as,
            scratch_data: self.scratch,
            src_infos: self.src_infos,
            src_infos_count: self.src_infos_count,
        };
        unsafe { (ext.record)(cmd, &info) };
    }
}

/// Persistent GPU-resident Partitioned Top-Level Acceleration Structure (`VK_NV_partitioned_acceleration_structure`).
pub struct PtlasTopLevel {
    storage: GpuBuffer,
    scratch: GpuBuffer,
    pub address: u64,
    storage_bytes: u64,
    scratch_bytes: u64,
    pub config: PtlasConfig,
    pub initialized: bool,
}

impl PtlasTopLevel {
    const PTLAS_ALIGN: u64 = 256;

    pub fn ensure_allocated(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        cfg: PtlasConfig,
    ) -> Result<()> {
        let ext = d
            .ptlas
            .as_ref()
            .context("VK_NV_partitioned_acceleration_structure unavailable")?;
        ensure!(
            cfg.partition_count <= ext.max_partition_count,
            "PTLAS partition_count {} exceeds device limit {}",
            cfg.partition_count,
            ext.max_partition_count
        );
        let fits = slot.as_ref().is_some_and(|s| {
            s.config.instance_count >= cfg.instance_count
                && s.config.max_instance_per_partition >= cfg.max_instance_per_partition
                && s.config.partition_count >= cfg.partition_count
                && s.config.max_instance_in_global_partition >= cfg.max_instance_in_global_partition
                && s.config.fast_build == cfg.fast_build
        });
        if fits {
            return Ok(());
        }
        let input = cfg.to_vk();
        let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
        unsafe { (ext.sizes)(d.device.handle(), &input, &mut sizes) };
        ensure!(
            sizes.acceleration_structure_size > 0,
            "driver returned empty PTLAS size"
        );
        let scratch_bytes = sizes
            .build_scratch_size
            .max(sizes.update_scratch_size)
            .max(ext.scratch_alignment);
        let storage_buf = storage(
            d,
            sizes.acceleration_structure_size,
            "PtlasStorage",
            Self::PTLAS_ALIGN,
        )?;
        let scratch = storage(d, scratch_bytes, "PtlasScratch", ext.scratch_alignment)?;
        let address = storage_buf
            .device_address
            .next_multiple_of(Self::PTLAS_ALIGN);
        *slot = Some(Self {
            storage: storage_buf,
            scratch,
            address,
            storage_bytes: sizes.acceleration_structure_size,
            scratch_bytes,
            config: cfg,
            initialized: false,
        });
        Ok(())
    }

    /// Record a GPU-indirect PTLAS build or incremental partition update (supports both in-place
    /// `prev_src == None` and double-buffered ping-pong `prev_src == Some((addr, config))`).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_indirect_from(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        cfg: PtlasConfig,
        src_infos_bda: u64,
        src_infos_bytes: u64,
        src_infos_count_bda: u64,
        prev_src: Option<(u64, PtlasConfig)>,
        force_rebuild: bool,
    ) -> Result<(AccelerationBuild, bool)> {
        let ext = d
            .ptlas
            .as_ref()
            .context("VK_NV_partitioned_acceleration_structure unavailable")?;
        Self::ensure_allocated(d, slot, cfg)?;
        let s = slot.as_mut().unwrap();
        let (src_as, incremental) = if force_rebuild {
            (0, false)
        } else if let Some((prev_addr, prev_cfg)) = prev_src
            && prev_addr != 0
            && prev_cfg == s.config
        {
            (prev_addr, true)
        } else if s.initialized && prev_src.is_none() {
            (s.address, true)
        } else {
            (0, false)
        };
        s.initialized = true;
        Ok((
            AccelerationBuild(Build::Ptlas(PtlasBuild {
                config: s.config,
                src_as,
                dst_as: s.address,
                dst_as_bytes: s.storage_bytes,
                scratch: s
                    .scratch
                    .device_address
                    .next_multiple_of(ext.scratch_alignment),
                scratch_bytes: s.scratch_bytes,
                src_infos: src_infos_bda,
                src_infos_bytes,
                src_infos_count: src_infos_count_bda,
            })),
            incremental,
        ))
    }

    /// Record a GPU-indirect PTLAS build or incremental in-place partition update.
    pub fn prepare_indirect(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        cfg: PtlasConfig,
        src_infos_bda: u64,
        src_infos_bytes: u64,
        src_infos_count_bda: u64,
        force_rebuild: bool,
    ) -> Result<(AccelerationBuild, bool)> {
        Self::prepare_indirect_from(
            d,
            slot,
            cfg,
            src_infos_bda,
            src_infos_bytes,
            src_infos_count_bda,
            None,
            force_rebuild,
        )
    }

    #[inline]
    pub fn storage_handle(&self) -> engine_rhi::BufferHandle {
        self.storage.handle
    }

    #[inline]
    pub fn storage_bytes(&self) -> u64 {
        self.storage_bytes
    }

    #[inline]
    pub fn scratch_bytes(&self) -> u64 {
        self.scratch_bytes
    }

    /// Host-convenience builder: uploads `commands` + `[commands.len() as u32]` into `temp`
    /// and prepares a PTLAS build/incremental update command.
    pub fn prepare_host_commands(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        cfg: PtlasConfig,
        commands: &[PtlasIndirectCommand],
        temp: &mut BuildResources,
        force_rebuild: bool,
    ) -> Result<(AccelerationBuild, bool)> {
        let count_addr = temp.keep(upload(d, "PtlasCmdCount", &[commands.len() as u32])?);
        let (infos_addr, infos_bytes) = if commands.is_empty() {
            (0, 0)
        } else {
            let bytes = std::mem::size_of_val(commands) as u64;
            (temp.keep(upload(d, "PtlasCmds", commands)?), bytes)
        };
        Self::prepare_indirect(d, slot, cfg, infos_addr, infos_bytes, count_addr, force_rebuild)
    }

    pub fn declare(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
        written: bool,
    ) -> Result<()> {
        frame.audit_buffer(self.storage.handle, site, written)?;
        frame.audit_buffer(self.scratch.handle, site, written)
    }
}
