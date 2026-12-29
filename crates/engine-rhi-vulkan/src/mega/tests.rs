use super::*;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Result, ensure};
use ash::vk;
use bytemuck::Zeroable;
use std::sync::Arc;

fn dispatch_test_ray(device: &Arc<VulkanDevice>, tlas_bda: u64) -> Result<[u32; 16]> {
    let spv = std::env::temp_dir().join(format!(
        "test-ray-{}-{}.spv",
        std::process::id(),
        tlas_bda & 0xffff
    ));
    let shader_path =
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../shaders/tests/test_ray.slang");
    let status = std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
        .arg(&shader_path)
        .args([
            "-profile",
            "spirv_1_6",
            "-capability",
            "spvRayQueryKHR",
            "-target",
            "spirv",
            "-entry",
            "main",
            "-o",
        ])
        .arg(&spv)
        .status()?;
    ensure!(status.success(), "test ray shader compilation failed");
    let module = device.create_shader_module(&std::fs::read(&spv)?)?;
    std::fs::remove_file(&spv)?;
    let output = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "RayHits",
        64,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuToCpu,
    )?;
    let cs = vk::ShaderStageFlags::COMPUTE;
    let ranges = [vk::PushConstantRange::default().stage_flags(cs).size(16)];
    let vk = &device.device;
    unsafe {
        let layout = vk.create_pipeline_layout(
            &vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&ranges),
            None,
        )?;
        let stage = vk::PipelineShaderStageCreateInfo::default()
            .stage(cs)
            .module(module)
            .name(c"main");
        let pipeline = vk
            .create_compute_pipelines(
                vk::PipelineCache::null(),
                &[vk::ComputePipelineCreateInfo::default()
                    .layout(layout)
                    .stage(stage)],
                None,
            )
            .map_err(|(_, e)| e)?[0];
        device.immediate_submit_raw(|cmd| {
            vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
            vk.cmd_push_constants(
                cmd,
                layout,
                cs,
                0,
                bytemuck::cast_slice(&[tlas_bda, output.device_address]),
            );
            vk.cmd_dispatch(cmd, 1, 1, 1);
        })?;
        vk.destroy_pipeline(pipeline, None);
        vk.destroy_pipeline_layout(layout, None);
        vk.destroy_shader_module(module, None);
    }
    let mut out = [0u32; 16];
    out.copy_from_slice(bytemuck::cast_slice::<_, u32>(&output.read_mapped()?[..64]));
    Ok(out)
}

