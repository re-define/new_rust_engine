//! Shared ray-hit surface binding & KHR triangle attribute header layouts.

use super::RayMaterial;
use bytemuck::{Pod, Zeroable};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Attribute {
    normal: u32,
    uv: [f32; 2],
}

impl Attribute {
    pub(super) fn new(normal: u32, uv: [f32; 2]) -> Self {
        Self { normal, uv }
    }
}

/// Shared with `RayGeometry` in `shaders/raytracing/ray_coverage.slang` (32 B = exact half cache line).
/// - Mode 2 (`clusters == 0`): Standard KHR triangle BLAS (`uint32` indices, `[Attribute]` at `topology`).
/// - Mode 3 (`clusters > 0`): Unified `.ndag` Deformed MegaGeometry (`DeformedClusterMeta*` at `indices`,
///   32 B `DeformedVertex*` at `positions`).
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Header {
    pub(super) indices: u64,
    pub(super) positions: u64,
    pub(super) topology: u64,
    pub(super) clusters: u32,
    pub(super) vertices: u32,
}
const _: () = assert!(size_of::<Header>() == 32 && size_of::<Attribute>() == 12);

#[derive(Clone, Copy)]
pub(super) struct Blas {
    pub(super) address: u64,
    pub(super) data: u64,
}

#[derive(Clone, Copy)]
pub(super) struct Surface {
    pub(super) material: RayMaterial,
    pub(super) tint: u32,
    pub(super) casts: bool,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Binding {
    pub(super) batch: u64,
    pub(super) material: u32,
    pub(super) tint: u32,
}
