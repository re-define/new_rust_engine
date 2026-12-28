//! Pure-CPU asset preview rendering for Studio's floating Asset Preview sub-window.
//! Supports `MeshAsset` (with `.ndag` RootPage fallback when cold CPU buffers were compacted),
//! `MaterialAsset` (shaderball), `TextureAsset` (2D channel inspector), and `SkeletonAsset` (3D rig).

mod raster;

use crate::{
    AssetRegistry, MaterialAsset, MeshAsset, PagedDagMetadata, SkeletonAsset, TextureAsset,
    UnpackedPageTriangles, append_page_triangles, paged_dag_cache_filename, primitives,
};
use engine_core::{AssetHandle, AssetId};
pub use engine_telemetry::{
    AssetPreviewMode, MaterialShapeMode, PreviewLightPreset, TextureChannelMode,
};
use glam::{Mat4, Vec3};
use parking_lot::Mutex;
use raster::{
    Framebuffer, MaterialTextures, build_camera, draw_line_3d, draw_studio_grid, linear_to_bgra,
    rasterize_mesh,
};
use std::path::Path;
use std::sync::{Arc, OnceLock};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewCamera {
    pub yaw: f32,
    pub pitch: f32,
    pub zoom: f32,
    pub pan: [f32; 2],
}

impl Default for PreviewCamera {
    fn default() -> Self {
        Self {
            yaw: 0.65,
            pitch: 0.35,
            zoom: 1.0,
            pan: [0.0, 0.0],
        }
    }
}

/// Rendered BGRA8 preview image + structured metadata displayed in the Asset Preview sub-window.
#[derive(Clone, Debug)]
pub struct PreviewOutput {
    pub width: u32,
    pub height: u32,
    pub bgra8: Vec<u8>,
    pub stats_lines: Vec<String>,
}

/// Render a 3D turntable preview of `mesh_id`, automatically applying `material_id` when available
/// and transparently unpacking `.ndag` `RootPage` triangles if cold CPU geometry was compacted.
#[allow(clippy::too_many_arguments)]
pub fn render_mesh_preview(
    registry: &AssetRegistry,
    mesh_id: AssetId,
    material_id: Option<AssetId>,
    dag_cache_dir: Option<&Path>,
    width: u32,
    height: u32,
    camera: PreviewCamera,
    mode: AssetPreviewMode,
    light: PreviewLightPreset,
    show_grid: bool,
) -> Option<PreviewOutput> {
    let mesh = registry.get(AssetHandle::<MeshAsset>::new(mesh_id))?;
    let unpacked: Arc<UnpackedPageTriangles>;
    let (positions, normals, uvs, indices, unpacked_from_ndag) =
        if !mesh.positions.is_empty() && mesh.indices.len() >= 3 {
            (
                mesh.positions.as_slice(),
                mesh.normals.as_slice(),
                mesh.uvs.as_slice(),
                mesh.indices.as_slice(),
                false,
            )
        } else if let Some(tris) = unpack_compacted_mesh_from_ndag(registry, mesh_id, dag_cache_dir)
        {
            unpacked = tris;
            (
                unpacked.positions.as_slice(),
                unpacked.normals.as_slice(),
                unpacked.uvs.as_slice(),
                unpacked.indices.as_slice(),
                true,
            )
        } else {
            (&[][..], &[][..], &[][..], &[][..], false)
        };

    let (center, min_y, radius) = mesh_bounds(positions, &mesh);
    let mut fb = Framebuffer::new(width, height, light);
    let cam = build_camera(center, radius, camera, fb.width as f32 / fb.height as f32);
    if show_grid {
        draw_studio_grid(&mut fb, cam.view_proj, center, min_y, radius);
    }

    let default_mat = MaterialAsset {
        name: "StudioClay".into(),
        base_color: [0.76, 0.79, 0.84, 1.0],
        roughness: 0.48,
        metallic: 0.05,
        ..Default::default()
    };
    let mat_arc = material_id.and_then(|id| registry.get(AssetHandle::<MaterialAsset>::new(id)));
    let mat = mat_arc.as_deref().unwrap_or(&default_mat);
    let textures = MaterialTextures::resolve(registry, mat);

    if !positions.is_empty() && indices.len() >= 3 {
        rasterize_mesh(
            &mut fb, &cam, positions, normals, uvs, indices, mat, &textures, mode, light,
        );
    }

    let rec = registry.record::<MeshAsset>(mesh_id);
    let (disp_verts, disp_tris) = if !mesh.positions.is_empty() {
        (mesh.positions.len(), mesh.indices.len() / 3)
    } else if let Some(r) = &rec
        && r.cached_triangles > 0
    {
        (r.cached_vertices as usize, r.cached_triangles as usize)
    } else {
        (positions.len(), indices.len() / 3)
    };
    let mut stats_lines = vec![
        format!(
            "Geometry: {} verts · {} tris · Bounds R = {:.2} m",
            disp_verts, disp_tris, radius
        ),
        format!(
            "Material: {} ({:?}, R={:.2}, M={:.2})",
            mat.name, mat.shading, mat.roughness, mat.metallic
        ),
    ];
    if unpacked_from_ndag {
        stats_lines.push(format!(
            "Preview Source: .ndag RootPage LOD ({} tris unpacked; cold CPU buffers compacted)",
            indices.len() / 3
        ));
    } else if positions.is_empty() {
        stats_lines.push("Preview Source: CPU geometry compacted and no .ndag cache found".into());
    }
    if mesh.has_skin_stream() {
        stats_lines.push("Skinning: Weighted skeletal mesh".into());
    }

    Some(PreviewOutput {
        width: fb.width,
        height: fb.height,
        bgra8: fb.bgra,
        stats_lines,
    })
}