/// Build two independent single-cluster Cluster-BLASes using the unified `NvIndirectBuild` API.
fn build_two_test_blases(
    device: &Arc<VulkanDevice>,
    temp: &mut BuildResources,
) -> Result<[u64; 2]> {
    let ext = device.mega_device().unwrap();
    let positions: [[f32; 3]; 7] = [
        [0., 0., 0.],
        [0., 1., 0.],
        [1., 0., 0.],
        [1., 1., 0.],
        [2., 0., 0.],
        [2., 1., 0.],
        [3., 0., 0.],
    ];
    let indices: [u8; 12] = [0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0];
    let pos_buf = super::abi::upload(device, "TestPos", &positions)?;
    let idx_buf = super::abi::upload(device, "TestIdx", &indices)?;

    let infos = [
        TriangleClusterInfo {
            id: 0,
            counts: 2 | (4 << 9) | (1 << 24) | (1 << 28),
            geometry: 4 << 29,
            index_stride: 1,
            vertex_stride: 12,
            indices: idx_buf.device_address,
            vertices: pos_buf.device_address,
            ..TriangleClusterInfo::zeroed()
        },
        TriangleClusterInfo {
            id: 1,
            counts: 1 | (3 << 9) | (1 << 24) | (1 << 28),
            geometry: 4 << 29,
            index_stride: 1,
            vertex_stride: 12,
            indices: idx_buf.device_address + 8,
            vertices: pos_buf.device_address + 4 * 12,
            ..TriangleClusterInfo::zeroed()
        },
    ];
    let infos_buf = super::abi::upload(device, "TestTriInfos", &infos)?;
    let build_limits = ClusterBuildLimits::triangle_clusters(
        ClusterOp::BuildTriangleCluster,
        ClusterOpMode::ImplicitDestinations,
        2,
        [2, 4],
        [3, 7],
        false,
    );
    let build_sizes = build_limits.build_sizes(device);
    let clas_imp = super::abi::storage(
        device,
        build_sizes.acceleration_structure_size,
        "TestClasImp",
        ext.cluster_alignment,
    )?;
    let clas_addrs = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "TestClasAddrs",
        16,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )?;
    let blas_limits =
        ClusterBuildLimits::bottom_level(ClusterOpMode::ImplicitDestinations, 2, 1, 2, false);
    let blas_sizes = blas_limits.build_sizes(device);
    let blas_imp = super::abi::storage(
        device,
        blas_sizes.acceleration_structure_size,
        "TestBlasImp",
        ext.blas_alignment,
    )?;
    let blas_addrs = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "TestBlasAddrs",
        16,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )?;
    let scratch_bytes = build_sizes
        .build_scratch_size
        .max(blas_sizes.build_scratch_size)
        .max(4096);
    let scratch = super::abi::storage(device, scratch_bytes, "TestScratch", ext.scratch_alignment)?;
    let bottom_infos = [
        Bottom {
            count: 1,
            stride: 8,
            clusters: clas_addrs.device_address,
        },
        Bottom {
            count: 1,
            stride: 8,
            clusters: clas_addrs.device_address + 8,
        },
    ];
    let bottom_buf = super::abi::upload(device, "TestBottomInfos", &bottom_infos)?;
    let c1 = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: build_limits,
        implicit: clas_imp
            .device_address
            .next_multiple_of(ext.cluster_alignment),
        implicit_bytes: build_sizes.acceleration_structure_size,
        scratch: scratch
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes,
        dst_addresses: clas_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 16,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: infos_buf.device_address,
        src_infos_stride: size_of::<TriangleClusterInfo>() as u64,
        src_infos_bytes: (size_of::<TriangleClusterInfo>() * 2) as u64,
        count_address: 0,
        resolution_flags: 0,
    });
    let c2 = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: blas_limits,
        implicit: blas_imp.device_address.next_multiple_of(ext.blas_alignment),
        implicit_bytes: blas_sizes.acceleration_structure_size,
        scratch: scratch
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes,
        dst_addresses: blas_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 16,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: bottom_buf.device_address,
        src_infos_stride: size_of::<Bottom>() as u64,
        src_infos_bytes: (size_of::<Bottom>() * 2) as u64,
        count_address: 0,
        resolution_flags: 0,
    });
    device.immediate_submit_raw(|cmd| {
        c1.record(device, cmd);
        c2.record(device, cmd);
    })?;
    let out: [u64; 2] = *bytemuck::from_bytes(&blas_addrs.read_mapped()?[..16]);
    temp.keep_buffer(clas_imp);
    temp.keep_buffer(blas_imp);
    Ok(out)
}

