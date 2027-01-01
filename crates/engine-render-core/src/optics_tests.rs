//! Run shared Slang math on the actual device, without a swapchain or scene.
use anyhow::Result;
use engine_rhi::{BufferUsage, MemoryLocation, ShaderStage};
use engine_rhi_vulkan::{
    BindlessHeap, GpuBuffer, MemoryClass, VulkanDevice, pipelines::PipelinePool,
};

#[test]
#[ignore = "requires Vulkan and slangc"]
fn optical_shader_contracts() -> Result<()> {
    let code = engine_shader_build::compile_test_compute(
        "tests/optical_contracts",
        Some(std::path::Path::new(env!("OUT_DIR"))),
        &[],
        size_of::<u64>(),
    )?;
    let device = VulkanDevice::new(false)?;
    let heap = BindlessHeap::new(device.clone())?;
    let mut pool = PipelinePool::new(device.clone(), heap.pipeline_layout);
    let cs = pool.compute(&code)?;
    const TESTS: usize = 169 + 32 + 10 + 15 + 12 + 6 + 12 + 7 + 6 + 9 + 3 + 2 + 3 + 2 + 2;
    const FEEDBACK_OFFSET: usize = 384;
    const SCRATCH_OFFSET: usize = 2048;
    const _: () = assert!(TESTS <= FEEDBACK_OFFSET && (FEEDBACK_OFFSET + 5) * 4 <= SCRATCH_OFFSET);
    let output = GpuBuffer::new(
        device.clone(),
        MemoryClass::Readback,
        "Optical checks",
        (SCRATCH_OFFSET + 2048) as u64,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuToCpu,
    )?;
    // The shader does not index any bindless image. Only the output address
    // and the common pipeline layout are needed for these pure calculations.
    device.immediate_submit(|enc| {
        enc.bind_compute_pipeline(cs);
        enc.push_constants(
            heap.pipeline_layout,
            ShaderStage::ALL,
            0,
            &output.device_address,
        );
        enc.dispatch(1, 1, 1);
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
