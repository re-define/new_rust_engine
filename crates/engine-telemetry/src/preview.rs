//! Backend-independent asset preview camera/shading/channel mode enums shared across
//! `engine-assets` (CPU preview renderer), `engine-telemetry` (UI handoff), and `engine-ui`.

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AssetPreviewMode {
    #[default]
    Shaded,
    Wireframe,
    Normals,
    Albedo,
    UvChecker,
}

impl AssetPreviewMode {
    pub const ALL: [Self; 5] = [
        Self::Shaded,
        Self::Wireframe,
        Self::Normals,
        Self::Albedo,
        Self::UvChecker,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Shaded => "Shaded",
            Self::Wireframe => "Wire",
            Self::Normals => "Normals",
            Self::Albedo => "Albedo",
            Self::UvChecker => "UV",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum PreviewLightPreset {
    #[default]
    Studio,
    Outdoor,
    WarmKey,
    Rim,
}

impl PreviewLightPreset {
    pub const ALL: [Self; 4] = [Self::Studio, Self::Outdoor, Self::WarmKey, Self::Rim];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Studio => "Studio",
            Self::Outdoor => "Outdoor",
            Self::WarmKey => "Warm",
            Self::Rim => "Rim",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TextureChannelMode {
    #[default]
    Rgba,
    Rgb,
    Alpha,
    Red,
    Green,
    Blue,
}

impl TextureChannelMode {
    pub const ALL: [Self; 6] = [
        Self::Rgba,
        Self::Rgb,
        Self::Alpha,
        Self::Red,
        Self::Green,
        Self::Blue,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Rgba => "RGBA",
            Self::Rgb => "RGB",
            Self::Alpha => "A",
            Self::Red => "R",
            Self::Green => "G",
            Self::Blue => "B",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MaterialShapeMode {
    #[default]
    Sphere,
    Cube,
    Plane,
}

impl MaterialShapeMode {
    pub const ALL: [Self; 3] = [Self::Sphere, Self::Cube, Self::Plane];

    pub const fn label(self) -> &'static str {
        match self {
            Self::Sphere => "Sphere",
            Self::Cube => "Cube",
            Self::Plane => "Plane",
        }
    }
}
