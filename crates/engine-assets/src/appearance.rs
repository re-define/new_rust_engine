//! Immutable material inputs for geometric error estimates. A primitive keeps
//! one authored reference, shared by every instance. Neither camera effects
//! nor the current virtual-texture page table participate in a cook.
use crate::{
    AssetRegistry, MaterialAsset, MaterialFlags, MeshAsset, ShadingModel, TextureAsset,
    material_graph::Input,
};
use glam::{Vec2, Vec3, Vec4};
use std::sync::Arc;

/// Texture pixels are shared with the registry. Values are resolved *after*
/// parameter/texture overrides. Runtime edits can immediately fall back to
/// normal material evaluation with the representative UV.
#[derive(Clone, Debug)]
pub struct BakeSurface {
    pub(crate) material: MaterialAsset,
    maps: [Option<Arc<TextureAsset>>; 7],
    key: u64,
}

fn fingerprint(mat: &MaterialAsset, maps: &[Option<Arc<TextureAsset>>; 7]) -> u64 {
    let mut h = 0xcbf2_9ce4_8422_2325u64;
    let mut append = |word: u32| {
        for b in word.to_le_bytes() {
            h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
        }
    };
    append(mat.shading as u32);
    append(mat.flags.0);
    let l = mat.layers;
    append(l.thin as u32);
    for v in mat
        .base_color
        .into_iter()
        .chain(mat.emissive)
        .chain(mat.parameter)
        .chain(mat.vertex_palette_secondary)
        .chain(mat.vertex_palette_tip)
        .chain(l.absorption)
        .chain([
            mat.metallic,
            mat.roughness,
            mat.alpha_cutoff,
            mat.coat_strength,
            mat.vertex_palette_tip_blend,
            mat.vertex_palette_variation,
            mat.max_world_offset,
            mat.max_local_displacement,
            l.clearcoat,
            l.coat_roughness,
            l.anisotropy,
            l.ior,
            l.transmission,
            l.thickness,
            l.subsurface,
        ])
    {
        append(v.to_bits());
    }
    if let Some(p) = &mat.program {
        for &word in p.words().iter().flatten() {
            append(word);
        }
    }
    for map in maps {
        if let Some(t) = map {
            append(t.width);
            append(t.height);
            append(t.srgb as u32);
            append(crate::crc32(&t.rgba8));
        } else {
            append(0);
        }
    }
    h.max(1)
}

impl MeshAsset {
    pub fn bind_bake_surface(&mut self, material: &MaterialAsset, assets: &AssetRegistry) {
        self.bake_surface = Some(Arc::new(BakeSurface::new(material, assets)));
    }
    pub fn surface_key(&self) -> u64 {
        self.bake_surface.as_ref().map_or(0, |s| s.key())
    }
}

