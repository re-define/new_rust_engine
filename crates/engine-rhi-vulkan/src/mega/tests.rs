use super::*;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Result, ensure};
use ash::vk;
use std::sync::Arc;

#[test]
fn triangle_template_to_tlas() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let Some(ext) = device.mega.as_ref() else {
        return Ok(());
    };
    println!(
        "NV cluster limits {} verts {} tris align {}",
        ext.max_vertices, ext.max_triangles, ext.alignment
    );
    let mut temp = BuildResources::default();
    let mesh = GeometryInput {
        positions: vec![
            [0., 0., 0.],
            [0., 1., 0.],
            [1., 0., 0.],
            [1., 1., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [3., 0., 0.],
        ],
        indices: vec![0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0],
        clusters: vec![
            ClusterRange {
                first_index: 0,
                first_vertex: 0,
                triangles: 2,
                vertices: 4,
            },
            ClusterRange {
                first_index: 8,
                first_vertex: 4,
                triangles: 1,
                vertices: 3,
            },
        ],
        mesh_counts: vec![2],
    };
    let (resident, commands) = temp.compile(&device, &mesh, None)?;
    let mut tlas = None;
    let top = RayTopLevel::prepare(
        &device,
        &mut tlas,
        &[RayInstance {
            transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
            id_and_mask: 0x0200abcd,
            flags: 0,
            blas: resident.bottom_addresses[0],
        }],
    )?;
    device.immediate_submit_raw(|cmd| {
        for c in commands {
            c.record(&device, cmd);
        }
        top.record(&device, cmd);
    })?;
    // Exercise both indexed triangles and a miss. A valid address alone
    // cannot detect incorrect template strides or packed index types.
    let spv = std::env::temp_dir().join(format!("test-ray-{}.spv", std::process::id()));
    let status = std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
        .args([
            "src/test_ray.slang",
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
                bytemuck::cast_slice(&[tlas.as_ref().unwrap().address, output.device_address]),
            );
            vk.cmd_dispatch(cmd, 1, 1, 1);
        })?;
        vk.destroy_pipeline(pipeline, None);
        vk.destroy_pipeline_layout(layout, None);
        vk.destroy_shader_module(module, None);
    }
    assert_eq!(
        bytemuck::cast_slice::<_, u32>(&output.read_mapped()?[..64]),
        &[
            0xabcd, 0, 0, 0x4040, 0xabcd, 0, 1, 0x8040, 0, 0, 0, 0, 0xabcd, 1, 0, 0x4040
        ]
    );
    Ok(())
}

#[test]
fn shared_template_instantiates_multiple_poses_into_tlas() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    if device.mega.is_none() {
        return Ok(());
    }
    let positions = [
        [0., 0., 0.],
        [0., 1., 0.],
        [1., 0., 0.],
        [1., 1., 0.],
        [2., 0., 0.],
        [2., 1., 0.],
        [3., 0., 0.],
    ];
    let indices = [0u8, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0];
    let ranges = [
        ClusterRange {
            first_index: 0,
            first_vertex: 0,
            triangles: 2,
            vertices: 4,
        },
        ClusterRange {
            first_index: 8,
            first_vertex: 4,
            triangles: 1,
            vertices: 3,
        },
    ];
    let mut slot_resources = BuildResources::default();
    let mut scratch_pool = SharedScratchPool::default();
    let (shared, compile_cmd) = SharedClusterTemplate::compile(
        &device,
        &mut slot_resources,
        &mut scratch_pool,
        &ranges,
        &positions,
        &indices,
    )?;
    let pose_stride = (positions.len() as u64 * 28).next_multiple_of(16);
    let mut deformed = GpuBuffer::new(
        device.clone(),
        MemoryClass::RayTracing,
        "TestDeformedPoses",
        pose_stride * 2,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::CpuToGpu,
    )?;
    deformed.write_mapped(0, bytemuck::cast_slice(&positions))?;
    let shifted: Vec<[f32; 3]> = positions.iter().map(|p| [p[0] + 10., p[1], p[2]]).collect();
    deformed.write_mapped(pose_stride as usize, bytemuck::cast_slice(&shifted))?;

    let instances = shared.instantiate(&device, 2, deformed.device_address, pose_stride)?;
    let [inst_cmd, blas_cmd] = SharedClusterInstances::batch_commands(
        &device,
        &mut slot_resources,
        &mut scratch_pool,
        &[(&instances, 2)],
    )?;

    let mut tlas = None;
    let top = RayTopLevel::prepare(
        &device,
        &mut tlas,
        &[
            RayInstance {
                transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0x02001111,
                flags: 0,
                blas: instances.bottom_addresses[0],
            },
            RayInstance {
                transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0x02002222,
                flags: 0,
                blas: instances.bottom_addresses[1],
            },
        ],
    )?;
    device.immediate_submit_raw(|cmd| {
        compile_cmd.record(&device, cmd);
        inst_cmd.record(&device, cmd);
        blas_cmd.record(&device, cmd);
        top.record(&device, cmd);
    })?;
    assert_eq!(instances.bottom_addresses.len(), 2);
    assert_ne!(instances.bottom_addresses[0], instances.bottom_addresses[1]);
    Ok(())
}

