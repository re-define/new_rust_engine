//! Advance simulation-owned producers once, then project the prepared frame from a shared World.

use anyhow::{Context, Result, ensure};
use engine_render_api::{
    CameraSnapshot, DynamicLightPacket, DynamicPointLight, GpuAtmosphereParams, GpuStylizedParams,
    RenderConfig, RvtFramePacket, RvtWorld, SnapshotExtensions,
};
use engine_vfx::{VfxFramePacket, VfxWorld};
use engine_world::World;
use std::sync::Arc;

/// The borrow freezes the world until the last projection of this step.
/// RVT edits and the VFX clock advance once for all views.
pub struct PreparedFrame<'w> {
    world: &'w World,
    origin: glam::DVec3,
    dt: f32,
    vfx: Option<Arc<VfxFramePacket>>,
    rvt: Option<Arc<RvtFramePacket>>,
}

impl<'w> PreparedFrame<'w> {
    pub fn prepare(world: &'w mut World, dt: f32, camera: &CameraSnapshot) -> Self {
        Self::prepare_for_views(world, dt, camera, &[])
    }

    /// Include every view that can activate otherwise distant effects. RVT
    /// prefetch uses the primary camera and its edits are shared by all views.
    pub fn prepare_for_views(
        world: &'w mut World,
        dt: f32,
        camera: &CameraSnapshot,
        additional_origins: &[glam::DVec3],
    ) -> Self {
        let vfx = world.remove_resource::<VfxWorld>().map(|mut vfx| {
            let entity_pose = |entity| {
                let pos = world.world_position(entity)?;
                let rot = world.get_row(entity)?.transform.rot();
                Some((pos, rot))
            };
            vfx.sync_attached_instances(entity_pose);
            vfx.sample_attached_ribbons(entity_pose);
            vfx.advance_frame(dt, camera.world_pos, additional_origins);
            let packet = vfx.compile_frame(camera.world_pos);
            world.insert_resource(vfx);
            Arc::new(packet)
        });
        let rvt = world
            .resource_mut::<RvtWorld>()
            .map(|rvt| Arc::new(rvt.drain_frame_packet(camera.world_pos)));
        Self {
            world,
            origin: camera.world_pos,
            dt,
            vfx,
            rvt,
        }
    }

    /// Build one ordered packet set. Discard both the provisional config and
    /// the new table on any extractor error.
    pub fn project(
        &self,
        camera: &CameraSnapshot,
        mut config: RenderConfig,
        extractors: &mut [Box<dyn WorldExtractor>],
    ) -> Result<(RenderConfig, SnapshotExtensions)> {
        let mut extensions = SnapshotExtensions::new();
        let mut ctx = ExtractContext {
            dt: self.dt,
            camera,
            prepared: self,
            render_config: &mut config,
            extensions: &mut extensions,
        };
        for extractor in extractors {
            extractor
                .extract(self.world, &mut ctx)
                .with_context(|| format!("extracting {}", extractor.name()))?;
        }
        Ok((config, extensions))
    }
}

/// Per-frame mutable extraction context handed to every registered [`WorldExtractor`].
pub struct ExtractContext<'a> {
    pub dt: f32,
    pub camera: &'a CameraSnapshot,
    prepared: &'a PreparedFrame<'a>,
    pub render_config: &'a mut RenderConfig,
    pub extensions: &'a mut SnapshotExtensions,
}

/// Pluggable game-thread extractor syncing `World` resources into `RenderConfig` and/or
/// publishing immutable typed frame packets into `RenderSnapshot::extensions`.
pub trait WorldExtractor: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn extract(&mut self, world: &World, ctx: &mut ExtractContext<'_>) -> Result<()>;
}

/// Syncs dynamic scene-authored environment resources (`GpuWorldSurfaceParams`,
/// `GpuAtmosphereParams`, `GpuStylizedParams`) onto `RenderConfig` each frame.
#[derive(Default)]
pub struct EnvironmentConfigExtractor;

impl WorldExtractor for EnvironmentConfigExtractor {
    fn name(&self) -> &'static str {
        "EnvironmentConfigExtractor"
    }

    fn extract(&mut self, world: &World, ctx: &mut ExtractContext<'_>) -> Result<()> {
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

/// Reuse the primary packet or compile camera-relative data from the same emissions.
#[derive(Default)]
pub struct VfxExtractor;

impl WorldExtractor for VfxExtractor {
    fn name(&self) -> &'static str {
        "VfxExtractor"
    }

    fn extract(&mut self, world: &World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        if let Some(primary) = &ctx.prepared.vfx {
            let origin = ctx.camera.world_pos;
            ensure!(origin.is_finite(), "non-finite VFX view origin");
            let packet = if origin == ctx.prepared.origin {
                Arc::clone(primary)
            } else {
                let vfx = world
                    .resource::<VfxWorld>()
                    .context("missing prepared VFX world")?;
                Arc::new(vfx.compile_frame(origin))
            };
            if !packet.dynamic_lights.is_empty() {
                ctx.extensions.merge::<DynamicLightPacket>().0.extend(
                    packet.dynamic_lights.iter().map(|dl| DynamicPointLight {
                        position: dl.position,
                        color: dl.color,
                        intensity: dl.intensity,
                        range: dl.range,
                        radius: dl.radius,
                    }),
                );
            }
            ctx.extensions.insert_arc(packet)?;
        }
        Ok(())
    }
}

/// Share the same RVT edits for every projection of this step.
#[derive(Default)]
pub struct RvtExtractor;

impl WorldExtractor for RvtExtractor {
    fn name(&self) -> &'static str {
        "RvtExtractor"
    }

    fn extract(&mut self, _: &World, ctx: &mut ExtractContext<'_>) -> Result<()> {
        if let Some(packet) = &ctx.prepared.rvt {
            ctx.extensions.insert_arc(Arc::clone(packet))?;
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
