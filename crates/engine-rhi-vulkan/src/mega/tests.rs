use super::*;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Result, ensure};
use ash::vk;
use std::sync::Arc;

const TEST_POSITIONS: [[f32; 3]; 7] = [
    [0., 0., 0.],
    [0., 1., 0.],
    [1., 0., 0.],
    [1., 1., 0.],
    [2., 0., 0.],
    [2., 1., 0.],
    [3., 0., 0.],
];
const TEST_INDICES: [u8; 12] = [0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0];

fn aligned_addr(buf: &GpuBuffer, align: u64) -> u64 {
    buf.device_address.next_multiple_of(align)
}

fn readback_rt_buffer(device: &Arc<VulkanDevice>, name: &str, bytes: u64) -> Result<GpuBuffer> {
    GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        name,
        bytes,
        BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
        MemoryLocation::GpuToCpu,
    )
}

fn triangle_cluster_info(
    cluster_id: u32,
    triangles: u32,
    vertices: u32,
    indices: u64,
    positions: u64,
) -> vk::ClusterAccelerationStructureBuildTriangleClusterInfoNV {
    vk::ClusterAccelerationStructureBuildTriangleClusterInfoNV {
        cluster_id,
        cluster_flags: vk::ClusterAccelerationStructureClusterFlagsNV::empty(),
        triangle_cluster_info_packed: vk::Packed9_9_6_4_4::new(triangles, vertices, 0, 1, 1),
        base_geometry_index_and_geometry_flags:
            vk::ClusterAccelerationStructureGeometryIndexAndGeometryFlagsNV {
                geometry_index_and_geometry_flags: vk::Packed24_5_3::new(0, 4),
            },
        index_buffer_stride: 1,
        vertex_buffer_stride: 12,
        geometry_index_and_flags_buffer_stride: 0,
        opacity_micromap_index_buffer_stride: 0,
        index_buffer: indices,
        vertex_buffer: positions,
        geometry_index_and_flags_buffer: 0,
        opacity_micromap_array: 0,
        opacity_micromap_index_buffer: 0,
    }
}

fn upload_two_cluster_mesh(
    device: &Arc<VulkanDevice>,
    prefix: &str,
    cid0: u32,
    cid1: u32,
) -> Result<(GpuBuffer, GpuBuffer, GpuBuffer)> {
    let pos_buf = super::abi::upload(device, &format!("{prefix}Pos"), &TEST_POSITIONS)?;
    let idx_buf = super::abi::upload(device, &format!("{prefix}Idx"), &TEST_INDICES)?;
    let infos = [
        triangle_cluster_info(cid0, 2, 4, idx_buf.device_address, pos_buf.device_address),
        triangle_cluster_info(
            cid1,
            1,
            3,
            idx_buf.device_address + 8,
            pos_buf.device_address + 4 * 12,
        ),
    ];
    let infos_buf =
        unsafe { super::abi::upload_vk_structs(device, &format!("{prefix}TriInfos"), &infos)? };
    Ok((pos_buf, idx_buf, infos_buf))
}

fn base_indirect_build(
    limits: ClusterBuildLimits,
    implicit: Option<(&GpuBuffer, u64, u64)>,
    scratch: (&GpuBuffer, u64, u64),
    dst_addresses: (&GpuBuffer, u64),
    src_infos: (&GpuBuffer, usize, usize),
) -> NvIndirectBuild {
    let (implicit, implicit_bytes) = implicit.map_or((0, 0), |(buf, bytes, align)| {
        (aligned_addr(buf, align), bytes)
    });
    let (src_buf, src_stride, src_count) = src_infos;
    NvIndirectBuild {
        limits,
        implicit,
        implicit_bytes,
        scratch: aligned_addr(scratch.0, scratch.2),
        scratch_bytes: scratch.1,
        dst_addresses: dst_addresses.0.device_address,
        dst_addresses_stride: 8,
        dst_addresses_bytes: dst_addresses.1,
        dst_sizes: 0,
        dst_sizes_stride: 0,
        dst_sizes_bytes: 0,
        src_infos: src_buf.device_address,
        src_infos_stride: src_stride as u64,
        src_infos_bytes: (src_stride * src_count) as u64,
        count_address: 0,
        resolution_flags: 0,
    }
}

