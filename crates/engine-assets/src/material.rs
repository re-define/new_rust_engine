//! Material variants share parameter and texture sets by stable asset IDs.
//! Tint is a separate per-instance value and never creates a new GPU material.
use crate::{Asset, AssetRegistry, MaterialAsset, TextureAsset};
use engine_core::{AssetHandle, AssetId};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct MaterialKey {
    pub base: AssetId,
    pub parameters: AssetId,
    pub textures: AssetId,
}
#[derive(Clone, Copy, Debug, Default)]
pub struct MaterialParameters {
    pub base_color: Option<[f32; 4]>,
    pub roughness: Option<f32>,
    pub metallic: Option<f32>,
    pub emissive: Option<[f32; 3]>,
    pub coat_strength: Option<f32>,
    pub layers: Option<crate::OpticalLayers>,
    pub parameter: Option<[f32; 4]>,
}
impl Asset for MaterialParameters {
    const TYPE_NAME: &'static str = "MaterialParameters";
}

#[derive(Clone, Copy, Debug, Default)]
pub enum TextureBinding {
    #[default]
    Inherit,
    Clear,
    Bind(AssetHandle<TextureAsset>),
}
#[derive(Clone, Copy, Debug, Default)]
pub struct TextureSet {
    pub albedo: TextureBinding,
    pub normal: TextureBinding,
    pub orm: TextureBinding,
    pub uv_lut: TextureBinding,
    pub detail: [TextureBinding; 3],
    pub displacement: TextureBinding,
}
impl Asset for TextureSet {
    const TYPE_NAME: &'static str = "TextureSet";
}
impl MaterialAsset {
    /// Canonical 8 texture slots paired with their declared [`crate::TextureUsage`].
    /// Single source of truth shared by offline `.vtex` baking and runtime `SurfacePool`.
    pub fn texture_slots(&self) -> [(Option<AssetHandle<TextureAsset>>, crate::TextureUsage); 8] {
        use crate::TextureUsage::*;
        [
            (self.albedo_tex, self.albedo_usage()),
            (self.normal_tex, NormalMap),
            (self.orm_tex, LinearData),
            (self.uv_lut_tex, LutPalette),
            (self.detail_tex_a, Color),
            (self.detail_tex_b, Color),
            (self.detail_tex_c, Color),
            (self.displacement_tex, LinearData),
        ]
    }

    pub fn texture_ids(&self) -> [AssetId; 8] {
        self.texture_slots()
            .map(|(h, _)| h.map_or(AssetId::INVALID, |v| v.id))
    }
}
impl MaterialKey {
    pub fn new(base: AssetId) -> Self {
        Self {
            base,
            ..Default::default()
        }
    }
    pub fn resolve(self, assets: &AssetRegistry) -> Option<Arc<MaterialAsset>> {
        let mut result = assets.get(AssetHandle::<MaterialAsset>::new(self.base))?;
        if self.parameters.is_valid()
            && let Some(params) =
                assets.get(AssetHandle::<MaterialParameters>::new(self.parameters))
        {
            let m = Arc::make_mut(&mut result);
            m.coverage = None;
            if let Some(v) = params.layers {
                m.layers = v;
            }
            if let Some(v) = params.parameter {
                m.parameter = v;
            }
            if let Some(v) = params.base_color {
                m.base_color = v;
            }
            if let Some(v) = params.roughness {
                m.roughness = v;
            }
            if let Some(v) = params.metallic {
                m.metallic = v;
            }
            if let Some(v) = params.emissive {
                m.emissive = v;
            }
            if let Some(v) = params.coat_strength {
                m.coat_strength = v;
            }
        }
        if self.textures.is_valid()
            && let Some(set) = assets.get(AssetHandle::<TextureSet>::new(self.textures))
        {
            let m = Arc::make_mut(&mut result);
            m.coverage = None;
            for (rule, slot) in [
                (set.albedo, &mut m.albedo_tex),
                (set.normal, &mut m.normal_tex),
                (set.orm, &mut m.orm_tex),
                (set.uv_lut, &mut m.uv_lut_tex),
                (set.detail[0], &mut m.detail_tex_a),
                (set.detail[1], &mut m.detail_tex_b),
                (set.detail[2], &mut m.detail_tex_c),
                (set.displacement, &mut m.displacement_tex),
            ] {
                match rule {
                    TextureBinding::Inherit => {}
                    TextureBinding::Clear => *slot = None,
                    TextureBinding::Bind(handle) => *slot = Some(handle),
                }
            }
        }
        Some(result)
    }
}
#[test]
fn shared_material_is_immutable_across_variant_replacements() {
    use TextureBinding::*;
    let r = AssetRegistry::new();
    let tex = AssetHandle::new(AssetId(42));
    let base = r.insert_named(
        "base",
        MaterialAsset {
            normal_tex: Some(tex),
            ..Default::default()
        },
    );
    let parameters = r.insert_named(
        "finish",
        MaterialParameters {
            roughness: Some(0.25),
            ..Default::default()
        },
    );
    let textures = r.insert_named(
        "set",
        TextureSet {
            normal: Clear,
            albedo: Bind(tex),
            ..Default::default()
        },
    );
    let key = MaterialKey {
        base: base.id,
        parameters: parameters.id,
        textures: textures.id,
    };
    let old = key.resolve(&r).unwrap();
    assert_eq!(old.roughness, 0.25);
    assert!(old.normal_tex.is_none());
    assert_eq!(old.albedo_tex.unwrap().id, tex.id);
    r.insert_with_id(
        parameters.id,
        MaterialParameters {
            roughness: Some(0.9),
            ..Default::default()
        },
    );
    assert_eq!(key.resolve(&r).unwrap().roughness, 0.9);
    assert_eq!(old.roughness, 0.25);
    assert!(r.get(base).unwrap().albedo_tex.is_none());
    assert!(r.get(base).unwrap().normal_tex.is_some());
}