fn dispatch_test_ray(device: &Arc<VulkanDevice>, tlas_bda: u64) -> Result<[u32; 16]> {
    let spv = std::env::temp_dir().join(format!(
        "test-ray-{}-{}.spv",
        std::process::id(),
        tlas_bda & 0xffff
    ));
    let status = std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
        .args([
            "src/test_ray.slang",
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

#[test]
fn triangle_cluster_implicit_move_objects_and_cluster_id_roundtrip() -> Result<()> {
    use bytemuck::Zeroable;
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

    // Custom packed ClusterIDs matching `(is_root << 31) | (phys_slot << 9) | local_c`.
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
    device.immediate_submit_raw(|cmd| {
        build_cmd.record(&device, cmd);
    })?;

    let built_addrs: [u64; 2] = *bytemuck::from_bytes(&tmp_addrs.read_mapped()?[..16]);
    let built_sizes: [u32; 2] = *bytemuck::from_bytes(&tmp_sizes.read_mapped()?[..8]);
    ensure!(
        built_addrs[0] != 0 && built_addrs[1] != 0 && built_sizes[0] > 0 && built_sizes[1] > 0,
        "implicit CLAS build returned empty outputs: addrs={built_addrs:?} sizes={built_sizes:?}"
    );
    let align = ext.cluster_alignment;
    let s0 = u64::from(built_sizes[0]).next_multiple_of(align);
    let s1 = u64::from(built_sizes[1]).next_multiple_of(align);
    let arena = super::abi::storage(&device, s0 + s1, "ClasCompactArena", align)?;
    let arena_base = arena.device_address.next_multiple_of(align);
    let compact_addrs = [arena_base, arena_base + s0];
    let compact_addrs_buf = super::abi::upload(&device, "ClasCompactAddrs", &compact_addrs)?;
    let move_srcs = [
        MoveObjectsInfo {
            src_as: built_addrs[0],
        },
        MoveObjectsInfo {
            src_as: built_addrs[1],
        },
    ];
    let move_srcs_buf = super::abi::upload(&device, "ClasMoveSrcs", &move_srcs)?;
    let move_limits =
        ClusterBuildLimits::move_objects(ClusterType::TriangleCluster, 2, s0 + s1, true);
    let move_sizes = move_limits.build_sizes(&device);
    let move_scratch = super::abi::storage(
        &device,
        move_sizes.build_scratch_size.max(ext.scratch_alignment),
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
        scratch_bytes: move_sizes.build_scratch_size.max(ext.scratch_alignment),
        dst_addresses: compact_addrs_buf.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 16,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: move_srcs_buf.device_address,
        src_infos_stride: size_of::<MoveObjectsInfo>() as u64,
        src_infos_bytes: (size_of::<MoveObjectsInfo>() * 2) as u64,
        count_address: count_buf.device_address,
        resolution_flags: 0,
    });

    // Build Cluster-BLAS from the compacted CLAS addresses using indirect count_address!
    let blas_info_buf = super::abi::upload(
        &device,
        "BlasInfo",
        &[Bottom {
            count: 2,
            stride: 8,
            clusters: compact_addrs_buf.device_address,
        }],
    )?;
    let blas_count_buf = super::abi::upload(&device, "BlasCount", &[1u32])?;
    let blas_limits = ClusterBuildLimits::bottom_level(
        ClusterOpMode::ImplicitDestinations,
        1,
        2,
        2,
        false,
    );
    let blas_sizes = blas_limits.build_sizes(&device);
    let blas_storage = super::abi::storage(
        &device,
        blas_sizes.acceleration_structure_size,
        "BlasImplicit",
        ext.blas_alignment,
    )?;
    let blas_scratch = super::abi::storage(
        &device,
        blas_sizes.build_scratch_size.max(ext.scratch_alignment),
        "BlasScratch",
        ext.scratch_alignment,
    )?;
    let blas_addr_buf = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "BlasAddrOut",
        8,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuToCpu,
    )?;
    let blas_cmd = AccelerationBuild::clusters_indirect(NvIndirectBuild {
        limits: blas_limits,
        implicit: blas_storage
            .device_address
            .next_multiple_of(ext.blas_alignment),
        implicit_bytes: blas_sizes.acceleration_structure_size,
        scratch: blas_scratch
            .device_address
            .next_multiple_of(ext.scratch_alignment),
        scratch_bytes: blas_sizes.build_scratch_size.max(ext.scratch_alignment),
        dst_addresses: blas_addr_buf.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: 8,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: blas_info_buf.device_address,
        src_infos_stride: size_of::<Bottom>() as u64,
        src_infos_bytes: size_of::<Bottom>() as u64,
        count_address: blas_count_buf.device_address,
        resolution_flags: 0,
    });

    device.immediate_submit_raw(|cmd| {
        move_cmd.record(&device, cmd);
        blas_cmd.record(&device, cmd);
    })?;
    // Drop temporary implicit CLAS buffer before ray query to prove compacted arena is self-contained!
    drop(implicit_buf);

    let blas_bda: u64 = *bytemuck::from_bytes(&blas_addr_buf.read_mapped()?[..8]);
    ensure!(blas_bda != 0, "implicit Cluster-BLAS address was 0");
    let mut tlas = None;
    let top = RayTopLevel::prepare(
        &device,
        &mut tlas,
        &[RayInstance {
            transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
            id_and_mask: 0x0200_abcd,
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
        "expected exact compacted custom ClusterIDs ({cid0:#x}, {cid1:#x})"
    );
    println!(
        "Compact CLAS roundtrip OK: sizes={built_sizes:?} (aligned {s0}+{s1} B), ClusterIDs={cid0:#x},{cid1:#x}"
    );
    Ok(())
}

#[test]
fn ptlas_partitioned_build_update_and_ray_query_hit() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    if device.mega_device().is_none() {
        return Ok(());
    }
    let Some(ptlas_dev) = device.ptlas_device() else {
        println!("VK_NV_partitioned_acceleration_structure not supported on this GPU, skipping");
        return Ok(());
    };
    println!(
        "VK_NV_partitioned_acceleration_structure ACTIVE (max_partitions={})",
        ptlas_dev.max_partition_count
    );

    // Build two separate Cluster-BLASes: mesh 0 at x=[0..1], mesh 1 at x=[2..3].
    let mut temp = BuildResources::default();
    let mesh = GeometryInput {
        positions: vec![
            [0., 0., 0.],
            [0., 1., 0.],
            [1., 0., 0.],
            [1., 1., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [3., 0., 0.],
        ],
        indices: vec![0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0],
        clusters: vec![
            ClusterRange {
                first_index: 0,
                first_vertex: 0,
                triangles: 2,
                vertices: 4,
            },
            ClusterRange {
                first_index: 8,
                first_vertex: 4,
                triangles: 1,
                vertices: 3,
            },
        ],
        mesh_counts: vec![1, 1],
    };
    let (resident, commands) = temp.compile(&device, &mesh, None)?;
    device.immediate_submit_raw(|cmd| {
        for c in commands {
            c.record(&device, cmd);
        }
    })?;

    let cfg = PtlasConfig {
        instance_count: 4,
        max_instance_per_partition: 2,
        partition_count: 2,
        max_instance_in_global_partition: 2,
        fast_build: false,
    };
    let identity = [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.];
    let init_writes = [
        PtlasWriteInstance {
            transform: identity,
            explicit_aabb: [0.; 6],
            instance_id: 0x1111,
            instance_mask: 0x02,
            sbt_offset: 0,
            instance_flags: 0,
            instance_index: 0,
            partition_index: 0,
            blas: resident.bottom_addresses[0],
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
            blas: resident.bottom_addresses[1],
        },
    ];
    let init_buf = super::abi::upload(&device, "PtlasInitWrites", &init_writes)?;
    let init_cmds = [PtlasIndirectCommand {
        op_type: PtlasOp::WriteInstance as u32,
        arg_count: 2,
        arg_start_address: init_buf.device_address,
        arg_stride_bytes: size_of::<PtlasWriteInstance>() as u64,
    }];
    let mut ptlas = None;
    let (build_cmd, incremental) =
        PtlasTopLevel::prepare_host_commands(&device, &mut ptlas, cfg, &init_cmds, &mut temp, true)?;
    assert!(!incremental);
    device.immediate_submit_raw(|cmd| build_cmd.record(&device, cmd))?;

    let ptlas_addr = ptlas.as_ref().unwrap().address;
    let hits1 = dispatch_test_ray(&device, ptlas_addr)?;
    assert_eq!(
        hits1,
        [
            0x1111, 0, 0, 0x4040, 0x1111, 0, 1, 0x8040, 0, 0, 0, 0, 0x2222, 1, 0, 0x4040
        ],
        "PTLAS initial build ray query mismatch"
    );

    // Incremental update: ONLY rewrite Global partition instance 1 -> instance_id = 0x3333.
    // Partition 0 is NOT touched at all and must remain intact!
    let update_writes = [PtlasWriteInstance {
        transform: identity,
        explicit_aabb: [0.; 6],
        instance_id: 0x3333,
        instance_mask: 0x02,
        sbt_offset: 0,
        instance_flags: 0,
        instance_index: 1,
        partition_index: PTLAS_PARTITION_GLOBAL,
        blas: resident.bottom_addresses[1],
    }];
    let upd_buf = super::abi::upload(&device, "PtlasUpdWrites", &update_writes)?;
    let upd_cmds = [PtlasIndirectCommand {
        op_type: PtlasOp::WriteInstance as u32,
        arg_count: 1,
        arg_start_address: upd_buf.device_address,
        arg_stride_bytes: size_of::<PtlasWriteInstance>() as u64,
    }];
    let (upd_cmd, incremental) = PtlasTopLevel::prepare_host_commands(
        &device,
        &mut ptlas,
        cfg,
        &upd_cmds,
        &mut temp,
        false,
    )?;
    assert!(incremental);
    device.immediate_submit_raw(|cmd| upd_cmd.record(&device, cmd))?;

    let hits2 = dispatch_test_ray(&device, ptlas_addr)?;
    assert_eq!(
        hits2,
        [
            0x1111, 0, 0, 0x4040, 0x1111, 0, 1, 0x8040, 0, 0, 0, 0, 0x3333, 1, 0, 0x4040
        ],
        "PTLAS incremental partition update failed to preserve partition 0 or update global"
    );
    println!("PTLAS build + incremental global-only update verified on RTX 5070!");
    Ok(())
}