fn ptlas_write_instance(
    matrix: [f32; 12],
    instance_id: u32,
    instance_index: u32,
    partition_index: u32,
    blas: u64,
) -> vk::PartitionedAccelerationStructureWriteInstanceDataNV {
    vk::PartitionedAccelerationStructureWriteInstanceDataNV::default()
        .transform(vk::TransformMatrixKHR { matrix })
        .instance_id(instance_id)
        .instance_mask(0x02)
        .instance_index(instance_index)
        .partition_index(partition_index)
        .acceleration_structure(blas)
}

struct PtlasWriteStep<'a> {
    cfg: PtlasConfig,
    writes: &'a [vk::PartitionedAccelerationStructureWriteInstanceDataNV],
    prev_src: Option<(u64, PtlasConfig)>,
    force_rebuild: bool,
}

fn run_ptlas_writes(
    device: &Arc<VulkanDevice>,
    slot: &mut Option<PtlasTopLevel>,
    temp: &mut BuildResources,
    deletions: &crate::DeferredDeletionQueue,
    step: PtlasWriteStep<'_>,
) -> Result<bool> {
    let writes_addr =
        temp.keep(unsafe { super::abi::upload_vk_structs(device, "PtlasWrites", step.writes)? });
    let cmd_rec = [
        vk::BuildPartitionedAccelerationStructureIndirectCommandNV::default()
            .op_type(vk::PartitionedAccelerationStructureOpTypeNV::WRITE_INSTANCE)
            .arg_count(step.writes.len() as u32)
            .arg_data(
                vk::StridedDeviceAddressNV::default()
                    .start_address(writes_addr)
                    .stride_in_bytes(PTLAS_WRITE_INSTANCE_BYTES as u64),
            ),
    ];
    let infos_addr =
        temp.keep(unsafe { super::abi::upload_vk_structs(device, "PtlasCmds", &cmd_rec)? });
    let count_addr = temp.keep(super::abi::upload(device, "PtlasCmdCount", &[1u32])?);
    let (build_cmd, incremental) = PtlasTopLevel::prepare_indirect_from(
        device,
        slot,
        super::PtlasBuildInput {
            cfg: step.cfg,
            src_infos_bda: infos_addr,
            src_infos_bytes: PTLAS_INDIRECT_COMMAND_BYTES as u64,
            src_infos_count_bda: count_addr,
            prev_src: step.prev_src,
            force_rebuild: step.force_rebuild,
            deletions,
            retire_tl: 0,
        },
    )?;
    device.immediate_submit_raw(|cmd| build_cmd.record(device, cmd))?;
    Ok(incremental)
}

struct TestRayPipeline {
    device: Arc<VulkanDevice>,
    module: vk::ShaderModule,
    layout: vk::PipelineLayout,
    pipeline: vk::Pipeline,
    output: GpuBuffer,
}

impl TestRayPipeline {
    fn new(device: &Arc<VulkanDevice>) -> Result<Self> {
        let spv = std::env::temp_dir().join(format!("test-ray-{}.spv", std::process::id()));
        let shader_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../shaders/tests/test_ray.slang");
        let status =
            std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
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
        let bytes = std::fs::read(&spv)?;
        let _ = std::fs::remove_file(&spv);
        let module = device.create_shader_module(&bytes)?;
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
        let (layout, pipeline) = unsafe {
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
            (layout, pipeline)
        };
        Ok(Self {
            device: Arc::clone(device),
            module,
            layout,
            pipeline,
            output,
        })
    }

    fn dispatch(&self, tlas_bda: u64) -> Result<[u32; 16]> {
        let cs = vk::ShaderStageFlags::COMPUTE;
        let vk = &self.device.device;
        unsafe {
            self.device.immediate_submit_raw(|cmd| {
                vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, self.pipeline);
                vk.cmd_push_constants(
                    cmd,
                    self.layout,
                    cs,
                    0,
                    bytemuck::cast_slice(&[tlas_bda, self.output.device_address]),
                );
                vk.cmd_dispatch(cmd, 1, 1, 1);
            })?;
        }
        let mut out = [0u32; 16];
        out.copy_from_slice(bytemuck::cast_slice::<_, u32>(
            &self.output.read_mapped()?[..64],
        ));
        Ok(out)
    }
}

impl Drop for TestRayPipeline {
    fn drop(&mut self) {
        let vk = &self.device.device;
        unsafe {
            vk.destroy_pipeline(self.pipeline, None);
            vk.destroy_pipeline_layout(self.layout, None);
            vk.destroy_shader_module(self.module, None);
        }
    }
}