/// Render a shaderball (`Sphere` / `Cube` / `Plane`) preview of `material_id`.
#[allow(clippy::too_many_arguments)]
pub fn render_material_preview(
    registry: &AssetRegistry,
    material_id: AssetId,
    width: u32,
    height: u32,
    camera: PreviewCamera,
    shape: MaterialShapeMode,
    mode: AssetPreviewMode,
    light: PreviewLightPreset,
    show_grid: bool,
) -> Option<PreviewOutput> {
    let mat = registry.get(AssetHandle::<MaterialAsset>::new(material_id))?;
    let mesh = cached_material_shape(shape);
    let (center, min_y, radius) = mesh_bounds(&mesh.positions, mesh);
    let mut fb = Framebuffer::new(width, height, light);
    let cam = build_camera(center, radius, camera, fb.width as f32 / fb.height as f32);
    if show_grid {
        draw_studio_grid(&mut fb, cam.view_proj, center, min_y, radius);
    }
    let textures = MaterialTextures::resolve(registry, &mat);
    rasterize_mesh(
        &mut fb,
        &cam,
        &mesh.positions,
        &mesh.normals,
        &mesh.uvs,
        &mesh.indices,
        &mat,
        &textures,
        mode,
        light,
    );

    let tex_count = mat
        .texture_slots()
        .into_iter()
        .filter(|(t, _)| t.is_some())
        .count();
    let stats_lines = vec![
        format!(
            "Shading: {:?} · BaseColor ({:.2}, {:.2}, {:.2}, {:.2})",
            mat.shading,
            mat.base_color[0],
            mat.base_color[1],
            mat.base_color[2],
            mat.base_color[3]
        ),
        format!(
            "Roughness: {:.2} · Metallic: {:.2} · Emissive: ({:.2}, {:.2}, {:.2})",
            mat.roughness, mat.metallic, mat.emissive[0], mat.emissive[1], mat.emissive[2]
        ),
        format!(
            "Bound Textures: {} · Flags: {:#x} · Cutoff: {:.2}",
            tex_count, mat.flags.0, mat.alpha_cutoff
        ),
    ];

    Some(PreviewOutput {
        width: fb.width,
        height: fb.height,
        bgra8: fb.bgra,
        stats_lines,
    })
}

