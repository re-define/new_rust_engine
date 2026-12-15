//! Reproduce one frame of visual change without moving the camera.
//! Only the selection index is synthetic. The IDs, page data, asset bindings,
//! materials and rendering path all come from the actual 600-frame route.
#[allow(dead_code)]
#[path = "../../apps/citadel-studio/src/camera.rs"]
mod camera;
#[allow(dead_code)]
#[path = "../../apps/citadel-studio/src/packages.rs"]
mod packages;
use anyhow::{Result, ensure};
use engine_render_core::{ShadowMode, static_scene::StaticScene};
use engine_runtime::FrameInput;
use engine_world::{RepresentationIndex, RepresentationNode, World};
use glam::DVec3;
use std::{collections::BTreeSet, path::Path};

fn selected(w: &World) -> BTreeSet<u32> {
    w.representation_selection()
        .unwrap()
        .visible
        .iter()
        .copied()
        .collect()
}
fn replay(w: &mut World, eye: DVec3, pages: &BTreeSet<u32>) -> Result<()> {
    // Keep the scene, its actual source meshes and page metadata immutable.
    // Use a temporary selection index as a mask so only the recorded IDs survive.
    let count = w.resource::<StaticScene>().unwrap().pages().len() as u32;
    let nodes = (0..count)
        .map(|id| {
            let p = if pages.contains(&id) {
                eye
            } else {
                eye + DVec3::splat(1e6)
            };
            RepresentationNode {
                level: 0,
                min: p,
                max: p,
                horizon: true,
                error_m: 0.,
                original: id..id + 1,
                aggregate: 0..0,
                children: vec![],
            }
        })
        .collect();
    w.install_representations(RepresentationIndex::new(
        w.config().representation.unwrap(),
        nodes,
        count,
    )?);
    Ok(())
}
fn compare(a: &[u8], b: &[u8]) -> String {
    let (mut sum, mut over8, mut over22, mut high) = (0_u64, 0, 0, 0);
    for (x, y) in a.chunks_exact(4).zip(b.chunks_exact(4)) {
        let delta = [0, 1, 2].map(|i| x[i].abs_diff(y[i]));
        let peak = delta.into_iter().max().unwrap();
        sum += delta.map(u64::from).into_iter().sum::<u64>();
        over8 += u32::from(peak > 8);
        over22 += u32::from(peak > 22);
        high = high.max(peak);
    }
    format!(
        "{:.6},{over8},{over22},{high}",
        sum as f64 / (a.len() * 3 / 4) as f64
    )
}
fn main() -> Result<()> {
    let args: Vec<_> = std::env::args().collect();
    ensure!(
        args.len() >= 4,
        "usage: partition-cuts SCENE NPCS FRAME [FRAME ...]"
    );
    let npcs = args[2].parse()?;
    let wanted = args[3..]
        .iter()
        .map(|s| s.parse::<u32>())
        .collect::<Result<BTreeSet<_>, _>>()?;
    ensure!(
        wanted.iter().all(|id| (11..=610).contains(id)),
        "frame must be in [11, 610]"
    );
    let scene =
        packages::catalog()?.open(packages::resolve_scene(Path::new("scenes"), &args[1]))?;
    let size = [1280, 720];
    let mut run = packages::StudioRun {
        size,
        npcs,
        ..Default::default()
    };
    run.render.shadow = ShadowMode::Vsm;
    let (mut engine, mut clock) = packages::load_offscreen(&scene, Path::new("assets"), &run)?;
    engine.use_scene_camera = true;
    camera::prime_view(
        &mut engine.world,
        scene.camera(),
        scene.sample_camera(0.),
        size,
    )?;
    ensure!(
        engine.world.representation_selection().is_some(),
        "enable static blocks first"
    );
    let mut prev = selected(&engine.world);
    let mut shots = Vec::new();
    let input = FrameInput::BENCHMARK;
    // Gather the actual selection history before freezing gameplay at frame 610.
    for i in 1..=610u32 {
        let cel = clock.publish_daylight(
            &mut engine.world,
            engine.hour_override,
            engine.day_cycle_enabled,
            input,
        );
        let view = packages::scene_view(&scene, &engine, i.saturating_sub(11) as f32 / 600.);
        let jitter = if i > 10 {
            camera::jitter(i - 11, size[0], size[1])
        } else {
            [0.; 2]
        };
        let cam = camera::make_camera(scene.camera(), view, size, size, &cel, jitter);
        let out = engine.step_frame(cam, input, false, None, cel.phase)?;
        ensure!(out.time.frame_id == u64::from(i));
        if i == 10 {
            engine.flush_gpu()?;
        }
        let current = selected(&engine.world);
        if wanted.contains(&i) {
            let fixed = camera::make_camera(scene.camera(), view, size, size, &cel, [0.; 2]);
            shots.push((i, prev, current.clone(), fixed, cel.phase.to_owned()));
        }
        prev = current;
    }
    engine.flush_gpu()?;
    engine.synchronous_streaming = true;
    engine.day_cycle_enabled = false;
    println!(
        "frame,changed_pages,from_pages,to_pages,control_mad,control_gt8,control_gt22,control_max,first_mad,first_gt8,first_gt22,first_max,steady_mad,steady_gt8,steady_gt22,steady_max,return_mad,return_gt8,return_gt22,return_max"
    );
    for (i, a, b, cam, phase) in shots {
        // On the first cut only, reset temporal histories. All further samples
        // reuse the previous frame history just like a regular page change.
        let mut sample = |pages: &BTreeSet<u32>, warm: u32, cut: bool| -> Result<Vec<u8>> {
            replay(&mut engine.world, cam.world_pos, pages)?;
            for idx in 0..warm {
                let input = if idx == 0 && cut {
                    FrameInput::WARMUP.with_camera_cut()
                } else {
                    FrameInput::WARMUP
                };
                engine.step_frame(cam.clone(), input, false, None, &phase)?;
            }
            let out = engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, &phase)?;
            ensure!(
                pages == &selected(&engine.world),
                "the captured page set was not replayed exactly"
            );
            Ok(out.rgba8.unwrap())
        };
        let first = sample(&a, 32, true)?;
        let ref_a = sample(&a, 0, false)?;
        let switch = sample(&b, 0, false)?;
        let ref_b = sample(&b, 32, false)?;
        let again = sample(&a, 32, false)?;
        println!(
            "{i},{},{},{},{},{},{},{}",
            a.symmetric_difference(&b).count(),
            a.len(),
            b.len(),
            compare(&first, &ref_a),
            compare(&ref_a, &switch),
            compare(&ref_a, &ref_b),
            compare(&ref_a, &again)
        );
    }
    Ok(())
}