/// Build two independent single-cluster Cluster-BLASes using the unified `NvIndirectBuild` API.
fn build_two_test_blases(
    device: &Arc<VulkanDevice>,
    temp: &mut BuildResources,
) -> Result<[u64; 2]> {
    let ext = device.mega_device().unwrap();
    let (_pos_buf, _idx_buf, infos_buf) = upload_two_cluster_mesh(device, "Test", 0, 1)?;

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
    let clas_addrs = readback_rt_buffer(device, "TestClasAddrs", 16)?;
    let blas_limits =
        ClusterBuildLimits::bottom_level(ClusterOpMode::ImplicitDestinations, 2, 1, 2, false);
    let blas_sizes = blas_limits.build_sizes(device);
    let blas_imp = super::abi::storage(
        device,
        blas_sizes.acceleration_structure_size,
        "TestBlasImp",
        ext.blas_alignment,
    )?;
    let blas_addrs = readback_rt_buffer(device, "TestBlasAddrs", 16)?;
    let scratch_bytes = build_sizes
        .build_scratch_size
        .max(blas_sizes.build_scratch_size)
        .max(4096);
    let scratch = super::abi::storage(device, scratch_bytes, "TestScratch", ext.scratch_alignment)?;
    let bottom_infos = [
        vk::ClusterAccelerationStructureBuildClustersBottomLevelInfoNV::default()
            .cluster_references_count(1)
            .cluster_references_stride(8)
            .cluster_references(clas_addrs.device_address),
        vk::ClusterAccelerationStructureBuildClustersBottomLevelInfoNV::default()
            .cluster_references_count(1)
            .cluster_references_stride(8)
            .cluster_references(clas_addrs.device_address + 8),
    ];
    let bottom_buf =
        unsafe { super::abi::upload_vk_structs(device, "TestBottomInfos", &bottom_infos)? };
    let c1 = AccelerationBuild::clusters_indirect(base_indirect_build(
        build_limits,
        Some((
            &clas_imp,
            build_sizes.acceleration_structure_size,
            ext.cluster_alignment,
        )),
        (&scratch, scratch_bytes, ext.scratch_alignment),
        (&clas_addrs, 16),
        (&infos_buf, TRIANGLE_CLUSTER_INFO_BYTES, 2),
    ));
    let c2 = AccelerationBuild::clusters_indirect(base_indirect_build(
        blas_limits,
        Some((
            &blas_imp,
            blas_sizes.acceleration_structure_size,
            ext.blas_alignment,
        )),
        (&scratch, scratch_bytes, ext.scratch_alignment),
        (&blas_addrs, 16),
        (&bottom_buf, CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, 2),
    ));
    device.immediate_submit_raw(|cmd| {
        c1.record(device, cmd);
        c2.record(device, cmd);
    })?;
    let out: [u64; 2] = *bytemuck::from_bytes(&blas_addrs.read_mapped()?[..16]);
    temp.keep_buffer(clas_imp);
    temp.keep_buffer(blas_imp);
    Ok(out)
}

