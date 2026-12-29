use super::SkyLut;
use engine_render_core::{CloudMode, RenderConfig};

#[test]
fn cloud_field_cache_tracks_uploaded_coverage_when_changing_modes() -> anyhow::Result<()> {
    let mut cfg = RenderConfig::default();
    cfg.atmosphere.cloud_layer = [400.0, 250.0, 0.65, 1.0];
    let mut keys = Vec::new();
    for mode in [CloudMode::Scene, CloudMode::Overcast] {
        cfg.options.clouds = mode;
        let frame = cfg.atmosphere_frame(Default::default(), 0.0, 0, 0)?;
        let key = SkyLut::cloud_coverage_bits(&cfg);
        assert_eq!(key, frame.params.cloud_layer[2].to_bits());
        keys.push(key);
    }
    assert_ne!(keys[0], keys[1]);
    Ok(())
}
