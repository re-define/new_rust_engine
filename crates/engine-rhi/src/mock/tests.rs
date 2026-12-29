use super::*;
use crate::{BufferUsage, MemoryLocation, RhiBufferDesc, RhiDevice};

#[test]
fn mapped_writes_and_device_addresses_respect_full_buffer_ranges() -> Result<()> {
    let device = MockRhiDevice::default();
    let desc = RhiBufferDesc {
        name: "test",
        size: 4097,
        usage: BufferUsage::STORAGE_BUFFER,
        location: MemoryLocation::CpuToGpu,
        memory_class: 0,
    };
    let mut first = device.create_buffer(desc)?;
    let second = device.create_buffer(desc)?;
    assert!(first.device_address() + first.size() <= second.device_address());
    first.write_mapped(4096, &[1])?;
    assert!(first.write_mapped(4096, &[1, 2]).is_err());
    assert!(first.write_mapped(usize::MAX, &[1]).is_err());
    Ok(())
}

#[test]
fn draw_count_includes_indirect_commands_and_ignores_bindings() {
    let encoder = MockRenderEncoder::new(false);
    encoder.bind_graphics_pipeline(PipelineHandle::from_raw(1));
    encoder.draw_indirect(BufferHandle::from_raw(2), 0, 3, 16);
    encoder.draw(3, 1, 0, 0);
    assert_eq!(encoder.draw_count(), 2);
}
