use super::*;
use engine_runtime::{ExtractContext, HudFrame, UiCommand, WorldExtractor, telemetry};
use std::sync::Arc;

/// Share the list across frames, forcing diagnostic overlays to respect the producer's copy.
struct Overlay(Arc<HudFrame>);

impl WorldExtractor for Overlay {
    fn name(&self) -> &'static str {
        "DisplayProbe"
    }
    fn extract(&mut self, _: &mut engine_world::World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        ctx.extensions.insert_arc(Arc::clone(&self.0));
        Ok(())
    }
}

#[test]
#[ignore = "requires Vulkan"]
fn post_hud_composes_shared_art_and_diagnostics_after_debug() -> Result<()> {
    let size = [321, 185];
    let (mut engine, cam, phase, validation) = fixture_sized(
        RenderOptions {
            shadow: ShadowMode::Off,
            rays: engine_render_core::SecondaryRays::Screen,
            indirect: IndirectMode::Ibl,
            ..Default::default()
        },
        12.,
        size,
    )?;
    engine.render_config.capture_graph = true;
    engine.render_config.debug_view = telemetry::DebugViewId::NORMALS;
    let capture = |engine: &mut EngineRuntime| {
        engine.step_frame(cam.clone(), FrameInput::WARMUP, true, None, phase)
    };
    let initial = capture(&mut engine)?;
    assert!(!initial.metrics.rdg.gantt.is_empty());
    let no_overlay = &initial.metrics.rdg.graph.as_ref().unwrap().gpu.nodes;
    assert!(no_overlay.iter().all(|pass| pass.name != "HudComposite"));

    let (ui, mut bus) = telemetry::create_ui_bridge();
    let toggle = |engine: &mut EngineRuntime, bus: &mut _, visible| -> Result<()> {
        ui.cmd_tx.send(UiCommand::new(telemetry::commands::SetHud {
            visible: Some(visible),
            ecs: Some(true),
            streaming: Some(true),
            ..Default::default()
        }))?;
        assert!(engine.drain_ui_commands(bus));
        Ok(())
    };
    toggle(&mut engine, &mut bus, true)?;
    let diagnostics = capture(&mut engine)?;
    let pixels = readback_pixels(&diagnostics, size);
    let pixel = |rgba: &[u8], x: u32, y: u32| -> [u8; 4] {
        let start = ((y * size[0] + x) * 4u32) as usize;
        rgba[start..start + 4].try_into().unwrap()
    };
    assert_ne!(
        pixel(pixels, 2u32, 2u32),
        pixel(readback_pixels(&initial, size), 2, 2)
    );

    let mut art = HudFrame::default();
    art.rect([286, 158], [80, 60], [255, 0, 0, 255]);
    art.rect([300, 166], [21, 19], [0, 0, 255, 128]);
    art.text([288, 160], "A", 2, [0, 255, 0, 255]);
    let art = Arc::new(art);
    engine.add_extractor(Overlay(art.clone()));
    for visible in [true, false, true] {
        toggle(&mut engine, &mut bus, visible)?;
        let out = capture(&mut engine)?;
        let graph = &out.metrics.rdg.graph.as_ref().unwrap().gpu.nodes;
        let order = |name: &str| {
            graph
                .iter()
                .position(|n| n.name == name && !n.skipped)
                .unwrap()
        };
        assert!(order("DebugViewPass") < order("HudComposite"));
        let rgba = readback_pixels(&out, size);
        assert_eq!(pixel(rgba, 286, 158), [255, 0, 0, 255]);
        assert_eq!(pixel(rgba, 320, 184), [127, 0, 128, 255]);
        assert_eq!(pixel(rgba, 288, 160), [255, 0, 0, 255]);
        assert_eq!(pixel(rgba, 291, 161), [0, 255, 0, 255]);
        assert_eq!(pixel(rgba, 297, 173), [0, 255, 0, 255]); // glyph bit 34
        assert_eq!(pixel(rgba, 2, 2) == pixel(pixels, 2, 2), visible);
        assert_eq!(art.primitives().len(), 3);
    }
    finish_fixture(engine, validation)
}
