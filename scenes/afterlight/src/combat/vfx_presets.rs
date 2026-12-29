//! Reusable AAA combat skill VFX presets authored cleanly on `VfxSystemAsset` / `VfxEmitterAsset`.

mod nova;
mod strikes;
mod vortex;

pub(super) use nova::{arcane_charge_aura, arcane_nova_slam};
pub(super) use strikes::{blazing_slash_impact, volt_dash_burst};
pub(super) use vortex::twin_spiral_vortex;

use engine_sim::authoring::{EmitterSpawn, LightRendererSpec, VfxEmitterAsset, VfxRenderer};

fn burst_spawn(bursts: Vec<(f32, u32)>) -> EmitterSpawn {
    EmitterSpawn {
        bursts,
        ..Default::default()
    }
}

fn light_emitter(name: &str, spec: LightRendererSpec) -> VfxEmitterAsset {
    VfxEmitterAsset {
        name: name.into(),
        renderer: VfxRenderer::Light(spec),
        ..Default::default()
    }
}
