//! Compare the production kernels on the device. Equality of live IDs,
//! including their order, protects both energy and the stratified light CDF.
use super::*;
use bytemuck::Zeroable;
use engine_render_core::{GpuCamera, GpuLight, layout::*, shaders};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice, pipelines::PipelinePool, vk,
};

fn fixtures(count: u32, dense: bool) -> Vec<GpuLight> {
    let mut seed = 1u32;
    let mut uniform = || {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        (seed >> 8) as f32 / 16777216.0
    };
    (0..count)
        .map(|i| {
            let mut l = GpuLight::zeroed();
            l.dir_and_type[3] = match i {
                0 => 0.,
                1 => 6.,
                _ => (i % 5 + 1) as f32,
            };
            if dense {
                l.pos_and_range = [0., 0., -1., 20.];
            } else {
                let z = 0.15 * 5000f32.powf(uniform());
                l.pos_and_range = [
                    (uniform() * 4. - 2.) * z,
                    (uniform() * 2. - 1.) * z,
                    if i % 11 == 0 { z } else { -z },
                    0.05 + 0.2 * z * uniform(),
                ];
                l.shape_params[1] = 4. + 0.1 * z;
            }
            l
        })
        .collect()
}

#[test]
#[ignore = "requires Vulkan"]
fn parent_culling_preserves_ordered_froxel_lists() -> Result<()> {
    let device = VulkanDevice::new(false)?;
    let heap = BindlessHeap::new(device.clone())?;
    let mut pool = PipelinePool::new(device.clone(), heap.pipeline_layout);
    let pipeline = pool.compute(shaders::LIGHT_GRID_CULL_COMP)?;
    let make = |name, bytes, location| {
        GpuBuffer::new(
            device.clone(),
            MemoryClass::Frame,
            name,
            bytes as u64,
            vk::BufferUsageFlags::STORAGE_BUFFER,
            location,
        )
    };
    let mut camera = make(
        "Test camera",
        size_of::<GpuCamera>(),
        MemoryLocation::CpuToGpu,
    )?;
    let mut lights = make(
        "Test lights",
        MAX_LIGHTS as usize * size_of::<GpuLight>(),
        MemoryLocation::CpuToGpu,
    )?;
    let grids = [
        make(
            "Fine",
            LIGHT_GRID_WORDS as usize * 4,
            MemoryLocation::GpuToCpu,
        )?,
        make(
            "Two levels",
            LIGHT_GRID_WORDS as usize * 4,
            MemoryLocation::GpuToCpu,
        )?,
    ];
    for (count, dense) in [
        (MAX_LIGHTS, true),
        (MAX_LIGHTS, false),
        (1025, false),
        (129, false),
        (2, false),
        (0, false),
    ] {
        let mut cam = GpuCamera::zeroed();
        for i in 0..4 {
            cam.view[i][i] = 1.;
        }
        cam.proj[0][0] = 0.81;
        cam.proj[1][1] = if dense { 1.44 } else { -1.44 };
        cam.jitter_and_flags = [0.0011, -0.0022, 0., 0.];
        cam.screen_and_counts = [323, 185, count, 0];
        cam.primary_lights = lights.device_address;
        camera.write_mapped(0, bytemuck::bytes_of(&cam))?;
        if count > 0 {
            lights.write_mapped(0, bytemuck::cast_slice(&fixtures(count, dense)))?;
        }
        device.immediate_submit(|cmd| unsafe {
            let api = &device.device;
            api.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
            let run = |index: usize, build_parent, groups: [u32; 3]| {
                let pc = LightGridPush {
                    camera_bda: camera.device_address,
                    light_grid_bda: grids[index].device_address,
                    parent_width: if index == 0 { 1 } else { LIGHT_PARENT_WIDTH },
                    build_parent,
                };
                api.cmd_push_constants(
                    cmd,
                    heap.pipeline_layout,
                    vk::ShaderStageFlags::ALL,
                    0,
                    bytemuck::bytes_of(&pc),
                );
                api.cmd_dispatch(cmd, groups[0], groups[1], groups[2]);
            };
            run(0, 0, LIGHT_GRID);
            run(1, 1, LIGHT_PARENTS);
            let writes = [vk::MemoryBarrier2::default()
                .src_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .src_access_mask(vk::AccessFlags2::SHADER_WRITE)
                .dst_stage_mask(vk::PipelineStageFlags2::COMPUTE_SHADER)
                .dst_access_mask(vk::AccessFlags2::SHADER_READ | vk::AccessFlags2::SHADER_WRITE)];
            api.cmd_pipeline_barrier2(cmd, &vk::DependencyInfo::default().memory_barriers(&writes));
            run(1, 0, LIGHT_GRID);
        })?;
        let a = bytemuck::cast_slice::<_, u32>(grids[0].read_mapped()?);
        let b = bytemuck::cast_slice::<_, u32>(grids[1].read_mapped()?);
        let global = (LIGHT_GRID_CELLS * LIGHT_CELL_WORDS) as usize;
        assert_eq!(a[global], count.min(2));
        assert_eq!(
            &a[global..=global + a[global] as usize],
            &b[global..=global + a[global] as usize]
        );
        let mut peak = 0;
        for k in 0..LIGHT_GRID_CELLS {
            let offset = (k * LIGHT_CELL_WORDS) as usize;
            let n = a[offset];
            assert!(n <= count.saturating_sub(2));
            let end = offset + n.div_ceil(32 / LIGHT_INDEX_BITS) as usize;
            assert_eq!(
                &a[offset..=end],
                &b[offset..=end],
                "cell {k} at {count} lamps"
            );
            peak = peak.max(n);
        }
        if dense {
            assert_eq!(peak, count - 2);
        }
        if count > 2 {
            assert!(peak > 0);
        }
    }
    Ok(())
}
