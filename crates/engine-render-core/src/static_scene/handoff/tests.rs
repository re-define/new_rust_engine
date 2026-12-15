use super::*;
use crate::static_scene::StaticRow;
use engine_core::time::{EngineClock, FrameInput};
use glam::DVec3;

fn directory() -> Vec<Arc<StaticPage>> {
    use bytemuck::Zeroable;
    [
        vec![],
        vec![],
        vec![],
        vec![],
        vec![0, 1],
        vec![2, 3],
        vec![0, 1, 2, 3],
    ]
    .into_iter()
    .enumerate()
    .map(|(i, sources)| {
        Arc::new(StaticPage {
            id: i as u32,
            origin: DVec3::ZERO,
            mesh: engine_core::AssetId(1),
            material: engine_core::AssetId(2),
            tint: 0,
            policy: Default::default(),
            wind: false,
            cast_shadow: true,
            far_shadow: true,
            horizon: true,
            rows: Box::new([StaticRow::zeroed()]),
            original_rows: sources.len().max(1) as u32,
            sources: sources.into_boxed_slice(),
            center: DVec3::ZERO,
            radius: 1.,
            max_scale: 1.,
        })
    })
    .collect()
}

#[derive(Default)]
struct View {
    time: EngineClock,
    history: Handoffs,
}
impl View {
    fn draw(
        &mut self,
        pages: &[Arc<StaticPage>],
        ids: &[u32],
        input: FrameInput,
    ) -> Option<Box<Overlap>> {
        self.frame(pages, ids, input).overlap
    }
    fn frame(&mut self, pages: &[Arc<StaticPage>], ids: &[u32], input: FrameInput) -> StaticFrame {
        let mut frame = StaticFrame {
            pages: ids.iter().map(|&id| pages[id as usize].clone()).collect(),
            ..Default::default()
        };
        self.history
            .advance(pages, &mut frame, self.time.advance(input), |_| true);
        frame
    }
}

fn check_masks(blend: &Overlap, incoming: usize, outgoing: usize) -> u8 {
    assert_eq!(blend.incoming.len(), incoming);
    assert_eq!(blend.outgoing.len(), outgoing);
    let x = blend.incoming[0].1;
    let y = blend.outgoing[0].1;
    assert!(blend.incoming.iter().all(|&(_, v)| v == x));
    assert!(blend.outgoing.iter().all(|(_, v)| *v == y));
    let covers = |mask: u8, rank| (rank < (mask & 127)) == (mask & 128 != 0);
    for rank in 0..128u8 {
        assert_ne!(covers(x, rank), covers(y, rank));
    }
    x & 127
}

#[test]
fn merge_reverse_and_converge_even_when_game_time_is_frozen() {
    let pages = directory();
    let mut view = View::default();
    let draw = |view: &mut View, ids: &[u32]| view.draw(&pages, ids, FrameInput::WARMUP);
    assert!(draw(&mut view, &[4, 2, 3]).is_none());
    let first = check_masks(&draw(&mut view, &[6]).unwrap(), 1, 3);
    let second = check_masks(&draw(&mut view, &[6]).unwrap(), 1, 3);
    assert!(second > first);
    let same_view = view
        .draw(&pages, &[6], FrameInput::interactive(0., 0.))
        .unwrap();
    assert_eq!(check_masks(&same_view, 1, 3), second);
    assert_eq!(
        check_masks(&draw(&mut view, &[2, 4, 3]).unwrap(), 3, 1),
        first
    );
    assert!(draw(&mut view, &[2, 4, 3]).is_none());
    for _ in 0..8 {
        assert!(draw(&mut view, &[6]).is_some());
    }
    assert!(draw(&mut view, &[6]).is_none());
    assert_eq!(
        check_masks(&draw(&mut view, &[4, 5]).unwrap(), 2, 1),
        128 - first
    );
}