fn check_triangle_cluster_implicit_move_and_cluster_id(
    device: &Arc<VulkanDevice>,
    ray_pipe: &TestRayPipeline,
) -> Result<()> {
    let Some(ext) = device.mega_device() else {
        return Ok(());
    };
    let (cid0, cid1) = (0x8000_0401u32, 0x8000_0402u32);
    let (_pos_buf, _idx_buf, infos_buf) = upload_two_cluster_mesh(device, "Clas", cid0, cid1)?;
    let count_buf = super::abi::upload(device, "ClasCount", &[2u32])?;

    let build_limits = ClusterBuildLimits::triangle_clusters(
        ClusterOp::BuildTriangleCluster,
        ClusterOpMode::ImplicitDestinations,
        2,
        [2, 4],
        [3, 7],
        false,
    );
    let build_sizes = build_limits.build_sizes(device);
    let implicit_buf = super::abi::storage(
        device,
        build_sizes.acceleration_structure_size,
        "ClasImplicitTmp",
        ext.cluster_alignment,
    )?;
    let build_scratch_bytes = build_sizes.build_scratch_size.max(4096);
    let scratch_buf = super::abi::storage(
        device,
        build_scratch_bytes,
        "ClasScratch",
        ext.scratch_alignment,
    )?;
    let tmp_addrs = readback_rt_buffer(device, "ClasTmpAddrs", 16)?;
    let tmp_sizes = readback_rt_buffer(device, "ClasTmpSizes", 8)?;

    let mut build_desc = base_indirect_build(
        build_limits,
        Some((
            &implicit_buf,
            build_sizes.acceleration_structure_size,
            ext.cluster_alignment,
        )),
        (&scratch_buf, build_scratch_bytes, ext.scratch_alignment),
        (&tmp_addrs, 16),
        (&infos_buf, TRIANGLE_CLUSTER_INFO_BYTES, 2),
    );
    build_desc.dst_sizes = tmp_sizes.device_address;
    build_desc.dst_sizes_stride = 4;
    build_desc.dst_sizes_bytes = 8;
    build_desc.count_address = count_buf.device_address;
    let build_cmd = AccelerationBuild::clusters_indirect(build_desc);
    device.immediate_submit_raw(|cmd| build_cmd.record(device, cmd))?;

    let built_addrs: [u64; 2] = *bytemuck::from_bytes(&tmp_addrs.read_mapped()?[..16]);
    let built_sizes: [u32; 2] = *bytemuck::from_bytes(&tmp_sizes.read_mapped()?[..8]);
    ensure!(
        built_addrs[0] != 0 && built_addrs[1] != 0 && built_sizes[0] > 0 && built_sizes[1] > 0,
        "implicit CLAS build returned empty outputs"
    );
    let align = ext.cluster_alignment;
    let s0 = u64::from(built_sizes[0]).next_multiple_of(align);
    let s1 = u64::from(built_sizes[1]).next_multiple_of(align);
    let arena = super::abi::storage(device, s0 + s1, "ClasCompactArena", align)?;
    let arena_base = aligned_addr(&arena, align);
    let dst_buf = super::abi::upload(device, "ClasCompactDsts", &[arena_base, arena_base + s0])?;
    let move_src = built_addrs.map(|addr| {
        vk::ClusterAccelerationStructureMoveObjectsInfoNV::default()
            .src_acceleration_structure(addr)
    });
    let move_src_buf = unsafe { super::abi::upload_vk_structs(device, "ClasMoveSrcs", &move_src)? };
    let move_limits = ClusterBuildLimits::move_objects(
        ClusterType::TriangleCluster,
        2,
        build_sizes.acceleration_structure_size,
        true,
    );
    let move_scratch_bytes = move_limits.build_sizes(device).build_scratch_size.max(4096);
    let move_scratch = super::abi::storage(
        device,
        move_scratch_bytes,
        "ClasMoveScratch",
        ext.scratch_alignment,
    )?;
    let mut move_desc = base_indirect_build(
        move_limits,
        None,
        (&move_scratch, move_scratch_bytes, ext.scratch_alignment),
        (&dst_buf, 16),
        (&move_src_buf, MOVE_OBJECTS_INFO_BYTES, 2),
    );
    move_desc.count_address = count_buf.device_address;
    let move_cmd = AccelerationBuild::clusters_indirect(move_desc);

    let blas_limits =
        ClusterBuildLimits::bottom_level(ClusterOpMode::ImplicitDestinations, 1, 2, 2, false);
    let blas_sizes = blas_limits.build_sizes(device);
    let blas_storage = super::abi::storage(
        device,
        blas_sizes.acceleration_structure_size,
        "CompactBlasStorage",
        ext.blas_alignment,
    )?;
    let blas_scratch_bytes = blas_sizes.build_scratch_size.max(4096);
    let blas_scratch = super::abi::storage(
        device,
        blas_scratch_bytes,
        "CompactBlasScratch",
        ext.scratch_alignment,
    )?;
    let blas_addrs = readback_rt_buffer(device, "CompactBlasAddrs", 8)?;
    let bottom_info = [
        vk::ClusterAccelerationStructureBuildClustersBottomLevelInfoNV::default()
            .cluster_references_count(2)
            .cluster_references_stride(8)
            .cluster_references(dst_buf.device_address),
    ];
    let bottom_buf =
        unsafe { super::abi::upload_vk_structs(device, "CompactBottomInfo", &bottom_info)? };
    let blas_cmd = AccelerationBuild::clusters_indirect(base_indirect_build(
        blas_limits,
        Some((
            &blas_storage,
            blas_sizes.acceleration_structure_size,
            ext.blas_alignment,
        )),
        (&blas_scratch, blas_scratch_bytes, ext.scratch_alignment),
        (&blas_addrs, 8),
        (&bottom_buf, CLUSTERS_BOTTOM_LEVEL_INFO_BYTES, 1),
    ));
    device.immediate_submit_raw(|cmd| {
        move_cmd.record(device, cmd);
        blas_cmd.record(device, cmd);
    })?;
    let blas_bda: u64 = *bytemuck::from_bytes(&blas_addrs.read_mapped()?[..8]);
    ensure!(blas_bda != 0, "compacted Cluster-BLAS address is zero");

    let mut tlas = None;
    let top = RayTopLevel::prepare(
        device,
        &mut tlas,
        &[RayInstance {
            transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
            id_and_mask: 0x0200abcd,
            flags: 0,
            blas: blas_bda,
        }],
    )?;
    device.immediate_submit_raw(|cmd| top.record(device, cmd))?;

    let hits = ray_pipe.dispatch(tlas.as_ref().unwrap().address)?;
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

fn probe_ptlas_sizes(ext: &PtlasDevice) -> Result<()> {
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
        let (storage, scratch) = ext.build_sizes(cfg)?;
        println!(
            "PTLAS {cfg:?} storage={:.2} MiB scratch={:.2} MiB",
            engine_telemetry::mib(storage),
            engine_telemetry::mib(scratch),
        );
    }
    Ok(())
}

