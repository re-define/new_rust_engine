//! Controlled optical tests use real Vulkan passes, not scene-specific switches.
use super::*;
use engine_assets::{MaterialAsset, primitives};
use engine_render_core::{
    CameraSnapshot, IndirectMode, ParticleMode, PcgMode, RenderOptions, ShadowMode, SurfaceMode,
};
use engine_runtime::{EngineConfig, EngineRuntime, ResourceValidation, scene::CelestialFrame};
use engine_world::{
    ClusterGeometryComponent, EntitySpawnDesc, GeometryMode, LightComponent, ShadowComponent,
};
use glam::{DVec3, Vec3};

const SIZE: [u32; 2] = [320, 180];

fn afterlight_celestial(hour: f32) -> CelestialFrame {
    let (s, c) = ((hour - 6.) * std::f32::consts::TAU / 24.).sin_cos();
    let sun = Vec3::new(c, s * 0.82, s * 0.55 - c * 0.28).normalize();
    let day = sun.y > 0.;
    let twilight = (sun.y * 3. + 0.45).clamp(0., 1.);
    let exposure_ev = -0.70 + 0.5 * twilight * twilight * (3. - 2. * twilight);
    CelestialFrame {
        hour,
        phase: if day { "Day" } else { "Night market" },
        true_sun_dir: sun,
        true_moon_dir: -sun,
        exposure_ev,
        wind_strength: 0.48,
    }
}

/// Apply Afterlight's sky atmosphere and directional sun/moon key without loading its 374 chunks.
pub(super) fn install_afterlight_sky(
    engine: &mut EngineRuntime,
    hour: f32,
) -> Result<CelestialFrame> {
    let atmo = &mut engine.render_config.atmosphere;
    atmo.aerial_and_airglow = [0.26, 0.42, 0.83, 0.49];
    atmo.atmosphere_globals = [0.018, 0.0, 0.0, 0.0];
    atmo.horizon_haze = [241., 465., 224., 0.048];
    atmo.cloud_layer = [870., 290., 0.47, 1.65];
    atmo.cloud_wind = [5.8, -1.6, 5800., 0.95];

    let cel = afterlight_celestial(hour);
    let h = cel.true_sun_dir.y;
    let (key, color, peak) = if h >= 0. {
        (cel.true_sun_dir, [1., 0.74, 0.55], 2.7)
    } else {
        (cel.true_moon_dir, [0.41, 0.62, 1.], 0.46)
    };
    let elev = h.abs();
    let horizon = (elev / 0.08).clamp(0., 1.);
    let fade = horizon * horizon * (3. - 2. * horizon);
    let power = peak * elev.max(0.08).sqrt() * fade;
    engine.world.spawn(EntitySpawnDesc {
        name: "Celestial key".into(),
        tags: engine_core::EntityTags::PERSISTENT | engine_core::EntityTags::LIGHT,
        rotation: LightComponent::aiming_rotation(-key),
        light: Some(LightComponent::directional(color, power, 0.42, 0.).with_casts_shadows(true)),
        ..Default::default()
    })?;
    Ok(cel)
}

pub(super) fn optics_camera(size: [u32; 2], cel: &CelestialFrame) -> CameraSnapshot {
    let center = DVec3::new(0., 340., 0.);
    CameraSnapshot {
        world_pos: center,
        target: center + DVec3::Z,
        fov_y_rad: 60_f32.to_radians(),
        near: 0.065,
        aspect: (size[0].max(1) as f32 / size[1].max(1) as f32).clamp(0.25, 4.),
        width: size[0],
        height: size[1],
        hour_of_day: cel.hour,
        sun_toward_sky: cel.true_sun_dir,
        moon_toward_sky: cel.true_moon_dir,
        wind_strength: cel.wind_strength,
        exposure_ev: cel.exposure_ev,
        jitter_ndc: [0.; 2],
    }
}

type Fixture = (
    EngineRuntime,
    CameraSnapshot,
    &'static str,
    ResourceValidation,
);

/// Capture must outlive every device owner. Submission checks alone cannot
/// detect resources leaked or released out of order during teardown.
fn finish_fixture(mut engine: EngineRuntime, validation: ResourceValidation) -> Result<()> {
    engine.flush_gpu()?;
    drop(engine);
    let stats = validation.stats();
    assert!(stats.submissions > 0, "no validated submissions: {stats:?}");
    validation.finish()
}

fn fixture(options: RenderOptions) -> Result<Fixture> {
    fixture_at(options, 20.65)
}

fn fixture_at(options: RenderOptions, hour: f32) -> Result<Fixture> {
    fixture_sized(options, hour, SIZE)
}

fn fixture_sized(options: RenderOptions, hour: f32, size: [u32; 2]) -> Result<Fixture> {
    let render = RenderOptions {
        particles: ParticleMode::Off,
        pcg: PcgMode::Off,
        ..options
    };
    let validation = ResourceValidation::capture();
    let mut engine = EngineRuntime::new(
        EngineConfig {
            validation: validation.clone(),
            width: size[0],
            height: size[1],
            render,
            ..Default::default()
        },
        None,
    )?;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    let cel = install_afterlight_sky(&mut engine, hour)?;
    let cam = optics_camera(size, &cel);
    Ok((engine, cam, cel.phase, validation))
}

