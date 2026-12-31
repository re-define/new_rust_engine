use super::*;
use engine_gpu_abi::HUD_TILE_SIZE as TILE;

const COLOR: [u8; 4] = [12, 34, 56, 78];

fn tile_ranges(batch: &HudBatch) -> Vec<[u32; 4]> {
    batch
        .tiles
        .iter()
        .map(|t| [t.x, t.y, t.first, t.count])
        .collect()
}

#[test]
fn binning_clips_half_open_edges_preserves_layers_and_forgets_previous_frames() {
    let mut frame = HudFrame::default();
    frame.rect([TILE, 0], [TILE, 2 * TILE], COLOR);
    frame.rect([TILE - 1; 2], [2; 2], COLOR);
    frame.bar([0, TILE], [2 * TILE, TILE], 0.5, COLOR, [255; 4]);
    frame.rect([2 * TILE, 0], [1; 2], COLOR);
    frame.rect([TILE + 1; 2], [u32::MAX; 2], COLOR);
    let mut batch = HudBatch::default();
    batch.prepare(&frame, [2 * TILE; 2]).unwrap();
    // First encounter order is not row-major. The complete upload must also
    // preserve each tile's painter order without gaps or duplicate indices.
    assert_eq!(
        tile_ranges(&batch),
        [
            [TILE, 0, 0, 2],
            [TILE, TILE, 2, 4],
            [0, 0, 6, 1],
            [0, TILE, 7, 3],
        ]
    );
    assert_eq!(batch.indices, [0, 1, 0, 1, 2, 5, 1, 1, 2, 3]);

    batch.prepare(&frame, [TILE; 2]).unwrap();
    assert_eq!(tile_ranges(&batch), [[0, 0, 0, 1]]);
    assert_eq!(batch.indices, [1]);
    frame.clear();
    batch.prepare(&frame, [2 * TILE; 2]).unwrap();
    assert!(batch.tiles.is_empty() && batch.indices.is_empty());
}

#[test]
fn sparse_far_edge_never_wraps_into_visible_origin() {
    let mut frame = HudFrame::default();
    frame.text([u32::MAX - 1; 2], "LL", 2, COLOR);
    let mut batch = HudBatch::default();
    batch.prepare(&frame, [u32::MAX; 2]).unwrap();
    let last = u32::MAX - (TILE - 1);
    assert_eq!(tile_ranges(&batch), [[last, last, 0, 1]]);
    assert_eq!(batch.indices, [0]);
    batch.prepare(&frame, [1920, 1080]).unwrap();
    assert!(batch.tiles.is_empty() && batch.indices.is_empty());
}

#[test]
fn index_overflow_is_rejected_before_allocating_any_tiles() {
    // A single extra hit pushes the second rectangle's (2^16 - 1) * (2^16 + 1)
    // tiles past u32::MAX. Put the small one first to avoid a huge allocation
    // even if a regression checks the total only after binning each primitive.
    let extent = [65_535 * TILE, 65_537 * TILE];
    let mut frame = HudFrame::default();
    frame.rect([0; 2], [1; 2], COLOR);
    frame.rect([0; 2], extent, COLOR);
    let mut batch = HudBatch::default();
    assert!(matches!(
        batch.prepare(&frame, extent),
        Err(HudBatchError::IndexLimit)
    ));
    assert_eq!(batch.tiles.capacity(), 0);
    assert_eq!(batch.indices.capacity(), 0);
    frame.clear();
    frame.rect([0; 2], [u32::MAX; 2], COLOR);
    assert!(matches!(
        batch.prepare(&frame, [u32::MAX; 2]),
        Err(HudBatchError::IndexLimit)
    ));
    batch.prepare(&frame, [TILE; 2]).unwrap();
    assert_eq!(batch.indices, [0]);
    assert_eq!(tile_ranges(&batch), [[0, 0, 0, 1]]);
}

#[test]
fn glyph_orientation_high_bits_and_newlines_follow_shader_contract() {
    let mut frame = HudFrame::default();
    frame.text([12, 3], "L ?\r\n界", 3, COLOR);
    let [l, question, unknown] = frame.primitives() else {
        panic!("spaces and newlines must not emit primitives");
    };
    assert_eq!([l.width, l.height, l.glyph_scale], [15, 21, 3]);
    assert_eq!(l.rgba, 0x4e38_220c);
    assert_eq!(l.mask_lo & 0b11111, 1, "left stroke");
    assert_eq!(l.mask_lo >> 30, 3, "first two pixels of the baseline");
    assert_eq!(l.mask_hi, 7, "last three pixels of the baseline");
    assert_eq!([question.x, question.y], [48, 3]);
    assert_eq!([unknown.x, unknown.y], [12, 27]);
    assert_eq!(
        (unknown.mask_lo, unknown.mask_hi),
        (question.mask_lo, question.mask_hi)
    );
}

#[test]
fn diagnostics_respect_custom_artwork_and_leave_the_target_visible() {
    let mut frame = HudFrame::default();
    frame.rect([0, 0], [4, 4], COLOR);
    frame.draw_diagnostics([1920, 1080], HudSettings::default(), HudReadout::default());
    assert_eq!(frame.primitives().len(), 1);
    let settings = HudSettings {
        visible: true,
        ecs: true,
        streaming: true,
        ..HudSettings::default()
    };
    let data = HudReadout {
        fps: 120.0,
        frame_ms: 8.33,
        active_agents: 4,
        total_agents: 12,
        pending_bytes: u64::MAX,
        ready_bytes: 513,
        activated: u32::MAX,
        loaded: u32::MAX,
        unloaded: u32::MAX,
        ..HudReadout::default()
    };
    for [w, h] in [[48, 32], [128, 64], [320, 180], [1280, 720], [3840, 2160]] {
        frame.clear();
        frame.draw_diagnostics([w, h], settings, data);
        assert!(!frame.is_empty());
        for p in frame.primitives() {
            assert!(p.x + p.width <= w && p.y + p.height <= h);
            assert!(
                !(p.x..p.x + p.width).contains(&(w / 2))
                    || !(p.y..p.y + p.height).contains(&(h / 2))
            );
        }
    }
    assert!(frame.primitives().iter().any(|p| p.glyph_scale == 4));
    assert!(
        frame
            .primitives()
            .iter()
            .any(|p| p.mask_lo == font::mask('B') as u32)
    );
}
