use super::*;
use engine_rhi::RhiBuffer;
use std::sync::Arc;

struct Mapped {
    base: u64,
    size: u64,
    bytes: Arc<Mutex<Vec<u8>>>,
}

impl RhiBuffer for Mapped {
    fn handle(&self) -> BufferHandle {
        BufferHandle::from_raw(self.base)
    }

    fn device_address(&self) -> u64 {
        self.base
    }

    fn size(&self) -> u64 {
        self.size
    }

    fn write_mapped(&mut self, offset: usize, data: &[u8]) -> Result<()> {
        self.bytes
            .lock()
            .unwrap()
            .get_mut(offset..offset + data.len())
            .context("mapping too short")?
            .copy_from_slice(data);
        Ok(())
    }
}

#[test]
fn mapped_slots_keep_painter_order_and_survive_failed_growth() -> Result<()> {
    let mut uploads = HudUploads::default();
    let mut frame = HudFrame::default();
    frame.rect([15, 0], [2, 1], [255; 4]);
    frame.rect([16, 0], [1, 1], [127; 4]);
    let no_alloc = |_| -> Result<RenderBuffer> { anyhow::bail!("unexpected allocation") };
    assert!(uploads.prepare(&frame, [15, 17], 0, 4, no_alloc)?.is_none());
    let extent = [17; 2];
    let first = Arc::new(Mutex::new(Vec::new()));
    let allocate = |size, base, bytes: Arc<Mutex<Vec<u8>>>| {
        bytes.lock().unwrap().resize(size as usize, 0);
        Ok(RenderBuffer::from_rhi(Box::new(Mapped {
            base,
            size,
            bytes,
        })))
    };
    let (original, pc) = uploads
        .prepare(&frame, extent, 0, 4, |size| {
            allocate(size, 0x1000, first.clone())
        })?
        .unwrap();
    let saved = first.lock().unwrap().clone();
    let tiles = (pc.tiles - pc.primitives) as usize;
    let indices = (pc.indices - pc.primitives) as usize;
    assert_eq!(
        &saved[..tiles],
        bytemuck::cast_slice::<_, u8>(frame.primitives())
    );
    assert_eq!(
        &saved[tiles..indices],
        bytemuck::cast_slice::<_, u8>(&uploads.batch.tiles)
    );
    assert_eq!(
        &saved[indices..indices + 12],
        bytemuck::cast_slice::<_, u8>(&[0u32, 0, 1])
    );
    assert_eq!(pc.tile_count, 2);

    for _ in 0..128 {
        frame.rect([0, 0], [1, 1], [42; 4]);
    }
    let (_, other) = uploads
        .prepare(&frame, extent, 1, 5, |size| {
            allocate(size, 0x3000, Arc::default())
        })?
        .unwrap();
    assert_ne!(other.primitives, pc.primitives);
    assert_eq!(*first.lock().unwrap(), saved);
    assert!(
        uploads
            .prepare(&frame, extent, 0, 4, |size| {
                allocate(size, u64::MAX - 8, Arc::default())
            })
            .is_err()
    );
    // The replacement maps the first two arrays but fails on the third.
    // The old slot must still be usable without allocating again.
    let mapped = (other.indices - other.primitives) as usize;
    let Err(error) = uploads.prepare(&frame, extent, 0, 4, |size| {
        Ok(RenderBuffer::from_rhi(Box::new(Mapped {
            base: 0x6000,
            size,
            bytes: Arc::new(Mutex::new(vec![0; mapped])),
        })))
    }) else {
        anyhow::bail!("incomplete HUD buffer was published");
    };
    assert_eq!(error.to_string(), "writing HUD indices");
    assert_eq!(error.root_cause().to_string(), "mapping too short");
    assert_eq!(*first.lock().unwrap(), saved);
    frame.clear();
    frame.rect([2, 1], [1, 1], [66; 4]);
    let (reused, small) = uploads.prepare(&frame, extent, 0, 6, no_alloc)?.unwrap();
    assert_eq!(reused, original);
    assert_eq!((small.ldr_slot, small.tile_count), (6, 1));
    assert_eq!(
        &first.lock().unwrap()[..(small.tiles - small.primitives) as usize],
        bytemuck::cast_slice::<_, u8>(frame.primitives())
    );
    Ok(())
}