/// Render a 2D aspect-preserving preview of `texture_id` with checkerboard alpha and channel isolation.
pub fn render_texture_preview(
    registry: &AssetRegistry,
    texture_id: AssetId,
    width: u32,
    height: u32,
    channel: TextureChannelMode,
) -> Option<PreviewOutput> {
    let tex = registry.get(AssetHandle::<TextureAsset>::new(texture_id))?;
    let w = width.clamp(64, 1024);
    let h = height.clamp(64, 1024);
    let mut bgra = vec![0u8; (w as usize) * (h as usize) * 4];
    for p in bgra.chunks_exact_mut(4) {
        p.copy_from_slice(&[24, 19, 15, 255]);
    }
    if tex.width > 0 && tex.height > 0 && tex.rgba8.len() >= (tex.width * tex.height * 4) as usize {
        let pad = 16.0f32;
        let avail_w = (w as f32 - pad * 2.0).max(16.0);
        let avail_h = (h as f32 - pad * 2.0).max(16.0);
        let scale = (avail_w / tex.width as f32).min(avail_h / tex.height as f32);
        let dst_w = (tex.width as f32 * scale).round().max(1.0) as u32;
        let dst_h = (tex.height as f32 * scale).round().max(1.0) as u32;
        let ox = (w.saturating_sub(dst_w)) / 2;
        let oy = (h.saturating_sub(dst_h)) / 2;

        for dy in 0..dst_h {
            let sy = ((dy as f32 + 0.5) / dst_h as f32 * tex.height as f32)
                .floor()
                .clamp(0.0, (tex.height - 1) as f32) as usize;
            for dx in 0..dst_w {
                let sx = ((dx as f32 + 0.5) / dst_w as f32 * tex.width as f32)
                    .floor()
                    .clamp(0.0, (tex.width - 1) as f32) as usize;
                let si = (sy * tex.width as usize + sx) * 4;
                let (r, g, b, a) = (
                    tex.rgba8[si],
                    tex.rgba8[si + 1],
                    tex.rgba8[si + 2],
                    tex.rgba8[si + 3],
                );
                let checker = if ((dx / 8) + (dy / 8)) & 1 == 0 {
                    44u8
                } else {
                    68u8
                };
                let (or, og, ob) = match channel {
                    TextureChannelMode::Rgba => {
                        let af = a as f32 / 255.0;
                        let blend = |c: u8| {
                            (c as f32 * af + checker as f32 * (1.0 - af)).round() as u8
                        };
                        (blend(r), blend(g), blend(b))
                    }
                    TextureChannelMode::Rgb => (r, g, b),
                    TextureChannelMode::Alpha => (a, a, a),
                    TextureChannelMode::Red => (r, r, r),
                    TextureChannelMode::Green => (g, g, g),
                    TextureChannelMode::Blue => (b, b, b),
                };
                let di = (((oy + dy) as usize) * (w as usize) + (ox + dx) as usize) * 4;
                bgra[di] = ob;
                bgra[di + 1] = og;
                bgra[di + 2] = or;
                bgra[di + 3] = 255;
            }
        }
    }

    let stats_lines = vec![
        format!(
            "Dimensions: {} × {} px · Space: {}",
            tex.width,
            tex.height,
            if tex.srgb { "sRGB" } else { "Linear" }
        ),
        format!(
            "Raw RGBA8: {:.1} KiB · Channel: {:?}",
            tex.rgba8.len() as f64 / 1024.0,
            channel
        ),
    ];
    Some(PreviewOutput {
        width: w,
        height: h,
        bgra8: bgra,
        stats_lines,
    })
}

