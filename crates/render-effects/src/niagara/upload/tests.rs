use super::*;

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
