// One definition for the baker, page budgets, mesh shader and compute rasterizer.
// Local indices are u8. Visibility stores seven bits of triangle ID.
pub const MAX_MESHLET_VERTS: usize = 128;
pub const MAX_MESHLET_TRIS: usize = 128;
pub const MAX_BVH_FANOUT: usize = 8;
const _: () = assert!(MAX_MESHLET_VERTS <= 256 && MAX_MESHLET_TRIS <= 128);
