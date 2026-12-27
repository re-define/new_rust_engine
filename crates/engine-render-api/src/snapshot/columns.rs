//! Dense, read-only render archetype. Column slices are the iteration API for
//! material, visibility, skin and ray systems. A joined item is two machine words.
use super::reuse_vec;
use engine_assets::{ClusterGeometryComponent, MaterialKey, MeshAsset};
use engine_core::{AssetHandle, AssetId, EntityId};
use glam::{DVec3, Mat3, Mat4, Quat, Vec3};
use std::ops::Range;

#[derive(Clone, Copy, Debug)]
pub struct RenderGeometry {
    pub mesh: AssetHandle<MeshAsset>,
    pub assembly: AssetId,
    pub policy: ClusterGeometryComponent,
    pub cast_shadow: bool,
    pub wind: bool,
    /// Zero is opaque. Other values use the GPU scene's shared coverage mask.
    pub coverage: u8,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderSurface {
    pub material: MaterialKey,
    pub tint: [f32; 4],
}

#[derive(Clone, Copy, Debug)]
pub struct RenderTransform {
    pub position: DVec3,
    pub rotation_scale: Mat3,
}

const _: () = assert!(std::mem::size_of::<RenderTransform>() == 64);

impl RenderTransform {
    #[inline]
    pub fn scale_rotation_mat3(scale: Vec3, rotation: Quat) -> Mat3 {
        let r = Mat3::from_quat(rotation);
        Mat3::from_cols(r.x_axis * scale.x, r.y_axis * scale.y, r.z_axis * scale.z)
    }

    #[inline]
    pub fn model_at(&self, origin: DVec3) -> Mat4 {
        Mat4::from_cols(
            self.rotation_scale.x_axis.extend(0.0),
            self.rotation_scale.y_axis.extend(0.0),
            self.rotation_scale.z_axis.extend(0.0),
            (self.position - origin).as_vec3().extend(1.0),
        )
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RenderMotion {
    pub previous: RenderTransform,
    pub valid: bool,
    pub dynamic: bool,
}

#[derive(Clone, Copy, Debug)]
pub struct RenderBounds {
    pub center: DVec3,
    pub radius: f32,
}

impl RenderBounds {
    pub fn center_at(&self, origin: DVec3) -> Vec3 {
        (self.center - origin).as_vec3()
    }
}

#[derive(Clone, Copy, Debug)]
pub struct RenderSkin {
    pub offset: u32,
    pub previous: u32,
    pub count: u32,
}

#[derive(Clone, Default, Debug)]
pub struct RenderColumns {
    pub entities: Vec<EntityId>,
    pub geometry: Vec<RenderGeometry>,
    pub surfaces: Vec<RenderSurface>,
    pub transforms: Vec<RenderTransform>,
    pub bounds: Vec<RenderBounds>,
    pub skins: Vec<RenderSkin>,
    pub history: Vec<RenderMotion>,
}

#[derive(Clone, Copy)]
pub struct RenderView<'a> {
    pub entities: &'a [EntityId],
    pub geometry: &'a [RenderGeometry],
    pub surfaces: &'a [RenderSurface],
    pub transforms: &'a [RenderTransform],
    pub bounds: &'a [RenderBounds],
    pub skins: &'a [RenderSkin],
    /// Static pages have no history allocation. Previous and current are equal.
    pub history: Option<&'a [RenderMotion]>,
}

impl RenderColumns {
    pub fn reuse(self, n: usize) -> Self {
        Self {
            entities: reuse_vec(self.entities, n),
            geometry: reuse_vec(self.geometry, n),
            surfaces: reuse_vec(self.surfaces, n),
            transforms: reuse_vec(self.transforms, n),
            bounds: reuse_vec(self.bounds, n),
            skins: reuse_vec(self.skins, n),
            history: reuse_vec(self.history, n),
        }
    }

    pub fn len(&self) -> usize {
        self.entities.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entities.is_empty()
    }

    pub fn freeze_tail(&mut self, i: usize) -> Self {
        self.history.truncate(i);
        Self {
            entities: self.entities.split_off(i),
            geometry: self.geometry.split_off(i),
            surfaces: self.surfaces.split_off(i),
            transforms: self.transforms.split_off(i),
            bounds: self.bounds.split_off(i),
            skins: self.skins.split_off(i),
            history: Vec::new(),
        }
    }

    pub fn view(&self, r: Range<usize>) -> RenderView<'_> {
        RenderView {
            entities: &self.entities[r.clone()],
            geometry: &self.geometry[r.clone()],
            surfaces: &self.surfaces[r.clone()],
            transforms: &self.transforms[r.clone()],
            bounds: &self.bounds[r.clone()],
            skins: &self.skins[r.clone()],
            history: (!self.history.is_empty()).then(|| &self.history[r]),
        }
    }

    pub fn item(&self, index: usize) -> RenderItem<'_> {
        RenderItem { page: self, index }
    }
}

#[derive(Clone, Copy)]
pub struct RenderItem<'a> {
    page: &'a RenderColumns,
    index: usize,
}

impl<'a> RenderItem<'a> {
    pub fn entity(self) -> EntityId {
        self.page.entities[self.index]
    }
    pub fn geometry(self) -> &'a RenderGeometry {
        &self.page.geometry[self.index]
    }
    pub fn surface(self) -> &'a RenderSurface {
        &self.page.surfaces[self.index]
    }
    pub fn transform(self) -> &'a RenderTransform {
        &self.page.transforms[self.index]
    }
    pub fn bounds(self) -> &'a RenderBounds {
        &self.page.bounds[self.index]
    }
    pub fn skin(self) -> &'a RenderSkin {
        &self.page.skins[self.index]
    }
    pub fn motion(self) -> Option<&'a RenderMotion> {
        self.page.history.get(self.index)
    }
    pub fn motion_valid(self) -> bool {
        self.motion().is_none_or(|h| h.valid)
    }
    pub fn dynamic(self) -> bool {
        self.motion().is_some_and(|h| h.dynamic)
    }
    pub fn model_at(self, origin: DVec3) -> Mat4 {
        self.transform().model_at(origin)
    }
    pub fn previous_model_at(self, origin: DVec3) -> Mat4 {
        self.motion()
            .map_or_else(|| self.model_at(origin), |h| h.previous.model_at(origin))
    }
    pub fn bounds_center_at(self, origin: DVec3) -> Vec3 {
        self.bounds().center_at(origin)
    }
}