#[test]
fn ptlas_and_triangle_cluster_build_move_update_and_ray_query() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    if device.mega_device().is_none() && device.ptlas_device().is_none() {
        return Ok(());
    }
    let ray_pipe = TestRayPipeline::new(&device)?;
    check_triangle_cluster_implicit_move_and_cluster_id(&device, &ray_pipe)?;
    let Some(ext) = device.ptlas_device() else {
        return Ok(());
    };
    probe_ptlas_sizes(ext)?;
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
    let deletions = crate::DeferredDeletionQueue::default();
    let mut ptlas = None;
    let incremental = run_ptlas_writes(
        &device,
        &mut ptlas,
        &mut temp,
        &deletions,
        PtlasWriteStep {
            cfg,
            writes: &[
                ptlas_write_instance(identity, slot, 0, 0, blases[0]),
                ptlas_write_instance(identity, 0x2222, 1, PTLAS_PARTITION_GLOBAL, blases[1]),
            ],
            prev_src: None,
            force_rebuild: true,
        },
    )?;
    assert!(!incremental);

    let allocation = |p: &PtlasTopLevel| (p.address, p.storage_bytes(), p.scratch_bytes());
    let original = allocation(ptlas.as_ref().unwrap());
    let ptlas_addr = original.0;
    let expected_hits = |id| {
        [
            slot, 0, 0, 0x4040, slot, 0, 1, 0x8040, 0, 0, 0, 0, id, 1, 0, 0x4040,
        ]
    };
    assert_eq!(ray_pipe.dispatch(ptlas_addr)?, expected_hits(0x2222));

    let incremental = run_ptlas_writes(
        &device,
        &mut ptlas,
        &mut temp,
        &deletions,
        PtlasWriteStep {
            cfg,
            writes: &[ptlas_write_instance(
                identity,
                0x3333,
                1,
                PTLAS_PARTITION_GLOBAL,
                blases[1],
            )],
            prev_src: None,
            force_rebuild: false,
        },
    )?;
    assert!(incremental);
    assert_eq!(allocation(ptlas.as_ref().unwrap()), original);
    assert_eq!(ray_pipe.dispatch(ptlas_addr)?, expected_hits(0x3333));

    // Verify double-buffered ping-pong out-of-place incremental update (`src_as = ptlas_a -> dst_as = ptlas_b`)!
    let mut ptlas_b = None;
    let pp_inc = run_ptlas_writes(
        &device,
        &mut ptlas_b,
        &mut temp,
        &deletions,
        PtlasWriteStep {
            cfg,
            writes: &[ptlas_write_instance(
                identity,
                0x4444,
                1,
                PTLAS_PARTITION_GLOBAL,
                blases[1],
            )],
            prev_src: Some((ptlas_addr, cfg)),
            force_rebuild: false,
        },
    )?;
    assert!(pp_inc);
    assert_eq!(
        ray_pipe.dispatch(ptlas_b.as_ref().unwrap().address)?,
        expected_hits(0x4444),
        "PTLAS ping-pong out-of-place incremental update failed"
    );
    Ok(())
}
