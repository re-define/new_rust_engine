use super::*;
use engine_gpu_abi::HUD_TILE_SIZE as TILE;

const COLOR: [u8; 4] = [12, 34, 56, 78];

fn references(batch: &HudBatch, origin: [u32; 2]) -> &[u32] {
    let tile = batch.tiles.iter().find(|t| [t.x, t.y] == origin).unwrap();
    &batch.indices[tile.first as usize..(tile.first + tile.count) as usize]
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
    batch.prepare(&frame, [2 * TILE; 2]);
    assert_eq!(batch.tiles.len(), 4);
    assert_eq!(references(&batch, [0, 0]), [1]);
    assert_eq!(references(&batch, [TILE, 0]), [0, 1]);
    assert_eq!(references(&batch, [0, TILE]), [1, 2, 3]);
    assert_eq!(references(&batch, [TILE, TILE]), [0, 1, 2, 5]);

    batch.prepare(&frame, [TILE; 2]);
    assert_eq!(batch.tiles.len(), 1);
    assert_eq!(batch.indices, [1]);
    frame.clear();
    batch.prepare(&frame, [2 * TILE; 2]);
    assert!(batch.tiles.is_empty() && batch.indices.is_empty());
}

#[test]
fn sparse_far_edge_never_wraps_into_visible_origin() {
    let mut frame = HudFrame::default();
    frame.text([u32::MAX - 1; 2], "LL", 2, COLOR);
    let mut batch = HudBatch::default();
    batch.prepare(&frame, [u32::MAX; 2]);
    assert_eq!(batch.tiles.len(), 1);
    assert_eq!(references(&batch, [u32::MAX - (TILE - 1); 2]), [0]);
    batch.prepare(&frame, [1920, 1080]);
    assert!(batch.tiles.is_empty() && batch.indices.is_empty());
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
