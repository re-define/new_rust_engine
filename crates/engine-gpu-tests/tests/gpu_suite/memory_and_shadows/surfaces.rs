//! GI history stability without TAA and in-flight ECS surface/cluster policy swaps.
use super::*;

#[test]
#[ignore = "requires Vulkan and the afterlight scene assets"]
fn gi_history_reduces_stationary_noise_without_taa() -> Result<()> {
    use engine_render_core::{DenoiseMode, DirectMode, ParticleMode, RenderOptions, SurfaceMode};
    let run = packages::StudioRun {
        size: [642, 362], // include partially covered probe tiles
        render: RenderOptions {
            particles: ParticleMode::Off,
            direct: DirectMode::Clustered,
            reflections: SurfaceMode::Off,
            denoise: DenoiseMode::Off,
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, _, cel, cam) = load_afterlight_view(&run, 0.)?;
    engine.render_config.enable_taa = false;

    // No TAA, glossy filter or stochastic direct lighting. Keep GI enabled
    // and compare repeated cuts to a continuous camera on the same renderer.
    let mut measure = |cut: bool| -> Result<f64> {
        let mut history = [0u64; 2];
        let mut previous = Vec::<u8>::new();
        let mut delta = 0u64;
        for frame in 0..32 {
            let out = engine.step_frame(
                cam.clone(),
                if cut || frame == 0 {
                    FrameInput::WARMUP.with_camera_cut()
                } else {
                    FrameInput::WARMUP
                },
                frame >= 16,
                None,
                cel.phase,
            )?;
            if let Some(pixels) = out.rgba8 {
                let [fresh, reused, ..] = out.metrics.gpu_stream.gather_history;
                history[0] += u64::from(fresh);
                history[1] += u64::from(reused);
                delta += pixels
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(previous.as_chunks::<4>().0)
                    .map(|(a, b)| (0..3).map(|c| u64::from(a[c].abs_diff(b[c]))).sum::<u64>())
                    .sum::<u64>();
                previous = pixels;
            }
        }
        let [fresh, reused] = history;
        assert!(fresh > 0);
        if cut {
            assert_eq!(reused, 0);
        } else {
            assert!(reused * 2 > fresh);
        }
        assert_eq!(previous.len(), (run.size[0] * run.size[1] * 4) as usize);
        Ok(delta as f64 / (15. * 3. * f64::from(run.size[0] * run.size[1])))
    };
    let reset = measure(true)?;
    let continuous = measure(false)?;
    let repeat = measure(true)?;
    let restored = measure(false)?;
    println!(
        "Mean absolute RGB delta (8-bit) cuts {reset:.4}/{repeat:.4}, continuous {continuous:.4}/{restored:.4}"
    );
    assert!(continuous.max(restored) < reset.min(repeat));
    Ok(())
}

fn solid_texture(value: u8, size: u32) -> engine_assets::TextureAsset {
    engine_assets::TextureAsset::new(
        "swap",
        size,
        size,
        true,
        [value, value, value, 255].repeat((size * size) as usize),
    )
}

fn glow_params(color: [f32; 3]) -> engine_assets::MaterialParameters {
    engine_assets::MaterialParameters {
        emissive: Some(color),
        ..Default::default()
    }
}

fn capture_center_rgb(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    size: [u32; 2],
) -> Result<(engine_render_core::GpuStreamStats, [u8; 3])> {
    let out = step_warmup(e, cam, phase, 5)?;
    let rgba = out.rgba8.unwrap();
    let center = (size[0] * (size[1] / 2) + size[0] / 2) as usize * 4;
    Ok((
        out.metrics.gpu_stream,
        [rgba[center], rgba[center + 1], rgba[center + 2]],
    ))
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn render_ecs_swaps_shared_surfaces_and_cluster_policy_in_flight() -> Result<()> {
    use engine_assets::{MaterialAsset, TextureBinding, TextureSet, primitives};
    use engine_world::{
        ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, MaterialInstanceComponent,
        ShadowComponent, TextureOverrideComponent,
    };
    let run = packages::StudioRun {
        validation: engine_runtime::ResourceValidation::capture(),
        size: [480, 270],
        ..Default::default()
    };
    let (mut engine, _, cel, cam) = load_afterlight_view(&run, 0.)?;
    engine.render_config.enable_taa = false;
    let capture = |e: &mut EngineRuntime| capture_center_rgb(e, &cam, cel.phase, run.size);
    capture(&mut engine)?;
    engine.render_config.page_budgets.geometry_idle_frames = 3;
    let (before, _) = capture(&mut engine)?;
    let assets = engine.assets.clone();
    let mesh = assets.insert_named("swap_test/sphere", primitives::uv_sphere(32, 16));
    let base = assets.insert_named(
        "swap_test/base",
        MaterialAsset {
            base_color: [0.02, 0.02, 0.02, 1.],
            ..Default::default()
        },
    );
    let param = assets.insert_named("swap_test/glow", glow_params([8., 0., 0.]));
    let tex = assets.insert_named("swap_test/texture", solid_texture(255, 4));
    let set = assets.insert_named(
        "swap_test/set",
        TextureSet {
            albedo: TextureBinding::Bind(tex),
            ..Default::default()
        },
    );
    let id = engine.world.spawn(EntitySpawnDesc {
        world_position: cam.world_pos + (cam.target - cam.world_pos).normalize() * 3.,
        mesh: mesh.id,
        material: base.id,
        ..Default::default()
    })?;
    engine.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: true },
            MaterialInstanceComponent(param.id),
            TextureOverrideComponent(set.id),
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    );
    let (red, first) = capture(&mut engine)?;
    assert_eq!(red.pooled_materials, before.pooled_materials + 1);
    assert_eq!(
        red.virtual_textures_registered,
        before.virtual_textures_registered + 1
    );
    assets.insert_with_id(param.id, glow_params([0., 0., 8.]));
    assets.insert_with_id(tex.id, solid_texture(180, 256));
    engine
        .world
        .component_mut::<ClusterGeometryComponent>(id)
        .unwrap()
        .mode = GeometryMode::ClusterLod;
    let (blue, second) = capture(&mut engine)?;
    println!(
        "Shared material center {first:?} -> {second:?} | bindings {} -> {} | DAG {} -> {}",
        red.pooled_materials,
        blue.pooled_materials,
        red.dag_instances_active,
        blue.dag_instances_active
    );
    assert!(first[0] > first[2] && second[2] > second[0]);
    assert_eq!(blue.pooled_materials, red.pooled_materials);
    assert_eq!(
        blue.virtual_textures_registered,
        red.virtual_textures_registered
    );
    if blue.mesh_shader_active {
        assert_eq!(blue.dag_instances_active, red.dag_instances_active + 1);
    }
    assets.insert_with_id(mesh.id, primitives::unit_cube());
    let (cube, _) = capture(&mut engine)?;
    assert_eq!(cube.dag_instances_active, red.dag_instances_active);
    assert_eq!(cube.pooled_meshes, before.pooled_meshes + 1);
    for i in 0..24 {
        let variant = assets.insert_named(&format!("swap_test/{i}"), glow_params([0., 6., 0.]));
        engine
            .world
            .insert_component(id, MaterialInstanceComponent(variant.id));
        assets.insert_with_id(tex.id, solid_texture(i + 10, 4));
        engine.step_frame(cam.clone(), FrameInput::WARMUP, false, None, cel.phase)?;
    }
    let (green, third) = capture(&mut engine)?;
    assert_eq!(green.pooled_materials, red.pooled_materials);
    assert_eq!(
        green.virtual_textures_registered,
        red.virtual_textures_registered
    );
    assert!(third[1] > third[0] && third[1] > third[2]);
    engine.world.despawn(id);
    let (after, _) = capture(&mut engine)?;
    assert_eq!(before.pooled_materials, after.pooled_materials);
    assert_eq!(before.pooled_meshes, after.pooled_meshes);
    assert_eq!(
        before.geom_root_pages_resident,
        after.geom_root_pages_resident
    );
    assert_eq!(
        before.virtual_textures_registered,
        after.virtual_textures_registered
    );
    engine.flush_gpu()?;
    drop(engine);
    assert!(run.validation.stats().checked_references > 0);
    run.validation.finish()
}
