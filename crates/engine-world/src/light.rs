//! Light as Entity: all 7 physical light kinds matching Citadel's lighting stack.
//! Finite lights live in spatial chunks (supporting streaming & cross-chunk movement when `MOVABLE`);
//! infinite lights (`Directional`, `Hemisphere`) live in the persistent layer.

use engine_assets::{IesProfileAsset, TextureAsset};
use engine_core::AssetHandle;
use glam::{Quat, Vec3};
use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum LightKind {
    Directional {
        angular_radius_deg: f32,
        sky_fraction: f32,
    },
    /// `radius == 0.0` is a classic point light; `radius > 0.0` is a sphere area light.
    Point {
        range: f32,
        radius: f32,
    },
    Spot {
        range: f32,
        inner_cone_deg: f32,
        outer_cone_deg: f32,
        radius: f32,
    },
    RectArea {
        width: f32,
        height: f32,
        range: f32,
        two_sided: bool,
    },
    DiskArea {
        radius: f32,
        range: f32,
        two_sided: bool,
    },
    TubeArea {
        length: f32,
        radius: f32,
        range: f32,
    },
    Hemisphere {
        ground_color: [f32; 3],
    },
}

impl LightKind {
    #[inline]
    pub fn is_infinite(&self) -> bool {
        matches!(self, Self::Directional { .. } | Self::Hemisphere { .. })
    }

    #[inline]
    pub fn range(&self) -> f32 {
        match *self {
            Self::Point { range, .. }
            | Self::Spot { range, .. }
            | Self::RectArea { range, .. }
            | Self::DiskArea { range, .. }
            | Self::TubeArea { range, .. } => range,
            Self::Directional { .. } | Self::Hemisphere { .. } => 0.0,
        }
    }

    #[inline]
    pub fn type_code(&self) -> u32 {
        match self {
            Self::Directional { .. } => 0,
            Self::Point { .. } => 1,
            Self::Spot { .. } => 2,
            Self::RectArea { .. } => 3,
            Self::DiskArea { .. } => 4,
            Self::TubeArea { .. } => 5,
            Self::Hemisphere { .. } => 6,
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub struct LightComponent {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    pub ies_profile: Option<AssetHandle<IesProfileAsset>>,
    pub cookie_tex: Option<AssetHandle<TextureAsset>>,
}

impl LightComponent {
    pub fn directional(color: [f32; 3], intensity: f32, angular_radius_deg: f32, sky_fraction: f32) -> Self {
        Self {
            kind: LightKind::Directional {
                angular_radius_deg,
                sky_fraction,
            },
            color,
            intensity,
            ies_profile: None,
            cookie_tex: None,
        }
    }

    pub fn point(color: [f32; 3], intensity: f32, range: f32, radius: f32) -> Self {
        Self {
            kind: LightKind::Point { range, radius },
            color,
            intensity,
            ies_profile: None,
            cookie_tex: None,
        }
    }

    /// Build a rotation whose `-Z` forward axis aims along `direction` (matching Citadel Light::aiming).
    pub fn aiming_rotation(direction: Vec3) -> Quat {
        let dir = direction.normalize_or_zero();
        if dir.length_squared() < 1e-6 {
            return Quat::IDENTITY;
        }
        Quat::from_rotation_arc(Vec3::NEG_Z, dir)
    }
}
