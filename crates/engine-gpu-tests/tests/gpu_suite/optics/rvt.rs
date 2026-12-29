use super::*;
use engine_assets::{GpuWorldSurfaceParams, MaterialFlags, ShadingModel};
use engine_render_api::{GpuRvtStamp, RvtConfig, RvtVolumeDesc, RvtWorld};
use engine_runtime::telemetry::DebugViewId;

// One dry slab and one snow receiver share the same atlas and broad roughness decal.
// Its roughness differs from either base material, so missing RVT samples cannot pass.
fn install_slabs(e: &mut EngineRuntime) -> Result<()> {
    let mesh = e.assets.insert_named("rvt/slab", primitives::unit_cube());
    for (name, x, coat) in [
        ("rvt/snow", -4., MaterialFlags::TOP_COAT),
        ("rvt/dry", 4., MaterialFlags::NONE),
    ] {
        let mat = e.assets.insert_named(
            name,
            MaterialAsset {
                shading: ShadingModel::TOON,
                roughness: 0.96,
                flags: MaterialFlags::RVT_WRITER
                    | MaterialFlags::RVT_SAMPLE_SURFACE
                    | MaterialFlags::VERTEX_PALETTE
                    | coat,
                ..Default::default()
            },
        );
        let id = e.world.spawn(EntitySpawnDesc {
            world_position: DVec3::new(x, 339.9, 0.),
            mesh: mesh.id,
            material: mat.id,
            scale: Vec3::new(8., 0.2, 16.),
            bounds_radius: 9.,
            ..Default::default()
        })?;
        e.world.insert_bundle(
            id,
            (
                ShadowComponent { cast: false },
                ClusterGeometryComponent {
                    mode: GeometryMode::Traditional,
                    ..Default::default()
                },
            ),
        );
    }
    Ok(())
}

fn roughness(frame: &[u8]) -> [u8; 2] {
    let [w, h] = SIZE;
    let mut samples = [w / 2 - 36, w / 2 + 36].map(|x| frame[((h / 2 * w + x) * 4) as usize]);
    samples.sort_unstable();
    samples
}

fn slab_chroma(frame: &[u8]) -> [i32; 2] {
    // Red minus green on each side cancels most common exposure drift.
    [0, 72].map(|x| {
        center_pixels(4)
            .map(|p| {
                let i = p + x * 4 - 36 * 4;
                i32::from(frame[i]) - i32::from(frame[i + 1])
            })
            .sum::<i32>()
            / 64
    })
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn snow_changes_without_rebaking_and_local_print_survives_full_cover() -> Result<()> {
    let (mut e, mut cam, phase) = fixture_at(
        RenderOptions {
            shadow: ShadowMode::Off,
            rays: engine_render_core::SecondaryRays::Screen,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
        12.,
    )?;
    cam.world_pos = DVec3::new(0., 348., -1.);
    cam.target = DVec3::new(0., 340., 0.);
    cam.fov_y_rad = 60_f32.to_radians();
    install_slabs(&mut e)?;
    let mut rvt = RvtWorld::new();
    let vol = rvt.register_volume(RvtVolumeDesc {
        config: RvtConfig {
            world_origin_xz: [-8., -8.],
            world_size_m: 16.,
            virtual_resolution: 256,
            physical_tiles_per_row: 3,
            max_bakes_per_frame: 8,
        },
        height_bounds_y: [339., 341.],
        ..Default::default()
    });
    rvt.add_static_stamp(
        vol,
        GpuRvtStamp::color_decal(vol, [0.; 2], [1., 0.], 6., 6., 1., 0.1, [0.3; 3], 0.72),
    );
    e.world.insert_resource(rvt);
    e.world.insert_resource(GpuWorldSurfaceParams {
        coat_tint_rough: [0.88, 0.93, 1., 0.16],
        // An asymmetric matrix turns the neutral decal red. A transpose turns it green.
        palette_r: [0., 1., 0.],
        palette_g: [0.; 3],
        palette_b: [0.; 3],
        ..Default::default()
    });
    let neutral = slab_chroma(&image(&mut e, &cam, phase, 32)?);
    e.world
        .resource_mut::<GpuWorldSurfaceParams>()
        .unwrap()
        .palette_weight = 1.;
    let graded = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
    assert_eq!(
        graded.metrics.gpu_stream.rvt_stats.pages_baked_this_frame,
        0
    );
    let red = slab_chroma(graded.rgba8.as_ref().unwrap());
    let mut shifts = [0, 1].map(|i| red[i] - neutral[i]);
    shifts.sort_unstable();
    assert!(
        shifts[1] > 15 && shifts[0].abs() * 3 < shifts[1],
        "{neutral:?} -> {red:?}"
    );
    e.render_config.debug_view = DebugViewId::ROUGHNESS;
    let dry = roughness(&image(&mut e, &cam, phase, 2)?);
    assert!(dry.iter().all(|v| (178..=190).contains(v)), "{dry:?}");
    let mut prev = dry[0];
    for step in 1..=6 {
        e.world
            .resource_mut::<GpuWorldSurfaceParams>()
            .unwrap()
            .coat_altitude[2] = step as f32 / 6.;
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
        let stats = out.metrics.gpu_stream.rvt_stats;
        assert_eq!(stats.pages_resident, 5);
        assert_eq!(stats.pages_baked_this_frame, 0);
        let [snow, bare] = roughness(out.rgba8.as_ref().unwrap());
        assert!(
            (15..=30).contains(&prev.saturating_sub(snow)),
            "{step}: {prev} -> {snow}"
        );
        assert!(bare.abs_diff(dry[1]) <= 2, "{step}: {bare}");
        prev = snow;
    }
    e.world
        .resource_mut::<RvtWorld>()
        .unwrap()
        .add_dynamic_stamp(
            vol,
            GpuRvtStamp::snow_footprint(vol, [-2., 0.], [1., 0.], 1., 1., 0.25, 0.10, 0.5),
        );
    e.render_config.capture_graph = true;
    let stamped = e.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)?;
    let mut rasterized = 0;
    for node in &stamped.metrics.rdg.graph.as_ref().unwrap().gpu.nodes {
        if !node.skipped && node.name.starts_with("RvtRasterTile") {
            rasterized += 1;
            assert!(
                node.reads
                    .iter()
                    .any(|s| s.starts_with("world_surface_buf [B")),
                "{} omitted the surface parameters used by the coat mask",
                node.name
            );
        }
    }
    assert!(rasterized > 0, "the footprint must dirty a resident page");
    let [print, bare] = roughness(stamped.rgba8.as_ref().unwrap());
    assert!(
        print > prev + 30 && print < bare,
        "{prev} -> {print}, dry {bare}"
    );
    assert!(bare.abs_diff(dry[1]) <= 2);
    Ok(())
}
