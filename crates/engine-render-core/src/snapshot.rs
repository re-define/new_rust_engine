//! GPU-side snapshot helpers (`CameraPacket`, `ShadowView`, `encode_material_gpu`)
//! and compile-time Rust↔Slang C-ABI layout verification.
//!
//! Pure data contracts (`RenderSnapshot`, `RenderScene`, `RenderColumns`, `FrameColumn`,
//! `SkinSlices`, `SnapshotBuffers`) live in `engine-render-api::snapshot`.

use bytemuck::{Pod, Zeroable};
pub use engine_assets::foliage_wind_variant;
use engine_assets::{MaterialAsset, ShadingModel};
pub use engine_render_api::abi::{
    CAMERA_FLAG_RESET_HISTORY, CameraSnapshot, FAR_SHADOW_MIN_RADIUS_M, GpuAssemblyPart, GpuCamera,
    GpuDrawInstance, GpuFeedbackPacket, GpuInstancePatch, GpuLight, GpuMaterial, GpuMeshTableEntry,
    GpuPrevModel, GpuSkinVertex, GpuVertex, GpuVisFrameDesc, GpuVsmFrame,
    INST_FLAG_CAST_SHADOW_FAR, INST_FLAG_CAST_SHADOW_NEAR, INST_FLAG_MOTION_INVALID,
    INST_FLAG_VSM_STATIC_SKIN, MESH_FLAG_BACKFACE_CULLABLE, MESH_FLAG_INDEX_U16, PREV_MODEL_NONE,
    mat4_to_rows3, pack_oct_normal_snorm16x2, pack_skin_vertex, pack_unorm8x4,
};
pub use engine_render_api::atmosphere::{AtmosphereFrame, GpuAtmosphereParams, GpuStylizedParams};
pub use engine_render_api::snapshot::{
    FAST_GEO_GEN_BIT, FrameColumn, GpuLightHistory, RenderBatch, RenderBatchRef, RenderBounds,
    RenderColumns, RenderGeometry, RenderItem, RenderMotion, RenderPageStats, RenderScene,
    RenderSkin, RenderSnapshot, RenderSurface, RenderTransform, RenderView, SkinSlices,
    SnapshotBuffers,
};

/// A raised mesh center indicates a tall plant anchored by its root.
/// Using the culling radius alone would also classify wide ground cover
/// and horizontal branches as trees. Both shadow backends use this rule.
pub(crate) fn tall_wind(center_above_root: f32) -> bool {
    center_above_root >= FAR_SHADOW_MIN_RADIUS_M * 0.5
}

pub(crate) fn wind_center_height(item: RenderItem<'_>) -> f32 {
    (item.bounds().center.y - item.transform().position.y) as f32
}

// Single-source-of-truth compile-time size_of! + offset_of! verification against
// engine-shader-build/src/structs.rs (the exact same schema that emits engine_structs.slang).
include!(concat!(env!("OUT_DIR"), "/engine_struct_checks.rs"));

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub(crate) struct CameraPacket {
    pub camera: GpuCamera,
    pub root_addresses: [u64; crate::geometry_streaming::GEOM_ROOT_BANKS],
    pub stream_addresses: [u64; crate::geometry_streaming::GEOM_STREAM_BANKS],
}

impl CameraPacket {
    /// Both GpuCamera and the cluster selectors use the page-bank pointers in this packet.
    pub(crate) fn geometry_table_addresses(base: u64) -> (u64, u64) {
        (
            base + std::mem::offset_of!(Self, root_addresses) as u64,
            base + std::mem::offset_of!(Self, stream_addresses) as u64,
        )
    }
}

mod shadow;
pub(crate) use shadow::ShadowView;

// Coverage pairs have neither a graph nor a palette. Reuse their payloads.
// Four UNORM6 values per word are exact integers in f32, never NaN payloads.
fn coverage_payload(
    filter: &engine_assets::CoverageProxy,
    parameter: &mut [f32; 4],
) -> ([f32; 4], [f32; 4]) {
    let mut values = [0.; 32];
    values[..27].copy_from_slice(&filter.open);
    values[27..30].copy_from_slice(&filter.color.map(f32::sqrt));
    values[30] = filter.roughness;
    values[31] = filter.metal;
    let mut packed = [0.; 8];
    for (word, group) in packed.iter_mut().zip(values.as_chunks::<4>().0) {
        let mut bits = 0u32;
        for (i, &x) in group.iter().enumerate() {
            bits |= ((x.clamp(0., 1.) * 63.).round() as u32) << (6 * i);
        }
        *word = bits as f32;
    }
    parameter.copy_from_slice(&packed[4..]);
    let [r, g, b] = filter.radiance;
    (
        [r, g, b, filter.pitch],
        [packed[0], packed[1], packed[2], packed[3]],
    )
}

