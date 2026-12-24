use super::*;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Result, ensure};
use ash::vk;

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
