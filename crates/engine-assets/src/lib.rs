//! Extensible type-erased `AssetRegistry`, paged `.ndag` v13 virtual geometry,
//! `.vtex` v5 virtual texture archives, glTF 2.0 rigged characters/scenes,
//! HDR/LDR textures, and procedural primitives.

mod appearance;
pub use appearance::BakeSurface;
pub mod assembly;
pub mod bcn;
mod cache;
mod coverage;
pub use coverage::{CoverageProxy, bake_coverage_pair};
pub mod dag_bvh;
pub mod dag_paging;
pub mod foliage;
pub mod gltf_loader;
mod material;
pub mod material_graph;
pub use material::{MaterialKey, MaterialParameters, TextureBinding, TextureSet};
pub use material_graph::{MaterialGraph, OpticalLayers, SurfaceProgram};
pub mod preview;
pub mod primitives;
pub mod registry;
pub mod sggx;
pub mod static_page;
pub mod types;

pub use assembly::{AssemblyPartPlacement, NaniteAssemblyAsset, NaniteAssemblyPart};
pub use bcn::{
    CompressedFormat, CompressedMipLevel, CompressedTexture, SVT_MAX_DIMENSION, SVT_TILE_BORDER,
    SVT_TILE_INNER, SVT_TILE_STRIDE, SvtMipDesc, SvtTiledData, TextureBake, TextureUsage,
    TileBlock, VTEX_MAGIC, VTEX_VERSION, compress_rgba8_to_bc5, compress_rgba8_to_bc7,
    encode_bc5_block, encode_bc7_mode6_block, generate_rgba8_mip_chain, linear_to_srgb_u8,
    load_or_compress_texture,
};
pub use cache::ArchiveDirs;
pub use crc32fast::hash as crc32;
pub use dag_bvh::{
    BakedClusterDag, DAG_BINARY_MAGIC, GpuBvhNode, GpuClusterGroup, GpuMeshlet, GpuVoxelBrick,
    GpuVoxelCell, MAX_BRICKS_PER_VOXEL_CLUSTER, MAX_BVH_FANOUT, MAX_CLUSTER_BONE_INFLUENCES,
    MAX_MESHLET_TRIS, MAX_MESHLET_VERTS, MESHLET_FLAG_VOXEL_BRICKS, bake_mesh_dag_bvh,
    is_dag_eligible_mesh, is_voxel_dag_mesh,
};
pub use dag_paging::{
    CHILD_PAGE_NONE, CLUSTER_INDEX_BITS, CLUSTER_INDEX_MASK, FIXUP_FLAG_INSTALLED, FixupChunk,
    GpuClusterAsset, GpuGeomPageHeader, GpuPagedClusterGroup, GroupFixup, MAX_CLUSTERS_PER_PAGE,
    MESHLET_FLAG_STREAMING_LEAF, NDAG_VERSION, PAGE_FLAG_HAS_SKIN, PAGE_FLAG_HAS_VOXELS,
    PAGE_FLAG_IS_ROOT, PHYS_PAGE_INVALID, PHYS_PAGE_ROOT_BIT, PageStreamingState, PagedClusterDag,
    PagedDagMetadata, ParentFixup, PartFixup, ROOT_PAGE_BYTES, STREAMING_PAGE_BYTES,
    UnpackedPageTriangles, append_page_triangles, compute_paged_dag_hash,
    decode_streaming_page_blob, load_or_bake_paged_dag_metadata, pack_dag_into_pages,
    pack_group_count_and_page, pack_meshlet_flags, pack_page_cluster, paged_dag_cache_filename,
    unpack_group_count_and_page,
};
pub use foliage::{
    FOLIAGE_BONE_COUNT, FOLIAGE_WIND_VARIANTS, evaluate_foliage_wind_palettes,
    evaluate_foliage_wind_palettes_dual, foliage_wind_variant, merge_foliage_wood_canopy,
    skin_foliage_mesh, skin_foliage_mesh_in_bounds,
};
pub use gltf_loader::{GltfSceneData, gltf_dependencies, load_gltf_scene};
pub use registry::{
    Asset, AssetCursor, AssetRecord, AssetRegistry, MeshSnapshot, StreamedMeshLease,
    TypedAssetDelta,
};
pub use sggx::{Sggx, quantize_weights_u8};
pub use static_page::{
    ClusterGeometryComponent, FAST_GEO_PAGE_BIT, FoliageGeometry, GeometryMode,
    RepresentationStats, StaticDirectoryStamp, StaticFrame, StaticOverlap, StaticPage, StaticRow,
    mat4_to_rows3, max_scale, pack_unorm8x4,
};
pub use types::{
    ColliderShape, GpuSkinVertex, GpuVertex, GpuWorldSurfaceParams, MaterialAsset, MaterialFlags,
    MaterialSchemaRegistry, MeshAsset, MeshCpuRetention, MeshFlags, PhysicsProxyAsset,
    ShadingModel, SkeletonAsset, TextureAsset, material_schema_registry, pack_oct_normal_snorm16x2,
    pack_skin_vertex,
};