/// Bindless VT slots for a material's 8 texture channels (`u32::MAX` = unbound).
#[derive(Clone, Copy, Debug)]
pub struct MaterialTextureSlots {
    pub albedo: u32,
    pub uv_lut: u32,
    pub normal: u32,
    pub orm: u32,
    pub detail_a: u32,
    pub detail_b: u32,
    pub detail_c: u32,
    pub displacement: u32,
}

impl MaterialTextureSlots {
    pub const UNBOUND: Self = Self {
        albedo: u32::MAX,
        uv_lut: u32::MAX,
        normal: u32::MAX,
        orm: u32::MAX,
        detail_a: u32::MAX,
        detail_b: u32::MAX,
        detail_c: u32::MAX,
        displacement: u32::MAX,
    };
}

pub fn encode_material_gpu(mat: &MaterialAsset, slots: MaterialTextureSlots) -> GpuMaterial {
    let shading_code = f32::from(mat.shading.id());
    // These two bits describe the encoding of `parameter`, not authored flags.
    let mut mat_flags = mat.flags.0
        & !(engine_assets::MaterialFlags::BASE_SCALE.0
            | engine_assets::MaterialFlags::COVERAGE_PAIR.0);
    if slots.uv_lut != u32::MAX {
        mat_flags |= engine_assets::MaterialFlags::UV_LUT.0;
    }
    let mut parameter = mat.parameter;
    let (custom_vec0, custom_vec1) = match (mat.coverage.as_deref(), mat.shading) {
        (Some(filter), ShadingModel::PBR | ShadingModel::EMITTER) if mat.program.is_none() => {
            mat_flags |= engine_assets::MaterialFlags::COVERAGE_PAIR.0;
            coverage_payload(filter, &mut parameter)
        }
        (_, ShadingModel::WATER) => (
            [
                mat.water_foam_color[0],
                mat.water_foam_color[1],
                mat.water_foam_color[2],
                mat.water_foam_strength,
            ],
            mat.water_wave_params,
        ),
        _ => (
            [
                mat.vertex_palette_secondary[0],
                mat.vertex_palette_secondary[1],
                mat.vertex_palette_secondary[2],
                mat.vertex_palette_tip_blend,
            ],
            [
                mat.vertex_palette_tip[0],
                mat.vertex_palette_tip[1],
                mat.vertex_palette_tip[2],
                mat.vertex_palette_variation,
            ],
        ),
    };
    GpuMaterial {
        base_color: mat.base_color,
        coat: [
            mat.layers.clearcoat,
            mat.layers.coat_roughness,
            mat.layers.anisotropy,
            mat.layers.ior,
        ],
        medium: [
            mat.layers.transmission,
            mat.layers.thickness,
            mat.layers.subsurface,
            if mat.layers.thin { 1. } else { 0. },
        ],
        absorption: mat.layers.absorption,
        revision: 0,
        parameter,
        program: 0,
        texture_mask: mat.program.as_ref().map_or(0, |p| p.texture_mask()),
        visibility_offset: mat.program.as_ref().map_or(0, |p| p.visibility_offset()),
        pbr_params: [mat.metallic, mat.roughness, mat.alpha_cutoff, shading_code],
        emissive_and_coat: [
            mat.emissive[0],
            mat.emissive[1],
            mat.emissive[2],
            mat.coat_strength,
        ],
        tex_slots: [slots.albedo, slots.uv_lut, slots.normal, slots.orm],
        extra_slots: [slots.detail_a, slots.detail_b, slots.detail_c, mat_flags],
        custom_vec0,
        custom_vec1,
        displacement: [
            mat.max_world_offset
                .abs()
                .max(if mat.shading == ShadingModel::WATER {
                    mat.water_wave_params[1].abs()
                } else {
                    0.
                }),
            mat.max_local_displacement.abs(),
            0.,
            0.,
        ],
        tess_params: [
            mat.max_local_displacement.abs(),
            mat.displacement_center.clamp(0.0, 1.0),
            mat.displacement_fade_px.max(0.0),
            mat.tessellation_pn_strength.clamp(0.0, 1.0),
        ],
        tess_extra: [
            slots.displacement,
            mat.displacement_uv_scale.max(1e-3).to_bits(),
            (1.0 / mat.tessellation_dice_rate.clamp(0.5, 16.0)).to_bits(),
            0,
        ],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use glam::{DVec3, Vec3};

    fn test_camera() -> CameraSnapshot {
        CameraSnapshot {
            world_pos: DVec3::ZERO,
            target: DVec3::new(0.0, 0.0, -10.0),
            fov_y_rad: 1.0,
            near: 0.1,
            aspect: 16.0 / 9.0,
            width: 1280,
            height: 720,
            hour_of_day: 12.0,
            sun_toward_sky: Vec3::Y,
            moon_toward_sky: Vec3::NEG_Y,
            wind_strength: 0.5,
            exposure_ev: 0.0,
            jitter_ndc: [0.0, 0.0],
        }
    }

    #[test]
    fn material_culling_envelope_keeps_world_and_local_units_separate() {
        let mut mat = MaterialAsset {
            shading: ShadingModel::WATER,
            max_world_offset: -0.09,
            max_local_displacement: -0.35,
            ..Default::default()
        };
        mat.water_wave_params[1] = 0.18;
        let pack = |m| encode_material_gpu(m, MaterialTextureSlots::UNBOUND).displacement;
        assert_eq!(pack(&mat), [0.18, 0.35, 0., 0.]);
        assert_eq!(pack(&MaterialAsset::default()), [0.; 4]);
    }

    #[test]
    fn projection_jitter_respects_phases_and_matches_projected_pixels() {
        use crate::reconstruction::{Reconstruction, jitter};
        let mut cam = test_camera();
        let size = [cam.width, cam.height];
        cam.jitter_ndc = [0.00003, -0.0001];
        let original = cam.jitter_ndc;
        let native = Reconstruction::native(size);
        native.prepare_camera(&mut cam, 21);
        assert_eq!(cam.jitter_ndc, original);
        assert_eq!(native.jitter_phases(), 8);
        assert_eq!(jitter(21, size, 0), [0.; 2]);
        for phases in [8, 17, 32] {
            assert_ne!(jitter(1, size, phases), jitter(2, size, phases));
            assert_eq!(
                jitter(1, size, phases),
                jitter(1 + u64::from(phases), size, phases)
            );
        }

        let mut camera = test_camera();
        [camera.width, camera.height] = [643, 362];
        for i in 0..32 {
            camera.jitter_ndc = jitter(i, [camera.width, camera.height], 32);
            let projected = glam::Vec2::from_array(camera.projected_jitter_pixels());
            let p = glam::Vec3::new(0.8, -2., -5.);
            let before = camera.proj_matrix_unjittered().project_point3(p);
            let after = camera.proj_matrix_reverse_z().project_point3(p);
            let actual = (after - before).truncate() * glam::Vec2::new(643., 362.) * 0.5;
            assert!(
                projected.abs_diff_eq(actual, 0.0001),
                "{projected} vs {actual}"
            );
            assert!(projected.abs().max_element() <= 0.5);
        }
    }

    #[test]
    fn directional_shadow_uses_the_selected_light_independent_of_sky_elevation() {
        let mut cam = test_camera();
        let toward = Vec3::new(-0.3, 0.4, 0.6).normalize();
        let key = GpuLight {
            dir_and_type: (-toward).extend(0.).to_array(),
            shape_params: [0.5, 0., 0., 2.],
            ..GpuLight::zeroed()
        };
        let mut prior = None;
        for elevation in [-0.05, 0.0, 0.02, 0.06, 0.1] {
            cam.sun_toward_sky = Vec3::new(1., elevation, 0.).normalize();
            cam.moon_toward_sky = -cam.sun_toward_sky;
            let shadow = ShadowView::new(&cam, Some(&key));
            let vsm = shadow.clipmaps();
            let matrix = glam::Mat4::from_cols_array_2d(&vsm.world_to_sun);
            assert!(matrix.transform_vector3(toward).abs_diff_eq(Vec3::Z, 1e-6));
            assert!(shadow.direction_radius.truncate().abs_diff_eq(toward, 1e-6));
            assert!((shadow.direction_radius.w - 0.5_f32.to_radians().tan()).abs() < 1e-6);
            let projection = shadow.far_projection();
            let offset = projection.transform_vector3(toward);
            assert!(offset.x.abs() < 1e-6 && offset.y.abs() < 1e-6 && offset.z > 0.);
            let current = (vsm.levels, projection);
            if let Some(before) = prior {
                assert_eq!(
                    before, current,
                    "sky motion moved a fixed directional light"
                );
            }
            prior = Some(current);
            let natural = ShadowView::new(&cam, None);
            assert!(natural.direction_radius.y >= 0.);
            assert_ne!(natural.clipmaps().levels[0][3], vsm.levels[0][3]);
        }
    }

    #[test]
    fn far_shadow_stays_texel_snapped_after_large_world_translation() {
        let mut cam = test_camera();
        let texel = 1440. / f64::from(crate::layout::FAR_SHADOW_RES);
        let mut reference = None;
        for origin in [DVec3::ZERO, DVec3::new(1e8, -3e7, -1e8)] {
            cam.world_pos = origin * texel;
            cam.target = cam.world_pos + DVec3::new(0.17, 0., -10.);
            let view = ShadowView::new(&cam, None);
            let far = view.far_projection();
            let centre = far.transform_point3((cam.target - cam.world_pos).as_vec3());
            assert!(centre.x.abs() <= 1. / 2048. && centre.y.abs() <= 1. / 2048.);
            assert!((0.0..1.0).contains(&centre.z));
            if let Some(m) = reference {
                assert!(far.abs_diff_eq(m, 1e-6));
            }
            reference = Some(far);
        }
    }
}