/// Render a 3D bind-pose hierarchy preview of `skeleton_id`.
pub fn render_skeleton_preview(
    registry: &AssetRegistry,
    skeleton_id: AssetId,
    width: u32,
    height: u32,
    camera: PreviewCamera,
    light: PreviewLightPreset,
    show_grid: bool,
) -> Option<PreviewOutput> {
    let skel = registry.get(AssetHandle::<SkeletonAsset>::new(skeleton_id))?;
    let n = skel.joint_names.len();
    let mut globals = vec![Mat4::IDENTITY; n];
    for i in 0..n {
        if let Some(ibm) = skel.inverse_bind_matrices.get(i)
            && ibm.determinant().abs() > 1e-6
        {
            globals[i] = ibm.inverse();
        } else {
            let local = skel
                .bind_local_transforms
                .get(i)
                .copied()
                .unwrap_or(Mat4::IDENTITY);
            globals[i] = match skel.parents.get(i).copied().flatten() {
                Some(p) if (p as usize) < i => globals[p as usize] * local,
                _ => local,
            };
        }
    }
    let joints: Vec<Vec3> = globals.iter().map(|m| m.w_axis.truncate()).collect();
    let mut min_p = Vec3::splat(f32::INFINITY);
    let mut max_p = Vec3::splat(f32::NEG_INFINITY);
    for &p in &joints {
        min_p = min_p.min(p);
        max_p = max_p.max(p);
    }
    let (center, min_y, radius) = if min_p.is_finite() {
        let c = (min_p + max_p) * 0.5;
        let r = ((max_p - min_p).length() * 0.5).max(0.5);
        (c, min_p.y, r)
    } else {
        (Vec3::ZERO, 0.0, 1.0)
    };

    let mut fb = Framebuffer::new(width, height, light);
    let cam = build_camera(center, radius, camera, fb.width as f32 / fb.height as f32);
    if show_grid {
        draw_studio_grid(&mut fb, cam.view_proj, center, min_y, radius);
    }

    for (i, &pos) in joints.iter().enumerate() {
        if let Some(Some(parent)) = skel.parents.get(i)
            && (*parent as usize) < joints.len()
        {
            let ppos = joints[*parent as usize];
            draw_line_3d(
                &mut fb,
                cam.view_proj,
                ppos,
                pos,
                Vec3::new(0.42, 0.78, 0.98),
                0.95,
            );
        }
        // Highlight joint node as a 3×3 bright dot.
        let clip = cam.view_proj * pos.extend(1.0);
        if clip.w > 1e-4 {
            let ndc = clip.truncate() / clip.w;
            if (0.0..=1.0).contains(&ndc.z) {
                let sx = ((ndc.x * 0.5 + 0.5) * fb.width as f32).round() as i32;
                let sy = ((0.5 - ndc.y * 0.5) * fb.height as f32).round() as i32;
                let is_root = skel.parents.get(i).copied().flatten().is_none();
                let col = if is_root {
                    Vec3::new(0.98, 0.65, 0.22)
                } else {
                    Vec3::new(0.95, 0.96, 0.62)
                };
                // Slight depth bias so joint markers cleanly sit on top of their own bone endpoints
                // while still failing depth tests against closer bones in front of them.
                let joint_z = (ndc.z - 1e-4).max(0.0);
                for dy in -2..=2 {
                    for dx in -2..=2 {
                        if dx * dx + dy * dy <= 5 {
                            let x = sx + dx;
                            let y = sy + dy;
                            if x >= 0 && y >= 0 && x < fb.width as i32 && y < fb.height as i32 {
                                let idx = (y as usize) * (fb.width as usize) + (x as usize);
                                if joint_z <= fb.depth[idx] {
                                    fb.depth[idx] = joint_z;
                                    fb.bgra[idx * 4..idx * 4 + 4]
                                        .copy_from_slice(&linear_to_bgra(col));
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    let roots = skel.parents.iter().filter(|p| p.is_none()).count();
    let sample_names = skel
        .joint_names
        .iter()
        .take(5)
        .cloned()
        .collect::<Vec<_>>()
        .join(", ");
    let stats_lines = vec![
        format!(
            "Skeleton: {} · {} joints · {} root(s)",
            skel.name, n, roots
        ),
        format!("Sample Joints: {sample_names}"),
    ];
    Some(PreviewOutput {
        width: fb.width,
        height: fb.height,
        bgra8: fb.bgra,
        stats_lines,
    })
}

static NDAG_PREVIEW_CACHE: Mutex<Option<(AssetId, u64, Arc<UnpackedPageTriangles>)>> =
    Mutex::new(None);

fn cached_material_shape(shape: MaterialShapeMode) -> &'static MeshAsset {
    static SPHERE: OnceLock<MeshAsset> = OnceLock::new();
    static CUBE: OnceLock<MeshAsset> = OnceLock::new();
    static PLANE: OnceLock<MeshAsset> = OnceLock::new();
    match shape {
        MaterialShapeMode::Sphere => SPHERE.get_or_init(|| primitives::uv_sphere(36, 20)),
        MaterialShapeMode::Cube => CUBE.get_or_init(primitives::unit_cube),
        MaterialShapeMode::Plane => PLANE.get_or_init(preview_plane),
    }
}

fn unpack_compacted_mesh_from_ndag(
    registry: &AssetRegistry,
    mesh_id: AssetId,
    dag_cache_dir: Option<&Path>,
) -> Option<Arc<UnpackedPageTriangles>> {
    let dir = dag_cache_dir?;
    let hash = registry.record::<MeshAsset>(mesh_id)?.dag_hash?;
    if let Some((cached_id, cached_hash, ref tris)) = *NDAG_PREVIEW_CACHE.lock()
        && cached_id == mesh_id
        && cached_hash == hash
    {
        return Some(Arc::clone(tris));
    }
    let path = dir.join(paged_dag_cache_filename(hash));
    let meta = PagedDagMetadata::load_from_file(&path)?;
    let mut out = UnpackedPageTriangles::default();
    for (_, payload) in &meta.root_pages {
        append_page_triangles(payload, &mut out);
    }
    if out.positions.is_empty() || out.indices.len() < 3 {
        return None;
    }
    let arc = Arc::new(out);
    *NDAG_PREVIEW_CACHE.lock() = Some((mesh_id, hash, Arc::clone(&arc)));
    Some(arc)
}

fn mesh_bounds(positions: &[[f32; 3]], mesh: &MeshAsset) -> (Vec3, f32, f32) {
    if positions.is_empty() {
        let c = Vec3::from_array(mesh.bounds_center);
        let r = mesh.bounds_radius.max(0.5);
        return (c, c.y - r, r);
    }
    let mut min_p = Vec3::splat(f32::INFINITY);
    let mut max_p = Vec3::splat(f32::NEG_INFINITY);
    for &p in positions {
        let v = Vec3::from_array(p);
        min_p = min_p.min(v);
        max_p = max_p.max(v);
    }
    let center = (min_p + max_p) * 0.5;
    let mut r2 = 0.0f32;
    for &p in positions {
        r2 = r2.max(Vec3::from_array(p).distance_squared(center));
    }
    (center, min_p.y, r2.sqrt().max(0.15))
}

fn preview_plane() -> MeshAsset {
    let mut m = MeshAsset {
        name: "preview_plane".into(),
        positions: vec![
            [-0.65, -0.65, 0.0],
            [0.65, -0.65, 0.0],
            [0.65, 0.65, 0.0],
            [-0.65, 0.65, 0.0],
        ],
        normals: vec![[0.0, 0.0, 1.0]; 4],
        uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0]],
        joints: Vec::new(),
        weights: Vec::new(),
        indices: vec![0, 1, 2, 0, 2, 3],
        bounds_center: [0.0; 3],
        bounds_radius: 0.92,
        flags: crate::MeshFlags::NONE,
        bake_surface: None,
    };
    m.compute_bounds();
    m
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renders_mesh_material_texture_and_skeleton_previews_with_non_uniform_pixels() {
        let reg = AssetRegistry::new();
        let tex = reg.insert_named_from_path(
            "test/checker",
            "assets/checker.png",
            TextureAsset::new(
                "checker",
                4,
                4,
                true,
                (0..16)
                    .flat_map(|i| {
                        let v = if ((i % 4) + (i / 4)) % 2 == 0 { 240 } else { 40 };
                        [v, 180, 60, 255]
                    })
                    .collect(),
            ),
        );
        let mat = reg.insert_named(
            "test/mat",
            MaterialAsset {
                name: "CheckerPbr".into(),
                albedo_tex: Some(tex),
                roughness: 0.35,
                metallic: 0.2,
                ..Default::default()
            },
        );
        let mesh = reg.insert_named("test/cube", primitives::unit_cube());
        let skel = reg.insert_named(
            "test/skel",
            SkeletonAsset {
                name: "MiniRig".into(),
                joint_names: vec!["Root".into(), "Spine".into(), "Head".into()],
                parents: vec![None, Some(0), Some(1)],
                inverse_bind_matrices: vec![
                    Mat4::IDENTITY,
                    Mat4::from_translation(Vec3::new(0.0, -1.0, 0.0)),
                    Mat4::from_translation(Vec3::new(0.0, -1.8, 0.0)),
                ],
                bind_local_transforms: vec![
                    Mat4::IDENTITY,
                    Mat4::from_translation(Vec3::new(0.0, 1.0, 0.0)),
                    Mat4::from_translation(Vec3::new(0.0, 0.8, 0.0)),
                ],
            },
        );

        let mp = render_mesh_preview(
            &reg,
            mesh.id,
            Some(mat.id),
            None,
            160,
            120,
            PreviewCamera::default(),
            AssetPreviewMode::Shaded,
            PreviewLightPreset::Studio,
            true,
        )
        .unwrap();
        assert_eq!(mp.bgra8.len(), 160 * 120 * 4);
        assert!(mp.bgra8.chunks_exact(4).any(|p| p != &mp.bgra8[..4]));
        // Center pixel of a centered single-sided unit cube must be shaded (front face visible, not culled!).
        let center_idx = (60 * 160 + 80) * 4;
        let bg_px = &mp.bgra8[0..4];
        assert_ne!(
            &mp.bgra8[center_idx..center_idx + 4],
            bg_px,
            "front-facing cube center pixel was unexpectedly culled"
        );

        let matp = render_material_preview(
            &reg,
            mat.id,
            160,
            120,
            PreviewCamera::default(),
            MaterialShapeMode::Sphere,
            AssetPreviewMode::Wireframe,
            PreviewLightPreset::Outdoor,
            true,
        )
        .unwrap();
        assert_eq!(matp.bgra8.len(), 160 * 120 * 4);

        let tp = render_texture_preview(&reg, tex.id, 128, 128, TextureChannelMode::Rgba).unwrap();
        assert_eq!(tp.bgra8.len(), 128 * 128 * 4);

        let sp = render_skeleton_preview(
            &reg,
            skel.id,
            160,
            120,
            PreviewCamera::default(),
            PreviewLightPreset::Studio,
            true,
        )
        .unwrap();
        assert_eq!(sp.bgra8.len(), 160 * 120 * 4);
        assert_eq!(
            reg.record::<TextureAsset>(tex.id).unwrap().source_path.as_deref(),
            Some(Path::new("assets/checker.png"))
        );
    }
}