#[test]
fn triangle_cluster_implicit_move_objects_and_cluster_id_roundtrip() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let Some(ext) = device.mega_device() else {
        return Ok(());
    };
    let positions: [[f32; 3]; 7] = [
        [0., 0., 0.],
        [0., 1., 0.],
        [1., 0., 0.],
        [1., 1., 0.],
        [2., 0., 0.],
        [2., 1., 0.],
        [3., 0., 0.],
    ];
    let indices: [u8; 12] = [0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0];
    let pos_buf = super::abi::upload(&device, "ClasPos", &positions)?;
    let idx_buf = super::abi::upload(&device, "ClasIdx", &indices)?;

    let cid0 = 0x8000_0401u32;
    let cid1 = 0x8000_0402u32;
    let infos = [
        TriangleClusterInfo {
            id: cid0,
            counts: 2 | (4 << 9) | (1 << 24) | (1 << 28),
            geometry: 4 << 29,
            index_stride: 1,
            vertex_stride: 12,
            indices: idx_buf.device_address,
            vertices: pos_buf.device_address,
            ..TriangleClusterInfo::zeroed()
        },
        TriangleClusterInfo {
            id: cid1,
            counts: 1 | (3 << 9) | (1 << 24) | (1 << 28),
            geometry: 4 << 29,
            index_stride: 1,
            vertex_stride: 12,
            indices: idx_buf.device_address + 8,
            vertices: pos_buf.device_address + 4 * 12,
            ..TriangleClusterInfo::zeroed()
        },
    ];
    let infos_buf = super::abi::upload(&device, "ClasTriInfos", &infos)?;
    let count_buf = super::abi::upload(&device, "ClasCount", &[2u32])?;

    let build_limits = ClusterBuildLimits::triangle_clusters(
        ClusterOp::BuildTriangleCluster,
        ClusterOpMode::ImplicitDestinations,
        2,
        [2, 4],
        [3, 7],
        false,
    );
    let build_sizes = build_limits.build_sizes(&device);
    let implicit_buf = super::abi::storage(
        &device,
        build_sizes.acceleration_structure_size,
        "ClasImplicitTmp",
        ext.cluster_alignment,
    )?;
    let scratch_buf = super::abi::storage(
        &device,
        build_sizes.build_scratch_size.max(4096),
        "ClasScratch",
        ext.scratch_alignment,
    )?;
    let tmp_addrs = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "ClasTmpAddrs",
        16,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )?;
    let tmp_sizes = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "ClasTmpSizes",
        8,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )?;

    let build_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: build_limits,
        implicit: implicit_buf
            .device_address
            .next_multiple_of(ext.cluster_alignment),
        implicit_bytes: build_sizes.acceleration_structure_size,
        scratch: scratch_buf
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes: build_sizes.build_scratch_size.max(4096),
        dst_addresses: tmp_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 16,
        dst_sizes: tmp_sizes.device_address,
        dst_sizes_stride: 4,
        dst_sizes_bytes: 8,
        src_infos: infos_buf.device_address,
        src_infos_stride: size_of::<TriangleClusterInfo>() as u64,
        src_infos_bytes: (size_of::<TriangleClusterInfo>() * 2) as u64,
        count_address: count_buf.device_address,
        resolution_flags: 0,
    });
    device.immediate_submit_raw(|cmd| build_cmd.record(&device, cmd))?;

    let built_addrs: [u64; 2] = *bytemuck::from_bytes(&tmp_addrs.read_mapped()?[..16]);
    let built_sizes: [u32; 2] = *bytemuck::from_bytes(&tmp_sizes.read_mapped()?[..8]);
    ensure!(
        built_addrs[0] != 0 && built_addrs[1] != 0 && built_sizes[0] > 0 && built_sizes[1] > 0,
        "implicit CLAS build returned empty outputs"
    );
    let align = ext.cluster_alignment;
    let s0 = u64::from(built_sizes[0]).next_multiple_of(align);
    let s1 = u64::from(built_sizes[1]).next_multiple_of(align);
    let arena = super::abi::storage(&device, s0 + s1, "ClasCompactArena", align)?;
    let arena_base = arena.device_address.next_multiple_of(align);
    let compact_dst = [arena_base, arena_base + s0];
    let move_src = [
        MoveObjectsInfo {
            src_as: built_addrs[0],
        },
        MoveObjectsInfo {
            src_as: built_addrs[1],
        },
    ];
    let dst_buf = super::abi::upload(&device, "ClasCompactDsts", &compact_dst)?;
    let move_src_buf = super::abi::upload(&device, "ClasMoveSrcs", &move_src)?;
    let move_limits = ClusterBuildLimits::move_objects(
        ClusterType::TriangleCluster,
        2,
        build_sizes.acceleration_structure_size,
        true,
    );
    let move_sizes = move_limits.build_sizes(&device);
    let move_scratch = super::abi::storage(
        &device,
        move_sizes.build_scratch_size.max(4096),
        "ClasMoveScratch",
        ext.scratch_alignment,
    )?;
    let move_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: move_limits,
        implicit: 0,
        implicit_bytes: 0,
        scratch: move_scratch
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes: move_sizes.build_scratch_size.max(4096),
        dst_addresses: dst_buf.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 16,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: move_src_buf.device_address,
        src_infos_stride: size_of::<MoveObjectsInfo>() as u64,
        src_infos_bytes: (size_of::<MoveObjectsInfo>() * 2) as u64,
        count_address: count_buf.device_address,
        resolution_flags: 0,
    });

    let blas_limits =
        ClusterBuildLimits::bottom_level(ClusterOpMode::ImplicitDestinations, 1, 2, 2, false);
    let blas_sizes = blas_limits.build_sizes(&device);
    let blas_storage = super::abi::storage(
        &device,
        blas_sizes.acceleration_structure_size,
        "CompactBlasStorage",
        ext.blas_alignment,
    )?;
    let blas_scratch = super::abi::storage(
        &device,
        blas_sizes.build_scratch_size.max(4096),
        "CompactBlasScratch",
        ext.scratch_alignment,
    )?;
    let blas_addrs = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "CompactBlasAddrs",
        8,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )?;
    let bottom_info = [Bottom {
        count: 2,
        stride: 8,
        clusters: dst_buf.device_address,
    }];
    let bottom_buf = super::abi::upload(&device, "CompactBottomInfo", &bottom_info)?;
    let blas_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: blas_limits,
        implicit: blas_storage
            .device_address
            .next_multiple_of(ext.blas_alignment),
        implicit_bytes: blas_sizes.acceleration_structure_size,
        scratch: blas_scratch
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes: blas_sizes.build_scratch_size.max(4096),
        dst_addresses: blas_addrs.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 8,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: bottom_buf.device_address,
        src_infos_stride: size_of::<Bottom>() as u64,
        src_infos_bytes: size_of::<Bottom>() as u64,
        count_address: 0,
        resolution_flags: 0,
    });
    device.immediate_submit_raw(|cmd| {
        move_cmd.record(&device, cmd);
        blas_cmd.record(&device, cmd);
    })?;
    let blas_bda: u64 = *bytemuck::from_bytes(&blas_addrs.read_mapped()?[..8]);
    ensure!(blas_bda != 0, "compacted Cluster-BLAS address is zero");

    let mut tlas = None;
    let top = RayTopLevel::prepare(
        &device,
        &mut tlas,
        &[RayInstance {
            transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
            id_and_mask: 0x0200abcd,
            flags: 0,
            blas: blas_bda,
        }],
    )?;
    device.immediate_submit_raw(|cmd| top.record(&device, cmd))?;

    let hits = dispatch_test_ray(&device, tlas.as_ref().unwrap().address)?;
    assert_eq!(
        hits,
        [
            0xabcd, cid0, 0, 0x4040, 0xabcd, cid0, 1, 0x8040, 0, 0, 0, 0, 0xabcd, cid1, 0, 0x4040
        ],
    );
    Ok(())
}

