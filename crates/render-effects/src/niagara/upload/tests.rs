use super::*;

fn emitter(slot: u32) -> GpuVfxEmitterDesc {
    GpuVfxEmitterDesc {
        pad0: [f32::from_bits(slot), 0.0, 0.0, 0.0],
        ..Default::default()
    }
}

fn batch(slot: u32, count: u32) -> GpuVfxSpawnBatch {
    GpuVfxSpawnBatch {
        header: [slot, count, 0, 0],
        ..Default::default()
    }
}

#[test]
fn packet_validation_separates_persistent_slots_from_per_frame_upload_limits() -> Result<()> {
    let last = GPU_VFX_PERSISTENT_EMITTERS - 1;
    let mut packet = VfxFramePacket {
        emitters: (0..GPU_VFX_MAX_EMITTERS)
            .map(|i| emitter(last - i))
            .collect(),
        spawns: vec![batch(last, 1); GPU_VFX_MAX_SPAWN_BATCHES as usize],
        ribbon_quads: vec![GpuVfxRibbonQuad::default(); GPU_VFX_MAX_RIBBON_QUADS as usize],
        ..Default::default()
    };
    validate_packet(&packet)?;
    let rejects = |packet: &VfxFramePacket, field: &str| {
        let message = validate_packet(packet).unwrap_err().to_string();
        assert!(message.contains(field), "{message}");
    };
    packet.ribbon_quads.push(GpuVfxRibbonQuad::default());
    rejects(&packet, "ribbon_quads");
    packet.ribbon_quads.clear();
    packet.spawns.push(batch(last, 1));
    rejects(&packet, "spawns");
    packet.spawns.clear();
    packet.emitters.push(emitter(0));
    rejects(&packet, "emitters");
    packet.emitters.truncate(2);
    packet.emitters[1] = emitter(last);
    rejects(&packet, "repeats persistent slot");
    packet.emitters[1] = emitter(GPU_VFX_PERSISTENT_EMITTERS);
    rejects(&packet, "invalid persistent slot");
    packet.emitters.clear();
    packet.spawns.push(batch(GPU_VFX_PERSISTENT_EMITTERS, 1));
    rejects(&packet, "spawn batch 0");
    Ok(())
}

#[test]
fn spawn_ring_budget_is_shared_by_all_batches_and_cannot_wrap() -> Result<()> {
    let mut packet = VfxFramePacket {
        emitters: vec![emitter(7)],
        spawns: vec![batch(7, GPU_VFX_MAX_PARTICLES - 1), batch(7, 1)],
        ..Default::default()
    };
    validate_packet(&packet)?;
    for count in [2, u32::MAX] {
        packet.spawns[1] = batch(7, count);
        let message = validate_packet(&packet).unwrap_err().to_string();
        assert!(
            message.contains("spawn batch 1") && message.contains("1 remain"),
            "{message}"
        );
    }
    packet.spawns.truncate(1);
    packet.spawns[0] = batch(7, GPU_VFX_MAX_PARTICLES);
    validate_packet(&packet)
}

#[test]
fn explicit_first_reset_does_not_clear_first_spawn_on_next_frame() {
    let mut history = History::default();
    let first = history.advance(DVec3::X * 1.0e10, true);
    let second = history.advance(DVec3::X * (1.0e10 + 0.25), false);
    assert!(first.reset && !second.reset);
    assert_eq!(second.camera_shift, [-0.25, 0.0, 0.0]);
    assert_eq!(second.alive_index, first.alive_index ^ 1);

    let cut = history.advance(DVec3::Z, true);
    assert!(cut.reset);
    assert_eq!(cut.camera_shift, [0.0; 3]);
    let resumed = history.advance(DVec3::ZERO, false);
    assert!(!resumed.reset);
    assert_eq!(resumed.camera_shift, [0.0, 0.0, 1.0]);
    assert!(History::default().advance(DVec3::ZERO, false).reset);
}

#[test]
fn ribbon_draw_ranges_preserve_order_and_reuse_grouped_packets() {
    fn quad(id: f32, smoke: bool) -> GpuVfxRibbonQuad {
        let style = if smoke {
            VfxRibbonStyle::SmokeTrail as u32
        } else {
            0
        };
        GpuVfxRibbonQuad {
            params: [style as f32, id, 0.0, 0.0],
            ..Default::default()
        }
    }
    let packet = [
        quad(0.0, false),
        quad(1.0, true),
        quad(2.0, false),
        quad(3.0, true),
    ];
    let mut scratch = Vec::new();
    let (grouped, split) = group_ribbons(&packet, &mut scratch);
    assert_eq!(split, 2);
    assert!(grouped.iter().map(|q| q.params[1]).eq([0.0, 2.0, 1.0, 3.0]));

    let (direct, split) = group_ribbons(&packet[..2], &mut scratch);
    assert_eq!(split, 1);
    assert_eq!(direct.as_ptr(), packet.as_ptr());
}
