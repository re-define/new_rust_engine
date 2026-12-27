mod material;
mod mesh;
#[cfg(test)]
mod tests;
mod texture;

pub use material::{
    GpuWorldSurfaceParams, MaterialAsset, MaterialFlags, MaterialSchemaRegistry, ShadingModel,
    material_schema_registry,
};
pub use mesh::{
    ColliderShape, GpuSkinVertex, GpuVertex, MeshAsset, MeshCpuRetention, MeshFlags,
    PhysicsProxyAsset, SkeletonAsset, pack_oct_normal_snorm16x2, pack_skin_vertex,
    unpack_oct_normal_snorm16x2,
};
pub use texture::TextureAsset;
