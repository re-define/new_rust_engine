//! `VK_NV_partitioned_acceleration_structure` device loader & PTLAS wrapper using `ash::nv`.
//!
//! Partitioned TLAS (PTLAS) divides top-level ray-tracing instances into spatial partitions
//! (e.g. 128 m World Partition cells) plus a `PTLAS_PARTITION_GLOBAL` dynamic partition.
//! Incremental builds only touch dirty partitions (`src_as = dst_as`) with zero full-scene
//! TLAS rebuild spikes, and `PtlasTopLevel::address` is consumed directly by `RayQuery` via
//! `OpConvertUToAccelerationStructureKHR` with zero shader changes.

use super::abi::storage;
use super::build::{AccelerationBuild, Build};
use crate::device::has_extension;
use crate::{GpuBuffer, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk::{self, TaggedStructure as _};
use std::sync::Arc;

/// Sentinel partition index for global dynamic instances (`VK_PARTITIONED_ACCELERATION_STRUCTURE_PARTITION_INDEX_GLOBAL_NV`).
pub const PTLAS_PARTITION_GLOBAL: u32 =
    vk::PARTITIONED_ACCELERATION_STRUCTURE_PARTITION_INDEX_GLOBAL_NV;

/// Byte stride of `VkBuildPartitionedAccelerationStructureIndirectCommandNV` (24 B).
pub const PTLAS_INDIRECT_COMMAND_BYTES: usize =
    size_of::<vk::BuildPartitionedAccelerationStructureIndirectCommandNV>();
/// Byte stride of `VkPartitionedAccelerationStructureWriteInstanceDataNV` (104 B).
pub const PTLAS_WRITE_INSTANCE_BYTES: usize =
    size_of::<vk::PartitionedAccelerationStructureWriteInstanceDataNV>();

const _: () = assert!(
    PTLAS_INDIRECT_COMMAND_BYTES == 24
        && PTLAS_WRITE_INSTANCE_BYTES == 104
        && size_of::<vk::PartitionedAccelerationStructureUpdateInstanceDataNV>() == 16
);

pub(crate) fn probe_partitioned_acceleration(
    instance: &ash::Instance,
    physical: vk::PhysicalDevice,
    available: &[vk::ExtensionProperties],
    names: &mut Vec<*const i8>,
) -> bool {
    let ext_name = ash::nv::partitioned_acceleration_structure::NAME;
    if !has_extension(available, ext_name) {
        return false;
    }
    let mut feat = vk::PhysicalDevicePartitionedAccelerationStructureFeaturesNV::default();
    let mut f = vk::PhysicalDeviceFeatures2::default().push(&mut feat);
    unsafe { instance.get_physical_device_features2(physical, &mut f) };
    if feat.partitioned_acceleration_structure == vk::FALSE {
        return false;
    }
    names.push(ext_name.as_ptr());
    true
}

pub struct PtlasDevice {
    ext: ash::nv::partitioned_acceleration_structure::Device,
    pub max_partition_count: u32,
    pub scratch_alignment: u64,
}

impl PtlasDevice {
    pub(crate) fn load(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Self {
        let mut p = vk::PhysicalDevicePartitionedAccelerationStructurePropertiesNV::default();
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push(&mut p)
            .push(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        let ext = ash::nv::partitioned_acceleration_structure::Device::load(instance, device);
        Self {
            ext,
            max_partition_count: p.max_partition_count,
            scratch_alignment: u64::from(
                khr.min_acceleration_structure_scratch_offset_alignment
                    .max(256),
            ),
        }
    }

    /// Query storage and reusable build/update scratch without allocating either buffer.
    pub(super) fn build_sizes(&self, cfg: PtlasConfig) -> Result<(u64, u64)> {
        cfg.validate_partition_limit(self.max_partition_count)?;
        let input = cfg.to_vk();
        let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
        unsafe {
            self.ext
                .get_partitioned_acceleration_structures_build_sizes(&input, &mut sizes);
        }
        ensure!(
            sizes.acceleration_structure_size > 0,
            "driver returned empty PTLAS size for {cfg:?}"
        );
        let scratch_bytes = sizes
            .build_scratch_size
            .max(sizes.update_scratch_size)
            .max(self.scratch_alignment);
        Ok((sizes.acceleration_structure_size, scratch_bytes))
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
    pub(super) fn validate_partition_limit(self, limit: u32) -> Result<()> {
        // VUID-VkPartitionedAccelerationStructureInstancesInputNV-partitionCount-10535.
        let required =
            u64::from(self.partition_count) + u64::from(self.max_instance_in_global_partition);
        ensure!(
            required <= u64::from(limit),
            "PTLAS requires {} spatial partitions + {} global instances, exceeding maxPartitionCount {limit}",
            self.partition_count,
            self.max_instance_in_global_partition
        );
        Ok(())
    }

    fn to_vk(self) -> vk::PartitionedAccelerationStructureInstancesInputNV<'static> {
        let flags = if self.fast_build {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_BUILD
                | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE
        } else {
            vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE
                | vk::BuildAccelerationStructureFlagsKHR::ALLOW_UPDATE
        };
        vk::PartitionedAccelerationStructureInstancesInputNV::default()
            .flags(flags)
            .instance_count(self.instance_count)
            .max_instance_per_partition_count(self.max_instance_per_partition)
            .partition_count(self.partition_count)
            .max_instance_in_global_partition_count(self.max_instance_in_global_partition)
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
        let info = vk::BuildPartitionedAccelerationStructureInfoNV::default()
            .input(self.config.to_vk())
            .src_acceleration_structure_data(self.src_as)
            .dst_acceleration_structure_data(self.dst_as)
            .scratch_data(self.scratch)
            .src_infos(self.src_infos)
            .src_infos_count(self.src_infos_count);
        unsafe {
            ext.ext
                .cmd_build_partitioned_acceleration_structures(cmd, &info);
        }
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
        deletions: &crate::DeferredDeletionQueue,
        retire_tl: u64,
    ) -> Result<()> {
        let ext = d
            .ptlas
            .as_ref()
            .context("VK_NV_partitioned_acceleration_structure unavailable")?;
        let fits = slot.as_ref().is_some_and(|s| {
            s.config.instance_count >= cfg.instance_count
                && s.config.max_instance_per_partition >= cfg.max_instance_per_partition
                && s.config.partition_count == cfg.partition_count
                && s.config.max_instance_in_global_partition >= cfg.max_instance_in_global_partition
                && s.config.fast_build == cfg.fast_build
        });
        if fits {
            return Ok(());
        }
        let (storage_bytes, scratch_bytes) = ext.build_sizes(cfg)?;
        let storage_buf = storage(d, storage_bytes, "PtlasStorage", Self::PTLAS_ALIGN)?;
        let scratch = storage(d, scratch_bytes, "PtlasScratch", ext.scratch_alignment)?;
        let address = storage_buf
            .device_address
            .next_multiple_of(Self::PTLAS_ALIGN);
        if let Some(old) = slot.replace(Self {
            storage: storage_buf,
            scratch,
            address,
            storage_bytes,
            scratch_bytes,
            config: cfg,
            initialized: false,
        }) {
            deletions.push(retire_tl, old);
        }
        Ok(())
    }
}

/// Indirect build inputs for [`PtlasTopLevel::prepare_indirect_from`].
pub struct PtlasBuildInput<'a> {
    pub cfg: PtlasConfig,
    pub src_infos_bda: u64,
    pub src_infos_bytes: u64,
    pub src_infos_count_bda: u64,
    pub prev_src: Option<(u64, PtlasConfig)>,
    pub force_rebuild: bool,
    pub deletions: &'a crate::DeferredDeletionQueue,
    pub retire_tl: u64,
}

impl PtlasTopLevel {
    /// Record a GPU-indirect PTLAS build or incremental partition update (supports both in-place
    /// `prev_src == None` and double-buffered ping-pong `prev_src == Some((addr, config))`).
    pub fn prepare_indirect_from(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        input: PtlasBuildInput<'_>,
    ) -> Result<(AccelerationBuild, bool)> {
        let PtlasBuildInput {
            cfg,
            src_infos_bda,
            src_infos_bytes,
            src_infos_count_bda,
            prev_src,
            force_rebuild,
            deletions,
            retire_tl,
        } = input;
        let ext = d
            .ptlas
            .as_ref()
            .context("VK_NV_partitioned_acceleration_structure unavailable")?;
        Self::ensure_allocated(d, slot, cfg, deletions, retire_tl)?;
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

    #[inline]
    pub fn storage_bytes(&self) -> u64 {
        self.storage_bytes
    }

    #[inline]
    pub fn scratch_bytes(&self) -> u64 {
        self.scratch_bytes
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