#[test]
fn partial_cuts_scene_replacements_and_camera_cuts_never_keep_stale_masks() {
    let mut view = View::default();
    let pages = directory();
    let tick = FrameInput::BENCHMARK;
    assert!(view.draw(&pages, &[0, 1, 2], tick).is_none());
    assert!(view.draw(&pages, &[6], tick).is_none());
    assert!(view.draw(&pages, &[5, 4], tick).is_some());
    assert!(
        view.draw(&pages, &[0, 1, 2, 3], tick.with_camera_cut())
            .is_none()
    );
    assert!(view.draw(&pages, &[4, 5], tick).is_some());
    assert!(view.draw(&directory(), &[6], tick).is_none());
}

#[test]
fn independently_changing_branches_do_not_mask_unrelated_pages() {
    let mut view = View::default();
    let pages = directory();
    let tick = FrameInput::BENCHMARK;
    assert!(view.draw(&pages, &[0, 1, 2, 3], tick).is_none());
    let blend = view.draw(&pages, &[4, 5], tick).unwrap();
    check_masks(&blend, 2, 4);
    let blend = view.draw(&pages, &[5, 1], tick).unwrap();
    check_masks(&blend, 1, 2);
    assert_eq!(blend.incoming[0].0, 0);
    assert!(
        blend
            .outgoing
            .iter()
            .all(|(page, _)| matches!(page.id, 2 | 3))
    );
}

#[test]
fn high_frame_rates_cannot_round_a_new_transition_to_completion() {
    let mut view = View::default();
    let pages = directory();
    let tick = FrameInput::offline(240).unwrap();
    assert!(view.draw(&pages, &[4, 5], tick).is_none());
    for _ in 0..35 {
        assert!(view.draw(&pages, &[6], tick).is_some());
    }
    assert!(view.draw(&pages, &[6], tick).is_none());
}

#[test]
fn boundary_reverses_without_restarting_and_releases_the_last_page() {
    let mut view = View::default();
    let pages = directory();
    let mut draw = |ids: &[u32]| view.frame(&pages, ids, FrameInput::BENCHMARK).boundary;
    assert!(draw(&[0]).is_none());
    let a = draw(&[0, 1]).unwrap();
    assert_eq!(a.incoming.len(), 1);
    assert_eq!(a.incoming[0].0, 1);
    assert!(a.outgoing.is_empty());
    assert!(!a.paired);
    let b = draw(&[1, 0]).unwrap();
    assert!(b.incoming[0].1 > a.incoming[0].1);
    let reverse = draw(&[0]).unwrap();
    assert_eq!(reverse.outgoing[0].0.id, 1);
    assert_eq!(reverse.outgoing[0].1, a.incoming[0].1);
    assert!(draw(&[0]).is_none());
    for _ in 0..8 {
        assert_eq!(draw(&[]).unwrap().outgoing[0].0.id, 0);
    }
    assert!(draw(&[]).is_none());
}

#[test]
fn single_sided_fades_never_compete_with_a_replacement_or_a_camera_cut() {
    let mut view = View::default();
    let pages = directory();
    let tick = FrameInput::WARMUP;
    view.frame(&pages, &[0, 1], tick);
    assert!(view.frame(&pages, &[0, 1, 5], tick).boundary.is_some());
    let split = view.frame(&pages, &[0, 1, 2, 3], tick);
    assert!(split.boundary.is_none());
    assert!(split.overlap.as_ref().unwrap().paired);
    check_masks(&split.overlap.unwrap(), 2, 1);
    let gap = view.frame(&pages, &[0, 1], tick);
    assert!(gap.overlap.is_none());
    assert_eq!(gap.boundary.unwrap().outgoing.len(), 2);
    let back = view.frame(&pages, &[4, 5], tick);
    assert!(back.boundary.unwrap().outgoing.is_empty());
    let cut = view.frame(&pages, &[0], tick.with_camera_cut());
    assert!(cut.overlap.is_none() && cut.boundary.is_none());
    assert!(view.frame(&pages, &[6], tick).boundary.is_none());
}