/// Full Afterlight fixture retained only for RDG graph checks that observe real city passes.
fn fixture_afterlight_sized(options: RenderOptions, hour: f32, size: [u32; 2]) -> Result<Fixture> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        hour: Some(hour),
        validation: ResourceValidation::capture(),
        size,
        render: RenderOptions {
            particles: ParticleMode::Off,
            ..options
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_offscreen(&scene)?;
    // Scene installation supplies its own weather, particles and scatter. These
    // controlled measurements must start with the exact options under test.
    engine.render_config.options = run.render;
    engine.synchronous_streaming = true;
    engine.studio.use_scene_camera = true;
    engine.render_config.enable_taa = false;
    let cel = clock.publish_daylight(
        &mut engine.sim.world,
        engine.studio.hour_override,
        false,
        FrameInput::WARMUP,
    );
    let center = DVec3::new(0., 340., 0.);
    let cam = make_camera(
        scene.camera(),
        (center, center + DVec3::Z),
        size,
        size,
        &cel,
        [0.; 2],
    );
    Ok((engine, cam, cel.phase, run.validation))
}

fn clear_phase(
    e: &mut EngineRuntime,
    ids: &mut Vec<engine_core::EntityId>,
    cam: &CameraSnapshot,
    phase: &str,
    options: RenderOptions,
) -> Result<()> {
    despawn_all(&mut e.world, ids);
    e.render_config.options = RenderOptions {
        particles: ParticleMode::Off,
        pcg: PcgMode::Off,
        ..options
    };
    e.render_config.enable_taa = false;
    e.render_config.capture_visibility = false;
    e.render_config.capture_graph = false;
    e.render_config.geometry = Default::default();
    e.render_config.debug_view = engine_runtime::telemetry::DebugViewId::LIT;
    e.step_frame(
        cam.clone(),
        FrameInput::WARMUP.with_camera_cut(),
        false,
        None,
        phase,
    )?;
    Ok(())
}

mod daylight;
mod filtering;
mod gi;
mod hud;
mod lights;
mod market;
mod materials;
mod ray_fixture;
mod reconstruction;
mod reflections;
mod rvt;
mod seasons;

fn image(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    frames: usize,
) -> Result<Vec<u8>> {
    Ok(step_warmup(e, cam, phase, frames)?.rgba8.unwrap())
}

fn center_pixels(radius: u32) -> impl Iterator<Item = usize> {
    (SIZE[1] / 2 - radius..SIZE[1] / 2 + radius).flat_map(move |y| {
        (SIZE[0] / 2 - radius..SIZE[0] / 2 + radius).map(move |x| ((x + y * SIZE[0]) * 4) as usize)
    })
}

fn center_mean(frame: &[u8], radius: u32) -> [f32; 3] {
    let mut result = [0.; 3];
    for i in center_pixels(radius) {
        for (c, sum) in result.iter_mut().enumerate() {
            *sum += f32::from(frame[i + c]);
        }
    }
    result.map(|v| v / (4 * radius * radius) as f32)
}

fn capture(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    phase: &str,
    frames: usize,
) -> Result<[f32; 3]> {
    Ok(center_mean(&image(e, cam, phase, frames)?, 20))
}

fn spawn_traditional(
    e: &mut EngineRuntime,
    desc: EntitySpawnDesc,
    cast_shadow: bool,
) -> Result<engine_core::EntityId> {
    let id = e.world.spawn(desc)?;
    assert!(e.world.insert_bundle(
        id,
        (
            ShadowComponent { cast: cast_shadow },
            ClusterGeometryComponent {
                mode: GeometryMode::Traditional,
                ..Default::default()
            },
        ),
    ));
    Ok(id)
}

fn panel(
    e: &mut EngineRuntime,
    cam: &CameraSnapshot,
    material: engine_core::AssetId,
    z: f64,
    width: f32,
) -> Result<engine_core::EntityId> {
    let mesh = e
        .assets
        .insert_named("optics/panel", primitives::unit_cube());
    spawn_traditional(
        e,
        EntitySpawnDesc {
            world_position: cam.world_pos + DVec3::Z * z,
            mesh: mesh.id,
            material,
            scale: Vec3::new(width, width, 0.12),
            bounds_radius: width,
            ..Default::default()
        },
        false,
    )
}

fn spawn_light(
    e: &mut EngineRuntime,
    world_position: DVec3,
    light: engine_world::LightComponent,
) -> Result<engine_core::EntityId> {
    e.world.spawn(EntitySpawnDesc {
        tags: engine_core::EntityTags::PERSISTENT | engine_core::EntityTags::LIGHT,
        world_position,
        light: Some(light),
        ..Default::default()
    })
}

