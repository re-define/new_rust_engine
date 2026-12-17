//! Run shared Slang math on the actual device, without a swapchain or scene.
use anyhow::{Result, ensure};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice, pipelines::PipelinePool, vk,
};

#[test]
#[ignore = "requires Vulkan and slangc"]
fn optical_shader_contracts() -> Result<()> {
    let path = std::env::temp_dir().join(format!("engine-optics-{}.spv", std::process::id()));
    let status = std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
        .args([
            "../../shaders/tests/optical_contracts.slang",
            "-I",
            "../../shaders",
            "-I",
            env!("OUT_DIR"),
            "-profile",
            "spirv_1_6",
            "-target",
            "spirv",
            "-entry",
            "main",
            "-o",
        ])
        .arg(&path)
        .status()?;
    ensure!(status.success(), "optical contracts did not compile");
    let code = std::fs::read(&path)?;
    std::fs::remove_file(path)?;
    let device = VulkanDevice::new(false)?;
    let heap = BindlessHeap::new(device.clone())?;
    let mut pool = PipelinePool::new(device.clone(), heap.pipeline_layout);
    let cs = pool.compute(&code)?;
    const TESTS: usize = 169 + 32 + 10 + 15 + 12 + 6 + 12 + 7 + 6 + 9 + 3;
    const FEEDBACK_OFFSET: usize = 384;
    const SCRATCH_OFFSET: usize = 2048;
    const _: () = assert!(TESTS <= FEEDBACK_OFFSET && (FEEDBACK_OFFSET + 5) * 4 <= SCRATCH_OFFSET);
    let output = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "Optical checks",
        (SCRATCH_OFFSET + 2048) as u64,
        vk::BufferUsageFlags::STORAGE_BUFFER,
        MemoryLocation::GpuToCpu,
    )?;
    // The shader does not index any bindless image. Only the output address
    // and the common pipeline layout are needed for these pure calculations.
    device.immediate_submit(|cmd| unsafe {
        let api = &device.device;
        api.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, cs);
        api.cmd_push_constants(
            cmd,
            heap.pipeline_layout,
            vk::ShaderStageFlags::ALL,
            0,
            bytemuck::bytes_of(&output.device_address),
        );
        api.cmd_dispatch(cmd, 1, 1, 1);
    })?;
    let data = output.read_mapped()?;
    let result = &bytemuck::cast_slice::<_, u32>(data)[..TESTS];
    for (i, &passed) in result.iter().enumerate() {
        assert_eq!(passed, 1, "optical_contracts.slang result[{i}]");
    }
    let feedback = bytemuck::cast_slice::<_, u32>(data);
    let pages = [
        (0, 0, 0, 0),
        (18, 0, 32, 0),
        (124, 1, 0, 63),
        (2047, 7, 127, 127),
        (0, 0, 128, 0),
    ];
    for (i, (id, mip, x, y)) in pages.into_iter().enumerate() {
        let key = crate::virtual_texture::pack_svt_tile_key(id, mip, x, y);
        assert_eq!(
            feedback[FEEDBACK_OFFSET + i],
            key,
            "Slang/Rust VT key mismatch for {id} mip {mip} tile {x},{y}"
        );
    }
    Ok(())
}