// Mirror PersistentRayPool's peak dimensions without making the RHI depend on the renderer.
const PEAK_PTLAS: PtlasConfig = PtlasConfig {
    instance_count: 131_072 + 65_536,
    max_instance_per_partition: 131_072,
    partition_count: 256,
    max_instance_in_global_partition: 65_536,
    fast_build: false,
};

#[test]
fn ptlas_partition_limit_includes_global_instances() -> Result<()> {
    PEAK_PTLAS.validate_partition_limit(65_792)?;
    assert!(PEAK_PTLAS.validate_partition_limit(65_791).is_err());
    let overflowing = PtlasConfig {
        partition_count: u32::MAX,
        ..PEAK_PTLAS
    };
    assert!(overflowing.validate_partition_limit(u32::MAX).is_err());
    Ok(())
}

fn probe_ptlas_sizes(device: &VulkanDevice, ext: &PtlasDevice) -> Result<()> {
    // Isolate the cost of the larger instance pool from that of a dense spatial partition.
    let previous = PtlasConfig {
        instance_count: 131_072,
        max_instance_per_partition: 16_384,
        ..PEAK_PTLAS
    };
    let larger_pool = PtlasConfig {
        instance_count: PEAK_PTLAS.instance_count,
        ..previous
    };
    for cfg in [previous, larger_pool, PEAK_PTLAS] {
        let (storage, scratch) = ext.build_sizes(device, cfg)?;
        println!(
            "PTLAS {cfg:?} storage={:.2} MiB scratch={:.2} MiB",
            storage as f64 / (1024.0 * 1024.0),
            scratch as f64 / (1024.0 * 1024.0),
        );
    }
    Ok(())
}

