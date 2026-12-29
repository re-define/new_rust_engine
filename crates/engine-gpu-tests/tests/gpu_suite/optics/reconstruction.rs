//! Real graph submission, including cold start, reset and error recovery.
use super::*;
use engine_render_core::{
    CameraExposure,
    reconstruction::{
        ReconstructionFactory, ReconstructionFrame, ReconstructionMode as Mode,
        ReconstructionProvider, ReconstructionQuality as Quality, ReconstructionRequest,
    },
};
use engine_rhi_vulkan::{CommandBufferHandle, ExtensionRequest};

const DISPLAY: [u32; 2] = [483, 271];

fn view(
    factory: ReconstructionFactory,
    request: ReconstructionRequest,
) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    view_with(factory, request, |cfg| EngineRuntime::new(cfg, None))
}

fn view_with(
    factory: ReconstructionFactory,
    request: ReconstructionRequest,
    create: impl FnOnce(engine_runtime::EngineConfig) -> Result<EngineRuntime>,
) -> Result<(EngineRuntime, CameraSnapshot, &'static str)> {
    let scene = packages::afterlight()?;
    let run = packages::StudioRun {
        hour: Some(20.65),
        validation: engine_runtime::ResourceValidation::capture(),
        size: DISPLAY,
        render: RenderOptions {
            reconstruction: request,
            exposure: CameraExposure::Fixed { gain_ev: 0. },
            ..Default::default()
        },
        ..Default::default()
    };
    let (mut engine, mut clock) = run.load_with(&scene, factory, create)?;
    engine.synchronous_streaming = true;
    engine.render_config.capture_graph = true;
    let cel = clock.publish_daylight(&mut engine.world, run.hour, false, FrameInput::WARMUP);
    let center = DVec3::new(0., 340., 0.);
    let mut cam = make_camera(
        scene.camera(),
        (center, center + DVec3::Z),
        DISPLAY,
        DISPLAY,
        &cel,
        [0.; 2],
    );
    for (name, x, emissive) in [
        ("red", 0., [0.65, 0.025, 0.025]),
        ("blue", 48., [0.025, 0.025, 0.65]),
    ] {
        let color = engine.assets.insert_named(
            name,
            MaterialAsset {
                shading: engine_assets::ShadingModel::EMITTER,
                emissive,
                base_color: [0., 0., 0., 1.],
                ..Default::default()
            },
        );
        cam.world_pos.x = x;
        panel(&mut engine, &cam, color.id, 2., 24.)?;
    }
    cam.world_pos = center;
    Ok((engine, cam, cel.phase))
}

fn tonemap_reads_sky_guide(nodes: &[engine_core::system_graph::GraphNode]) -> bool {
    let tone = nodes
        .iter()
        .find(|p| !p.skipped && p.name == "CasBloomAcesTonemapPass")
        .expect("missing tonemap pass");
    tone.reads.iter().any(|s| s.starts_with("gbuf_normal [I"))
}

/// Make every corner cross a color cut. This catches stale borders, a stale
/// provider output, and a history that was not reset.
fn check_frames(
    e: &mut EngineRuntime,
    mut cam: CameraSnapshot,
    phase: &str,
    passes: [&str; 2],
) -> Result<()> {
    let [w, h] = DISPLAY;
    for frame in 0..8 {
        let cut = frame == 0 || frame == 4;
        let blue = frame >= 4;
        cam.world_pos.x = if blue { 48. } else { 0. } + f64::from(frame % 4) * 0.06;
        cam.target = cam.world_pos + DVec3::Z;
        cam.jitter_ndc = jitter(frame, w, h);
        let dt = if cut {
            FrameInput::WARMUP.with_camera_cut()
        } else {
            FrameInput::WARMUP
        };
        let result = e.step_frame(cam.clone(), dt, true, None, phase)?;
        let graph = result.metrics.rdg.graph.as_ref().unwrap();
        assert!(!tonemap_reads_sky_guide(&graph.gpu.nodes));
        let ran = |name: &str| graph.gpu.nodes.iter().any(|p| p.name == name && !p.skipped);
        let pass = passes[usize::from(frame > 0)];
        assert!(ran(pass), "frame {frame}, missing {pass}");
        let provider = !matches!(pass, "SpatialResolve" | "TaaResolvePass");
        assert_eq!(ran("ReconstructionGuides"), provider);
        assert_eq!(ran("TaaResolvePass"), pass == "TaaResolvePass");
        let rr = provider && e.reconstruction.request.mode == Mode::RayReconstruction;
        assert_eq!(ran("TemporalDirect"), !rr);
        assert!(ran("Gi12Filter1") && ran("Gi12Filter2") && ran("Gi12Filter3"));
        let pixels = result.rgba8.unwrap();
        assert_eq!(pixels.len(), (w * h * 4) as usize);
        for (x, y) in [
            (0, 0),
            (w - 1, 0),
            (w / 2, h / 2),
            (0, h - 1),
            (w - 1, h - 1),
        ] {
            let i = ((x + y * w) * 4) as usize;
            let rgb = &pixels[i..i + 3];
            let (high, low) = if blue { (2, 0) } else { (0, 2) };
            assert!(
                rgb[high] > 155 && rgb[low] < 125 && rgb[1] < 125,
                "{pass} frame {frame} ({x},{y}) {rgb:?}"
            );
        }
    }
    Ok(())
}

