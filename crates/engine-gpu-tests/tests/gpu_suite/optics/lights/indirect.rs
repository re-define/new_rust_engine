//! Indirect light transport, cache ownership and secondary emitter sampling.
use super::*;
use engine_render_core::{
    RadianceMode, SecondaryRays,
    layout::draw_flags::{WORLD_LIGHT_ANCHORS, WORLD_LIGHT_TAIL},
};

// Hold the WorldCache layer constant across both transitions. Mega still
// traces misses in hardware even though its initial lookup is screen-first.
pub(super) fn check_world_gi_switches(
    engine: &mut EngineRuntime,
    camera: &CameraSnapshot,
    phase: &str,
) -> Result<()> {
    for rays in [
        SecondaryRays::Mega,
        SecondaryRays::Screen,
        SecondaryRays::Mega,
    ] {
        engine.render_config.options = RenderOptions {
            rays,
            indirect: IndirectMode::Gi12,
            radiance_cache: RadianceMode::World,
            ..Default::default()
        };
        let hardware = rays != SecondaryRays::Screen;
        for reuse in [false, true] {
            let result =
                engine.step_frame(camera.clone(), FrameInput::WARMUP, false, None, phase)?;
            let graph = result.metrics.rdg.graph.as_ref().unwrap();
            let reads = |name: &str, prefix: &str| {
                let pass = graph
                    .gpu
                    .nodes
                    .iter()
                    .find(|p| p.name == name && !p.skipped)
                    .unwrap_or_else(|| panic!("missing {name} in {rays:?}"));
                pass.reads.iter().any(|label| label.starts_with(prefix))
            };
            for pass in ["TraceWorldCache", "GiTraceBounces"] {
                assert_eq!(reads(pass, "sky_prefilter [I"), hardware, "{pass} {rays:?}");
            }
            assert_eq!(reads("Gi12Resolve", "sky_sh_buf [B"), hardware, "{rays:?}");
            assert_eq!(reads("Gi12Resolve", "GiPixels"), reuse, "{rays:?}");
            assert_eq!(reads("GiScheduleRays", "GiAtlas"), reuse, "{rays:?}");
        }
    }
    Ok(())
}

#[test]
#[ignore = "requires Vulkan NV clusters and Afterlight assets"]
fn secondary_light_selection_preserves_flux_over_a_sampled_tail() -> Result<()> {
    let (mut e, cam, phase) = fixture(RenderOptions {
        exposure: CameraExposure::Fixed { gain_ev: 0. },
        rays: SecondaryRays::Hardware,
        reflections: SurfaceMode::Off,
        local_shadows: LocalShadows::Mega,
        shadow: ShadowMode::Mega,
        ..Default::default()
    })?;
    let matte = e.assets.insert_named(
        "offscreen/matte",
        MaterialAsset {
            base_color: [0.85, 0.85, 0.85, 1.],
            roughness: 1.,
            ..Default::default()
        },
    );
    for z in [2., -6.] {
        panel(&mut e, &cam, matte.id, z, 30.)?;
    }
    let dark = capture(&mut e, &cam, phase, 18)?;
    let mut reference = None;
    let mut previous = Vec::new();
    for (count, shadowed) in [(1, false), (96, true), (96, false)] {
        for id in previous.drain(..) {
            e.world.despawn(id);
        }
        for i in 0..count {
            // Four times as much blue as red in half the fixtures. Equal
            // total RGB, different proposal masses and visibility flags.
            let color = if count == 1 {
                [0.625, 0.5, 0.625]
            } else if i % 2 == 0 {
                [1., 0.75, 0.25]
            } else {
                [0.25, 0.25, 1.]
            };
            let lamp = LightComponent::point(color, 200. / count as f32, 4., 0.1)
                .with_casts_shadows(shadowed);
            previous.push(e.world.spawn(EntitySpawnDesc {
                tags: EntityTags::PERSISTENT | EntityTags::LIGHT,
                world_position: cam.world_pos - DVec3::Z * 4.2,
                light: Some(lamp),
                ..Default::default()
            })?);
        }
        let mut rgb = [0.; 3];
        let mut work = [0u64; 5];
        for frame in 0..72 {
            let read = frame >= 48;
            let out = e.step_frame(cam.clone(), FrameInput::WARMUP, read, None, phase)?;
            if !read {
                continue;
            }
            let light = center_mean(&out.rgba8.unwrap(), 16);
            for (sum, x) in rgb.iter_mut().zip(light) {
                *sum += x / 24.;
            }
            let stats = out.metrics.gpu_stream.hit_lighting;
            let [hits, visits, overflow, eligible, selected] = stats;
            assert!(visits <= hits * (WORLD_LIGHT_ANCHORS + WORLD_LIGHT_TAIL));
            assert!(overflow <= hits && eligible <= visits && selected <= eligible.min(hits));
            for (sum, x) in work.iter_mut().zip(stats) {
                *sum += u64::from(x);
            }
        }
        println!(
            "Offscreen {count} lamps shadowed={shadowed} RGB {rgb:.2?} dark {dark:.2?} secondary work {work:?}"
        );
        assert!(work[0] > 0 && work[1] > 0);
        assert_eq!(work[2] > 0, count > WORLD_LIGHT_ANCHORS + WORLD_LIGHT_TAIL);
        if shadowed {
            assert!(work[4] > 0 && work[4] * 4 < work[3]);
        } else {
            assert_eq!(&work[3..], &[0, 0]);
        }
        let target = *reference.get_or_insert(rgb);
        for k in 0..3 {
            assert!(rgb[k] > dark[k] + 8., "dark {dark:?} lit {rgb:?}");
            assert!(
                (rgb[k] - target[k]).abs() < 6.,
                "reference {target:?} vs {rgb:?}"
            );
        }
    }
    Ok(())
}