impl BakeSurface {
    pub fn new(material: &MaterialAsset, assets: &AssetRegistry) -> Self {
        let maps = material.texture_ids().map(|id| {
            if id.is_valid() {
                assets.get(engine_core::AssetHandle::<TextureAsset>::new(id))
            } else {
                None
            }
        });
        Self {
            material: material.clone(),
            key: fingerprint(material, &maps),
            maps,
        }
    }
    pub fn key(&self) -> u64 {
        self.key
    }
    /// Zero always dispatches the full shader. Spatial deposition, projected
    /// textures and discrete LUT interpolation depend on the live instance.
    pub fn voxel_tag(&self) -> u32 {
        let m = &self.material;
        if m.flags.0
            & (MaterialFlags::TOP_COAT | MaterialFlags::TRIPLANAR_LAYERS | MaterialFlags::UV_LUT).0
            != 0
            || m.uv_lut_tex.is_some()
            || matches!(m.shading, ShadingModel::Water | ShadingModel::Terrain)
        {
            return 0;
        }
        ((self.key as u32) ^ ((self.key >> 32) as u32)).max(1)
    }
    /// Unitless priority. Increasing it prices changes to normals and
    /// projected area more heavily and retains more faces per reduction.
    pub fn sensitivity(&self) -> f32 {
        let m = &self.material;
        let l = m.layers;
        let glossy = ((0.48 - m.roughness) * 2.5)
            .clamp(0., 1.)
            .max(l.clearcoat * (1. - l.coat_roughness))
            .max(l.transmission);
        let bright = if m.shading == ShadingModel::Emitter {
            1.
        } else {
            Vec3::from(m.emissive).max_element().clamp(0., 1.)
        };
        let thin = if l.thin || m.shading == ShadingModel::Foliage || m.alpha_cutoff > 0. {
            1.
        } else {
            0.
        };
        (0.6 * glossy
            + 0.75 * bright
            + 0.55 * thin
            + 0.25 * m.metallic
            + 0.15 * (m.program.is_some() as u32 as f32))
            .clamp(0., 1.)
    }
    fn texel(&self, slot: usize, uv: Vec2, color: bool) -> Vec4 {
        let Some(tex) = &self.maps[slot] else {
            return Vec4::ONE;
        };
        let w = tex.width as i32;
        let h = tex.height as i32;
        if w <= 0 || h <= 0 {
            return Vec4::ONE;
        }
        let st = uv.rem_euclid(Vec2::ONE) * Vec2::new(w as f32, h as f32) - Vec2::splat(0.5);
        let f = st - st.floor();
        let start = st.floor().as_ivec2();
        let read = |dx: i32, dy: i32| {
            let x = (start.x + dx).rem_euclid(w) as usize;
            let y = (start.y + dy).rem_euclid(h) as usize;
            let i = (x + y * w as usize) * 4;
            let Some(p) = tex.rgba8.get(i..i + 4) else {
                return Vec4::ONE;
            };
            let decode = |c: u8| {
                if color {
                    crate::bcn::srgb_u8_to_linear(c)
                } else {
                    c as f32 / 255.
                }
            };
            Vec4::new(decode(p[0]), decode(p[1]), decode(p[2]), p[3] as f32 / 255.)
        };
        read(0, 0)
            .lerp(read(1, 0), f.x)
            .lerp(read(0, 1).lerp(read(1, 1), f.x), f.y)
    }
    pub(crate) fn accepts(&self, uv: Vec2) -> bool {
        let m = &self.material;
        if m.alpha_cutoff <= 0. {
            return true;
        }
        let a = m.base_color[3] * self.texel(0, uv, false).w;
        let value = m
            .program
            .as_ref()
            .and_then(|p| {
                p.evaluate(true, |input| match input {
                    Input::Parameter => m.parameter,
                    Input::Coverage => [a; 4],
                    Input::Uv => [uv.x, uv.y, 0., 1.],
                    _ => [0.; 4],
                })[3]
            })
            .map_or(a, |v| v[0]);
        value >= m.alpha_cutoff
    }
    pub(crate) fn sample(&self, uv: Vec2) -> Sample {
        let m = &self.material;
        let albedo = self.texel(0, uv, true);
        let orm = self.texel(2, uv, false);
        let mut color = Vec4::from(m.base_color).truncate();
        let mut rough = m.roughness.clamp(0.08, 0.98);
        let mut metal = m.metallic.clamp(0., 1.);
        let mut emission = Vec3::from(m.emissive);
        if m.shading == ShadingModel::Foliage && m.flags.contains(MaterialFlags::VERTEX_PALETTE) {
            let u = ((uv.y - 0.74) / 0.24).clamp(0., 1.);
            let tip = u * u * (3. - 2. * u);
            let tip_c = (color * 1.20).lerp(
                Vec3::from(m.vertex_palette_tip),
                m.vertex_palette_tip_blend.clamp(0., 1.),
            );
            color = if uv.y < 0.25 {
                Vec3::from(m.vertex_palette_secondary)
            } else {
                color.lerp(tip_c, tip)
            };
            color *= uv.x.clamp(0.22, 1.);
            rough += ((rough * 0.65).max(0.35) - rough) * tip;
            metal = 0.;
        } else {
            color *= albedo.truncate();
            if m.shading != ShadingModel::Emitter && self.maps[2].is_some() {
                color *= 0.35 + 0.65 * orm.x;
                rough = (rough * orm.y).clamp(0.08, 0.98);
                if m.shading != ShadingModel::Foliage {
                    metal *= orm.z;
                }
            }
        }
        if let Some(p) = &m.program {
            let values = p.evaluate(false, |input| match input {
                Input::Base => color.extend(m.base_color[3]).to_array(),
                Input::Properties => [rough, metal, 0., 0.],
                Input::Emission => emission.extend(0.).to_array(),
                Input::Parameter => m.parameter,
                Input::Uv => [uv.x, uv.y, 0., 1.],
                Input::Albedo => albedo.to_array(),
                Input::Orm => orm.to_array(),
                Input::Detail => self.texel(4, uv, true).to_array(),
                Input::Coverage => [m.base_color[3] * albedo.w; 4],
            });
            if let Some(v) = values[0] {
                color = Vec4::from(v).truncate().clamp(Vec3::ZERO, Vec3::ONE);
            }
            if let Some(v) = values[1] {
                rough = v[0].clamp(0.06, 0.99);
                metal = v[1].clamp(0., 1.);
            }
            if let Some(v) = values[2] {
                emission = Vec4::from(v)
                    .truncate()
                    .clamp(Vec3::ZERO, Vec3::splat(65408.));
            }
        }
        let slope = if self.maps[1].is_some() {
            let xy = self.texel(1, uv, false).truncate().truncate() * 2. - Vec2::ONE;
            xy.length_squared().min(1.)
        } else {
            0.
        };
        Sample {
            color,
            emission,
            rough2: rough * rough,
            metal,
            slope,
        }
    }
}