struct Failing;
impl ExtensionRequest for Failing {}
impl ReconstructionProvider for Failing {
    fn name(&self) -> &'static str {
        "FailOnRecord"
    }
    fn initialize(
        &mut self,
        _device: engine_render_core::reconstruction::NativeDeviceHandle,
        output: [u32; 2],
    ) -> Result<[u32; 2]> {
        Ok(output.map(|n| n.div_ceil(2)))
    }
    unsafe fn record(&self, _cmd: CommandBufferHandle, f: &ReconstructionFrame) -> Result<()> {
        assert!(f.reset && f.guides.is_some());
        assert_eq!([f.color.extent.width, f.color.extent.height], [242, 136]);
        assert_eq!([f.output.extent.width, f.output.extent.height], DISPLAY);
        anyhow::bail!("simulated provider failure")
    }
}

// The penumbra tint blacks out geometry only. Provider output can carry arbitrary alpha.
fn check_reconstructed_sky_edge(
    e: &mut EngineRuntime,
    mut cam: CameraSnapshot,
    phase: &str,
) -> Result<()> {
    use engine_render_api::GpuStylizedParams;
    let material = e.assets.insert_named(
        "spatial-edge",
        MaterialAsset {
            shading: engine_assets::ShadingModel::EMITTER,
            emissive: [0.65; 3],
            ..Default::default()
        },
    );
    let eye = DVec3::new(0., 1000., 0.);
    for axis in [DVec3::X, DVec3::Y] {
        cam.world_pos = eye + 12. * axis;
        panel(e, &cam, material.id, 2., 24.)?;
    }
    cam.world_pos = eye;
    cam.target = eye + DVec3::Z;
    let fallback = e.reconstruction.failed();
    let sky = if fallback { 0. } else { 0.65 };
    e.world.insert_resource(GpuStylizedParams {
        penumbra_params: [2.8, 0.5, 2., 0.5],
        penumbra_color_range: [0., 0., 0., 1.],
        shadow_tint_sky: [1.; 4],
        sky_horizon_haze: [sky, sky, sky, 0.],
        sky_zenith_cloud: [sky, sky, sky, 0.],
        ..bytemuck::Zeroable::zeroed()
    });
    let native = !fallback && e.reconstruction.name().is_none();
    let out = e.step_frame(
        cam.clone(),
        FrameInput::WARMUP.with_camera_cut(),
        true,
        None,
        phase,
    )?;
    let graph = out.metrics.rdg.graph.as_ref().unwrap();
    assert_eq!(tonemap_reads_sky_guide(&graph.gpu.nodes), !native);
    let pixels = out.rgba8.unwrap();
    let [w, h] = DISPLAY;
    let center = (w / 2 + (h / 2) * w) as usize;
    if fallback {
        // Three of four center taps see a panel, so RGB is bright even though
        // the nearest texel is sky. The adjacent panel and sky must stay dark.
        let samples = [center - 1, center, center + 1 + w as usize].map(|i| pixels[i * 4]);
        let [panel, edge, sky] = samples;
        assert!(panel < 70 && edge > 150 && sky < 70, "{samples:?}");
    } else {
        // Equal radiance on both sides removes dependence on the provider's edge filter.
        let offset = 16 * (w as usize + 1);
        let [panel, sky] = [center - offset, center + offset].map(|i| pixels[i * 4]);
        assert!(panel < 70 && sky > 150, "{panel} / {sky}");
    }
    if native {
        check_native_tint(e, cam, phase, center + 16 * w as usize)?;
    }
    Ok(())
}