#[test]
#[ignore = "requires Vulkan NV clusters"]
fn optics_material_exposure_transmission_and_filtering() -> Result<()> {
    use engine_render_core::{CameraExposure::Fixed, SecondaryRays};
    let (mut e, cam, phase, validation) = fixture(RenderOptions {
        shadow: ShadowMode::Off,
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        ..Default::default()
    })?;
    let mut ids = Vec::new();

    // Phase 1 (cold auto-exposure): display exposure is applied once and metering restarts after manual.
    ids.extend(materials::check_exposure_modes(&mut e, &cam, phase)?);

    // Phase 2: material program matches baked value and respects visibility slice.
    let vsm_ibl = RenderOptions {
        indirect: IndirectMode::Ibl,
        reflections: SurfaceMode::Off,
        shadow: ShadowMode::Vsm,
        ..Default::default()
    };
    clear_phase(&mut e, &mut ids, &cam, phase, vsm_ibl)?;
    ids.extend(materials::check_material_program_slice(
        &mut e, &cam, phase,
    )?);

    // Phase 3: transmission separates sheets, closed solids and occluded backgrounds.
    clear_phase(
        &mut e,
        &mut ids,
        &cam,
        phase,
        RenderOptions {
            exposure: Fixed { gain_ev: 0. },
            shadow: ShadowMode::Off,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            rays: SecondaryRays::Mega,
            ..Default::default()
        },
    )?;
    ids.extend(materials::check_transmission_layers(&mut e, &cam, phase)?);

    // Phase 4: unresolved cutout retains area for direct and paged images.
    clear_phase(&mut e, &mut ids, &cam, phase, vsm_ibl)?;
    ids.extend(filtering::check_unresolved_cutout(&mut e, &cam, phase)?);

    // Phase 5: hot material edits match interpreted pixels and release the program.
    clear_phase(&mut e, &mut ids, &cam, phase, vsm_ibl)?;
    ids.extend(filtering::check_hot_material_edits(&mut e, &cam, phase)?);
    despawn_all(&mut e.world, &mut ids);
    finish_fixture(e, validation)
}

#[test]
#[ignore = "requires Vulkan"]
fn cloud_extinction_and_rvt_snow_footprint_recovery() -> Result<()> {
    use engine_render_core::{CameraExposure, CloudMode, SecondaryRays};
    let (mut e, base_cam, phase, validation) = fixture_at(
        RenderOptions {
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            shadow: ShadowMode::Off,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            transmission: SurfaceMode::Off,
            rays: SecondaryRays::Screen,
            clouds: CloudMode::Clear,
            ..Default::default()
        },
        12.,
    )?;
    let mut cam = base_cam.clone();
    let normal = cam.sun_toward_sky.normalize();
    let matte = e.assets.insert_named(
        "sky/matte",
        MaterialAsset {
            base_color: [0.65, 0.65, 0.65, 1.],
            roughness: 1.,
            metallic: 0.,
            ..Default::default()
        },
    );
    cam.target = cam.world_pos - normal.as_dvec3();
    let id = panel(&mut e, &cam, matte.id, 3., 12.)?;
    e.world.set_world_transform(
        id,
        cam.world_pos - normal.as_dvec3() * 3.,
        glam::Quat::from_rotation_arc(-Vec3::Z, normal),
        None,
    );
    let clear = capture(&mut e, &cam, phase, 6)?;
    e.render_config.options.clouds = CloudMode::Overcast;
    let dark = capture(&mut e, &cam, phase, 5)?;
    e.render_config.options.clouds = CloudMode::Clear;
    let recovered = capture(&mut e, &cam, phase, 5)?;
    cam.target = cam.world_pos + normal.as_dvec3();
    // Use a narrower lens so the emitter occupies measurable screen area.
    cam.fov_y_rad = 0.18;
    e.render_config.options.exposure = CameraExposure::Fixed { gain_ev: -11. };
    let sun = capture(&mut e, &cam, phase, 4)?;
    e.render_config.options.clouds = CloudMode::Overcast;
    let behind = capture(&mut e, &cam, phase, 4)?;
    println!(
        "Noon matte {clear:?}, overcast {dark:?}, clear again {recovered:?}. Disk {sun:?} behind clouds {behind:?}"
    );
    assert!(clear[0] > dark[0] + 35.);
    assert!((0..3).all(|i| (clear[i] - recovered[i]).abs() <= 1.));
    assert!(sun[0] > behind[0] + 5.);

    // Phase 2: RVT grading, dynamic snow coat without rebaking, and local footprint.
    let mut ids = vec![id];
    clear_phase(
        &mut e,
        &mut ids,
        &base_cam,
        phase,
        RenderOptions {
            shadow: ShadowMode::Off,
            rays: SecondaryRays::Screen,
            indirect: IndirectMode::Ibl,
            reflections: SurfaceMode::Off,
            ..Default::default()
        },
    )?;
    rvt::check_snow_and_footprint(&mut e, &base_cam, phase)?;
    finish_fixture(e, validation)
}