/// Conditional moments over **covered** area. Opacity has already been
/// represented by the population of occupied cells, so it never darkens RGB.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Sample {
    pub color: Vec3,
    pub emission: Vec3,
    pub rough2: f32,
    pub metal: f32,
    pub slope: f32,
}
impl Sample {
    pub fn add(&mut self, sample: Self, w: f32) {
        self.color += sample.color * w;
        self.emission += sample.emission * w;
        self.rough2 += sample.rough2 * w;
        self.metal += sample.metal * w;
        self.slope += sample.slope * w;
    }
    pub fn scaled(self, w: f32) -> Self {
        let mut out = Self::default();
        out.add(self, w);
        out
    }
    pub fn difference(&self, other: &Self) -> f32 {
        let delta = (self.emission - other.emission).length()
            / (1. + self.emission.length() + other.emission.length());
        (self.color - other.color).length() * 0.40
            + delta
            + 0.4 * (self.rough2 - other.rough2).abs()
            + 0.2 * (self.metal - other.metal).abs()
            + 0.15 * (self.slope - other.slope).abs()
    }
    pub fn packed(self) -> [u32; 2] {
        let rgb = self
            .color
            .clamp(Vec3::ZERO, Vec3::ONE)
            .to_array()
            .map(|v| (v.sqrt() * 255.).round() as u32);
        let rough = (self.rough2.clamp(0., 1.).sqrt() * 255.).round() as u32;
        let e = self.emission.clamp(Vec3::ZERO, Vec3::splat(65408.));
        let exp = (e.max_element().to_bits() >> 23)
            .saturating_sub(111)
            .min(31);
        let bits = (e * f32::from_bits((151 - exp) << 23) + Vec3::splat(0.5))
            .min(Vec3::splat(511.))
            .as_uvec3();
        [
            rgb[0] | rgb[1] << 8 | rgb[2] << 16 | rough << 24,
            bits.x | bits.y << 9 | bits.z << 18 | exp << 27,
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{MaterialGraph, compute_paged_dag_hash, material_graph::Node, primitives};

    #[test]
    fn immutable_source_and_texture_pixels_participate_in_cut_identity() -> anyhow::Result<()> {
        let registry = AssetRegistry::new();
        let upload = |v| {
            registry.insert_named(
                "shared",
                TextureAsset {
                    name: "a".into(),
                    width: 1,
                    height: 1,
                    srgb: true,
                    rgba8: vec![v, 0, 0, 255],
                },
            )
        };
        let mut m = MaterialAsset {
            albedo_tex: Some(upload(255)),
            base_color: [1.; 4],
            ..Default::default()
        };
        let mut mesh = primitives::uv_sphere(16, 16);
        mesh.bind_bake_surface(&m, &registry);
        let key = compute_paged_dag_hash(&mesh, true);
        let red = mesh.bake_surface.clone().unwrap();
        assert_eq!(red.sample(Vec2::ZERO).color, Vec3::X);
        upload(0);
        mesh.bind_bake_surface(&m, &registry);
        assert_ne!(key, compute_paged_dag_hash(&mesh, true));
        let black = mesh.bake_surface.as_ref().unwrap();
        assert_eq!(black.sample(Vec2::ZERO).color, Vec3::ZERO);
        assert_ne!(red.voxel_tag(), black.voxel_tag());
        m.program = Some(
            MaterialGraph {
                nodes: vec![Node::Input(Input::Parameter)],
                emission: Some(0),
                opacity: Some(0),
                ..Default::default()
            }
            .compile()?,
        );
        m.alpha_cutoff = 0.5;
        m.parameter = [0.1, 4., 0., 1.];
        let dim = BakeSurface::new(&m, &registry);
        assert!(!dim.accepts(Vec2::ZERO));
        assert_eq!(dim.sample(Vec2::ZERO).emission.y, 4.);
        m.parameter[0] = 2.;
        let bright = BakeSurface::new(&m, &registry);
        assert!(bright.accepts(Vec2::ZERO));
        assert_ne!(dim.key(), bright.key());
        m.roughness = 0.11;
        let glossy = BakeSurface::new(&m, &registry);
        assert_ne!(bright.key(), glossy.key());
        assert!(glossy.sensitivity() > bright.sensitivity());
        m.name = "rename".into();
        assert_eq!(glossy.key(), BakeSurface::new(&m, &registry).key());
        Ok(())
    }

    #[test]
    fn cutout_ray_passes_through_holes_and_empty_voxels_do_not_emit() {
        let registry = AssetRegistry::new();
        let mut sphere = primitives::uv_sphere(24, 16);
        sphere.bind_bake_surface(
            &MaterialAsset {
                base_color: [0.; 4],
                alpha_cutoff: 0.7,
                emissive: [5., 0., 0.],
                ..Default::default()
            },
            &registry,
        );
        let dag = crate::bake_mesh_dag_bvh(&sphere, true).unwrap();
        assert!(dag.voxel_cells.is_empty());
        assert!(dag.root_group_count > 0);
    }

    #[test]
    fn constant_material_stays_constant_through_every_brick_level() {
        // The small sphere no longer has to become a sparse voxel root.
        // Use a denser input as well so packing is tested on accepted cuts.
        let mut compact = primitives::uv_sphere(24, 18);
        let mut sphere = primitives::uv_sphere(64, 48);
        let surface = MaterialAsset {
            base_color: [0.36, 0.25, 0.64, 1.],
            roughness: 0.32,
            emissive: [16., 0.5, 0.125],
            metallic: 0.62,
            ..Default::default()
        };
        compact.bind_bake_surface(&surface, &AssetRegistry::new());
        let retained = crate::bake_mesh_dag_bvh(&compact, true).unwrap();
        assert!(retained.cuts.voxel_rejections > 0 && retained.cuts.retained > 0);
        assert!(retained.voxel_cells.is_empty() && retained.root_group_count > 0);
        sphere.bind_bake_surface(&surface, &AssetRegistry::new());
        let dag = crate::bake_mesh_dag_bvh(&sphere, true).unwrap();
        let tag = sphere.bake_surface.as_ref().unwrap().voxel_tag();
        let mut min_cov = 255;
        let mut max_cov = 0;
        assert!(!dag.voxel_cells.is_empty());
        for v in &dag.voxel_cells {
            assert_eq!(v.material, tag);
            let byte = |shift: u32| ((v.color_rough >> shift) & 255) as f32 / 255.;
            assert!((byte(24) - 0.32).abs() < 0.002);
            assert!((byte(0).powi(2) - 0.36).abs() < 0.003);
            assert!((byte(8).powi(2) - 0.25).abs() < 0.003);
            let scale = f32::from_bits(((v.emission >> 27) + 103) << 23);
            for (i, expected) in surface.emissive.into_iter().enumerate() {
                assert_eq!(((v.emission >> (9 * i)) & 511) as f32 * scale, expected);
            }
            let coverage = v.exposed_mask >> 6 & 255;
            min_cov = min_cov.min(coverage);
            max_cov = max_cov.max(coverage);
        }
        assert!(min_cov < max_cov);
        let repeat = crate::bake_mesh_dag_bvh(&sphere, true).unwrap();
        assert_eq!(
            bytemuck::cast_slice::<_, u8>(&dag.voxel_cells),
            bytemuck::cast_slice::<_, u8>(&repeat.voxel_cells)
        );
        println!(
            "uniform sphere cells={}, coverage {}..{} /255",
            dag.voxel_cells.len(),
            min_cov,
            max_cov
        );
    }
}