// The odd-width image puts a vertical material edge through a display
// pixel center. Reapplying a jittered material after resolve switches that
// pixel between fully tinted and untinted on every other frame.
fn check_native_tint(
    e: &mut EngineRuntime,
    mut cam: CameraSnapshot,
    phase: &str,
    edge: usize,
) -> Result<()> {
    let [w, h] = DISPLAY;
    let mut frames = Vec::with_capacity(16);
    for frame in 0..48 {
        cam.jitter_ndc = jitter(frame, w, h);
        let out = e.step_frame(cam.clone(), FrameInput::WARMUP, frame >= 32, None, phase)?;
        if frame >= 32 {
            let pixels = out.rgba8.unwrap();
            let [left, right] = [edge - 4, edge + 4].map(|i| pixels[i * 4]);
            assert!(
                left < 70 && right > 150,
                "lost material contrast: {left} / {right}"
            );
            frames.push(pixels);
        }
    }
    let (peak, integrated) = oscillation(&frames, edge);
    println!("Native penumbra edge: peak {peak:.2}, resolved {integrated:.1}");
    assert!(peak <= 22. && (70.0..190.0).contains(&integrated));
    Ok(())
}

#[test]
#[ignore = "requires Vulkan and Afterlight assets"]
fn startup_and_evaluation_failure_leave_a_complete_native_frame() -> Result<()> {
    let request = ReconstructionRequest {
        mode: Mode::RayReconstruction,
        quality: Quality::Performance,
    };
    {
        let (mut engine, cam, phase) = view(|_| anyhow::bail!("unsupported device"), request)?;
        assert!(engine.reconstruction.name().is_none());
        assert_eq!(engine.reconstruction.jitter_phases(), 8);
        assert_eq!(engine.reconstruction.input, DISPLAY);
        check_frames(&mut engine, cam.clone(), phase, ["TaaResolvePass"; 2])?;
        check_reconstructed_sky_edge(&mut engine, cam, phase)?;
    }
    let (mut engine, cam, phase) = view(|_| Ok(Box::new(Failing)), request)?;
    assert_eq!(engine.reconstruction.input, [242, 136]);
    let mut fixed = cam.clone();
    engine.reconstruction.prepare_camera(&mut fixed, 1);
    assert_eq!(fixed.jitter_ndc, [0.; 2]);
    assert_eq!([fixed.width, fixed.height], [242, 136]);
    check_frames(
        &mut engine,
        cam.clone(),
        phase,
        ["FailOnRecord", "SpatialResolve"],
    )?;
    assert!(engine.reconstruction.failed());
    check_reconstructed_sky_edge(&mut engine, cam, phase)?;
    assert_eq!(engine.reconstruction.jitter_phases(), 0);
    fixed.jitter_ndc = [0.02, -0.03];
    engine.reconstruction.prepare_camera(&mut fixed, 2);
    assert_eq!(fixed.jitter_ndc, [0.; 2]);
    assert_eq!(engine.reconstruction.evaluations(), 0);
    Ok(())
}

#[cfg(feature = "dlss")]
#[test]
#[ignore = "requires RTX, NGX SDK and DLLs, Vulkan and Afterlight assets"]
fn ngx_evaluates_both_resolutions_and_resets_on_camera_cuts() -> Result<()> {
    for (mode, quality, name) in [
        (Mode::SuperResolution, Quality::Native, "Dlaa"),
        (
            Mode::SuperResolution,
            Quality::Quality,
            "DlssSuperResolution",
        ),
        (
            Mode::RayReconstruction,
            Quality::Native,
            "DlssRayReconstruction",
        ),
        (
            Mode::RayReconstruction,
            Quality::Quality,
            "DlssRayReconstruction",
        ),
    ] {
        let (mut engine, cam, phase) =
            view(render_ngx::create, ReconstructionRequest { mode, quality })?;
        assert_eq!(engine.reconstruction.name(), Some(name));
        assert_eq!(engine.reconstruction.jitter_phases(), 32);
        assert_eq!(
            engine.reconstruction.input == DISPLAY,
            quality == Quality::Native
        );
        check_frames(&mut engine, cam.clone(), phase, [name; 2])?;
        check_reconstructed_sky_edge(&mut engine, cam, phase)?;
        assert!(!engine.reconstruction.failed());
        assert_eq!(engine.reconstruction.evaluations(), 9);
    }
    Ok(())
}

#[cfg(all(windows, feature = "dlss"))]
mod present;
