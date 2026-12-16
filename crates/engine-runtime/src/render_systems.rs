//! Assemble the built-in feature packages in producer/consumer order.
//! Each package owns its logical contracts and its GPU implementations.
use engine_render_core::RenderSystemGraph;

pub fn default_render_systems() -> RenderSystemGraph {
    // Transient targets in gpu_scene/targets.rs share storage across features.
    // Name the first potential overwriter even when the feature is optional.
    let mut g = RenderSystemGraph::with_target_reuse(&[
        ("GBuffer", "Atmosphere"),
        ("Hdr", "Tonemap"),
        ("Direct", "FogInject"),
        ("FogScattering", "ReflectionComposite"),
        ("ReflectedLighting", "BloomPrefilterDownMip0"),
        ("TransmittedLighting", "BloomPrefilterDownMip0"),
        ("ShadowMask", "RelaxAtrous"),
        ("RawAO", "RelaxAtrous"),
        ("AO", "RelaxAtrous"),
        ("Indirect", "FogIntegrate"),
    ]);
    render_geometry::add_visibility_systems(&mut g);
    render_material::add_material_systems(&mut g);
    render_shadow::add_shadow_systems(&mut g);

    render_lighting::add_environment_systems(&mut g);
    render_denoise::add_shadow_filter(&mut g);
    render_lighting::add_direct_systems(&mut g);
    render_denoise::add_direct_filters(&mut g);
    render_lighting::add_indirect_systems(&mut g);
    render_denoise::add_diffuse_filter(&mut g);

    render_effects::add_fog_systems(&mut g);
    render_effects::add_reflection_trace(&mut g);
    render_denoise::add_reflection_filter(&mut g);
    render_effects::add_surface_composition(&mut g);
    render_post::add_reconstruction_guides(&mut g);
    render_effects::add_atmosphere(&mut g);
    render_effects::add_particle_systems(&mut g);
    render_post::add_post_systems(&mut g);
    g.preserve_dependencies()
        .expect("invalid built-in render graph");
    g
}

#[cfg(test)]
mod tests;
