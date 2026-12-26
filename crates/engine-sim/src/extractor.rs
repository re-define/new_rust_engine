//! Unified, pluggable World -> RenderSnapshot extraction pipeline (`WorldExtractor`).
//!
//! Replaces hardcoded `remove_resource` / `insert_resource` juggling in `frame.rs` with an
//! extensible ordered extractor registry writing immutable per-frame subsystem packets directly
//! into `SnapshotExtensions` (or updating `RenderConfig`).

use anyhow::Result;
use engine_render_api::{
    CameraSnapshot, GpuAtmosphereParams, GpuStylizedParams, RenderConfig, RvtWorld,
    SnapshotExtensions,
};
use engine_world::World;

/// Per-frame mutable extraction context handed to every registered [`WorldExtractor`].
pub struct ExtractContext<'a> {
    pub dt: f32,
    pub camera: &'a CameraSnapshot,
    pub render_config: &'a mut RenderConfig,
    pub extensions: &'a mut SnapshotExtensions,
}

/// Pluggable game-thread extractor syncing `World` resources into `RenderConfig` and/or
/// publishing immutable typed frame packets into `RenderSnapshot::extensions`.
pub trait WorldExtractor: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> Result<()>;
}

/// Syncs dynamic scene-authored environment resources (`GpuWorldSurfaceParams`,
/// `GpuAtmosphereParams`, `GpuStylizedParams`) onto `RenderConfig` each frame.
#[derive(Default)]
pub struct EnvironmentConfigExtractor;

impl WorldExtractor for EnvironmentConfigExtractor {
    fn name(&self) -> &'static str {
        "EnvironmentConfigExtractor"
    }

    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        if let Some(&ws) = world.resource::<engine_assets::GpuWorldSurfaceParams>() {
            ctx.render_config.world_surface = ws;
        }
        if let Some(&atmo) = world.resource::<GpuAtmosphereParams>() {
            ctx.render_config.atmosphere = atmo;
        }
        if let Some(&styl) = world.resource::<GpuStylizedParams>() {
            ctx.render_config.stylized = styl;
        }
        Ok(())
    }
}

/// Syncs attached emitters & blade ribbons, steps `VfxWorld`, and publishes `VfxFramePacket`
/// directly into `SnapshotExtensions` without round-tripping through `World` resources.
#[derive(Default)]
pub struct VfxExtractor;

impl WorldExtractor for VfxExtractor {
    fn name(&self) -> &'static str {
        "VfxExtractor"
    }

    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        if let Some(mut vfx) = world.remove_resource::<engine_vfx::VfxWorld>() {
            vfx.sync_attached_instances(|entity| {
                let pos = world.world_position(entity)?;
                let rot = world.get_row(entity)?.transform.rot();
                Some((pos, rot))
            });
            vfx.sample_attached_ribbons(|entity| {
                let pos = world.world_position(entity)?;
                let rot = world.get_row(entity)?.transform.rot();
                Some((pos, rot))
            });
            let packet = vfx.tick_and_compile(ctx.dt, ctx.camera.world_pos);
            world.insert_resource(vfx);
            if !packet.dynamic_lights.is_empty() {
                let lights = packet
                    .dynamic_lights
                    .iter()
                    .map(|dl| engine_render_api::DynamicPointLight {
                        position: dl.position,
                        color: dl.color,
                        intensity: dl.intensity,
                        range: dl.range,
                        radius: dl.radius,
                    })
                    .collect();
                ctx.extensions
                    .insert(engine_render_api::DynamicLightPacket(lights));
            }
            ctx.extensions.insert(packet);
        }
        Ok(())
    }
}

/// Drains per-frame Runtime Virtual Texture stamps & dirty regions from `RvtWorld` directly into
/// `SnapshotExtensions` without polluting `World` with transient frame packets.
#[derive(Default)]
pub struct RvtExtractor;

impl WorldExtractor for RvtExtractor {
    fn name(&self) -> &'static str {
        "RvtExtractor"
    }

    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        if let Some(mut rvt) = world.remove_resource::<RvtWorld>() {
            let packet = rvt.drain_frame_packet(ctx.camera.world_pos);
            world.insert_resource(rvt);
            ctx.extensions.insert(packet);
        }
        Ok(())
    }
}

/// Default ordered world extractors installed on `EngineRuntime`.
pub fn default_world_extractors() -> Vec<Box<dyn WorldExtractor>> {
    vec![
        Box::new(EnvironmentConfigExtractor),
        Box::new(VfxExtractor),
        Box::new(RvtExtractor),
    ]
}
