//! Extensible type-erased `AssetRegistry`, dedicated asynchronous 64 KiB `DiskIoService`,
//! and native loaders for `.clod` v2 virtual geometry archives, `.pages`/`.index` packages,
//! glTF 2.0 rigged characters/scenes, HDR/LDR textures, and procedural primitives.

pub mod clod;
pub mod gltf_loader;
pub mod io_service;
pub mod primitives;
pub mod registry;
pub mod types;

pub use clod::{ClodArchive, ClodPagingMeta, ClodPlantBone, ClodPlantData, ClodStreams, load_clod_v2};
pub use gltf_loader::{GltfSceneData, load_gltf_scene};
pub use io_service::{DiskIoService, PageReadCompleted, PageReadRequest, PageTarget, PAGE_BYTES, crc32};
pub use registry::{Asset, AssetRegistry, AssetState};
pub use types::{
    ColliderShape, IesProfileAsset, MaterialAsset, MeshAsset, OutlineMode, PhysicsProxyAsset,
    ShadingModel, SkeletonAsset, TextureAsset,
};
