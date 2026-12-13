//! A forested mountain pass, a processional bridge and a pair of river citadels.
mod avenue;
mod basin;
mod forest;

use anyhow::Result;
use engine_assets::{
    AssetRegistry, MaterialAsset, ShadingModel, gltf_loader::load_image_texture, load_clod_v2,
};
use engine_core::{AssetId, EntityTags as T};
use engine_runtime::scene::{SceneBuilder, SceneRegistry};
use engine_world::EntitySpawnDesc;
use glam::{DVec3, Quat, Vec3};
use scene_shared::{
    SceneClock,
    landscape::{Cells, bounds},
};
use std::path::Path;

pub fn register(registry: &mut SceneRegistry<SceneClock>) -> Result<()> {
    registry.register("greenreach", build, |eye| eye)
}

fn build(engine: &mut SceneBuilder, assets: &Path, count: usize) -> Result<SceneClock> {
    let mut cells = Cells::new(engine.world().config().chunk_size_m);
    basin::build(engine, assets)?;
    forest::build(engine, &mut cells, assets)?;
    avenue::build(engine, &mut cells, assets, count)?;
    cells.publish(engine.world());
    scene_shared::daylight(engine)?;
    Ok(SceneClock {
        hour: 15.0,
        cycle_seconds: 1200.,
        video_cycle_multiplier: 40.,
        min_video_cycle_seconds: 1200.,
        audit_shots: &[
            ("procession", 0., false),
            ("bridge", 0.16, true),
            ("spire", 0.42, false),
            ("summit", 0.62, false),
            ("river", 0.81, false),
        ],
    })
}

fn model(reg: &AssetRegistry, assets: &Path, stem: &str) -> Result<AssetId> {
    Ok(reg
        .insert_named(
            stem,
            load_clod_v2(&assets.join(format!("citadel/{stem}.clod")))?.mesh,
        )
        .id)
}

fn row(mesh: AssetId, material: AssetId, p: Vec3, scale: Vec3) -> EntitySpawnDesc {
    EntitySpawnDesc {
        mesh,
        material,
        world_position: p.as_dvec3(),
        scale,
        tags: T::SPATIALLY_LOADED | T::VISIBLE | T::CAST_SHADOW,
        ..Default::default()
    }
}

fn texture(
    reg: &AssetRegistry,
    assets: &Path,
    file: &str,
) -> Result<engine_core::AssetHandle<engine_assets::TextureAsset>> {
    load_image_texture(
        reg,
        file,
        &assets.join("kovir/textures").join(file),
        file.ends_with("diffuse.jpg"),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tour_clears_the_gate_lintels_and_reaches_the_lookout() -> Result<()> {
        let mut registry = SceneRegistry::default();
        register(&mut registry)?;
        let scene = registry.open(env!("CARGO_MANIFEST_DIR"))?;
        let mut high = 0_f64;
        for frame in 0..=3000 {
            let (eye, target) = scene.sample_camera(frame as f32 / 3000.);
            high = high.max(eye.y);
            assert!(eye.distance(target) > 1. && eye.y > 2.);
            for z in avenue::GATES {
                if (eye.z - z as f64).abs() < 2. && eye.x.abs() < 11. {
                    assert!(
                        eye.y > 22. || (eye.y < 12. && eye.x.abs() < 4.),
                        "gate at {eye:?}"
                    );
                }
            }
        }
        assert!(high > 150.);
        Ok(())
    }
}