#[test]
fn ptlas_partitioned_build_update_and_ray_query_hit() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let Some(ext) = device.ptlas_device() else {
        return Ok(());
    };
    probe_ptlas_sizes(&device, ext)?;
    if device.mega_device().is_none() {
        return Ok(());
    }
    let mut temp = BuildResources::default();
    let blases = build_two_test_blases(&device, &mut temp)?;

    let cfg = PtlasConfig {
        instance_count: 4,
        max_instance_per_partition: 2,
        partition_count: 2,
        max_instance_in_global_partition: 2,
        fast_build: false,
    };
    let identity = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];
    // The shader reads the persistent slot ID, independent of the compact PTLAS index.
    let slot = PEAK_PTLAS.instance_count - 1;
    let init_writes = [
        PtlasWriteInstance {
            transform: identity,
            explicit_aabb: [0.; 6],
            instance_id: slot,
            instance_mask: 0x02,
            sbt_offset: 0,
            instance_flags: 0,
            instance_index: 0,
            partition_index: 0,
            blas: blases[0],
        },
        PtlasWriteInstance {
            transform: identity,
            explicit_aabb: [0.; 6],
            instance_id: 0x2222,
            instance_mask: 0x02,
            sbt_offset: 0,
            instance_flags: 0,
            instance_index: 1,
            partition_index: PTLAS_PARTITION_GLOBAL,
            blas: blases[1],
        },
    ];
    let init_buf = super::abi::upload(&device, "PtlasInitWrites", &init_writes)?;
    let init_cmds = [PtlasIndirectCommand {
        op_type: PtlasOp::WriteInstance as u32,
        arg_count: 2,
        arg_start_address: init_buf.device_address,
        arg_stride_bytes: size_of::<PtlasWriteInstance>() as u64,
    }];
    let deletions = crate::DeferredDeletionQueue::default();
    let mut ptlas = None;
    let (build_cmd, incremental) = PtlasTopLevel::prepare_host_commands(
        &device, &mut ptlas, cfg, &init_cmds, &mut temp, true, &deletions, 0,
    )?;
    assert!(!incremental);
    device.immediate_submit_raw(|cmd| build_cmd.record(&device, cmd))?;

    let allocation = |p: &PtlasTopLevel| (p.address, p.storage_bytes(), p.scratch_bytes());
    let original = allocation(ptlas.as_ref().unwrap());
    let ptlas_addr = original.0;
    let expected_hits = |id| {
        [
            slot, 0, 0, 0x4040, slot, 0, 1, 0x8040, 0, 0, 0, 0, id, 1, 0, 0x4040,
        ]
    };
    let hits1 = dispatch_test_ray(&device, ptlas_addr)?;
    assert_eq!(hits1, expected_hits(0x2222));

    let update_writes = [PtlasWriteInstance {
        transform: identity,
        explicit_aabb: [0.; 6],
        instance_id: 0x3333,
        instance_mask: 0x02,
        sbt_offset: 0,
        instance_flags: 0,
        instance_index: 1,
        partition_index: PTLAS_PARTITION_GLOBAL,
        blas: blases[1],
    }];
    let upd_buf = super::abi::upload(&device, "PtlasUpdWrites", &update_writes)?;
    let upd_cmds = [PtlasIndirectCommand {
        op_type: PtlasOp::WriteInstance as u32,
        arg_count: 1,
        arg_start_address: upd_buf.device_address,
        arg_stride_bytes: size_of::<PtlasWriteInstance>() as u64,
    }];
    let (upd_cmd, incremental) = PtlasTopLevel::prepare_host_commands(
        &device, &mut ptlas, cfg, &upd_cmds, &mut temp, false, &deletions, 0,
    )?;
    assert!(incremental);
    assert_eq!(allocation(ptlas.as_ref().unwrap()), original);
    device.immediate_submit_raw(|cmd| upd_cmd.record(&device, cmd))?;

    let hits2 = dispatch_test_ray(&device, ptlas_addr)?;
    assert_eq!(hits2, expected_hits(0x3333));

    // Verify double-buffered ping-pong out-of-place incremental update (`src_as = ptlas_a -> dst_as = ptlas_b`)!
    let mut ptlas_b = None;
    let pp_writes = [PtlasWriteInstance {
        transform: identity,
        explicit_aabb: [0.; 6],
        instance_id: 0x4444,
        instance_mask: 0x02,
        sbt_offset: 0,
        instance_flags: 0,
        instance_index: 1,
        partition_index: PTLAS_PARTITION_GLOBAL,
        blas: blases[1],
    }];
    let pp_buf = super::abi::upload(&device, "PtlasPingPongWrites", &pp_writes)?;
    let pp_cmds = [PtlasIndirectCommand {
        op_type: PtlasOp::WriteInstance as u32,
        arg_count: 1,
        arg_start_address: pp_buf.device_address,
        arg_stride_bytes: size_of::<PtlasWriteInstance>() as u64,
    }];
    let pp_cmds_buf = super::abi::upload(&device, "PtlasPingPongCmds", &pp_cmds)?;
    let pp_cnt_buf = super::abi::upload(&device, "PtlasPingPongCnt", &[1u32])?;
    let (pp_cmd, pp_inc) = PtlasTopLevel::prepare_indirect_from(
        &device,
        &mut ptlas_b,
        cfg,
        pp_cmds_buf.device_address,
        size_of::<PtlasIndirectCommand>() as u64,
        pp_cnt_buf.device_address,
        Some((ptlas_addr, cfg)),
        false,
        &deletions,
        0,
    )?;
    assert!(pp_inc);
    device.immediate_submit_raw(|cmd| pp_cmd.record(&device, cmd))?;
    let hits3 = dispatch_test_ray(&device, ptlas_b.as_ref().unwrap().address)?;
    assert_eq!(
        hits3,
        expected_hits(0x4444),
        "PTLAS ping-pong out-of-place incremental update failed"
    );
    Ok(())
}
