//! Estimate loop work for software rasterization. For triangle clusters
//! only, bits 2..15 are free (bricks use them for joint masks). The leaf
//! toggle and high 16-bit child page index retain their original meaning.
use crate::types::GpuVertex;
use glam::Vec3;

/// Expected AABB samples per triangle divided by squared cluster diameter.
/// A triangle's area alone misses the empty loops of diagonal slivers. The
/// mean projected box of a line segment of length l under a random orientation
/// is 2*l²/(3*pi). Add the mean projected area of the triangle (half its area).
/// RMS weights isolated long triangles that can keep the entire wave busy.
/// This is a cost hint only, never a visibility predicate.
pub(super) fn triangle_work(verts: &[GpuVertex], tris: &[u32], radius: f32) -> u32 {
    if tris.is_empty() || radius <= 0. {
        return 0;
    }
    let mut squares = 0.;
    for &packed in tris {
        let point = |shift: u32| Vec3::from(verts[((packed >> shift) & 255) as usize].pos);
        let a = point(0);
        let ab = point(8) - a;
        let ac = point(16) - a;
        let longest_sq = ab
            .length_squared()
            .max(ac.length_squared())
            .max((ac - ab).length_squared());
        let samples =
            longest_sq * (2. / (3. * std::f32::consts::PI)) + 0.25 * ab.cross(ac).length();
        squares += samples * samples;
    }
    let normalized = (squares / tris.len() as f32).sqrt() / (4. * radius * radius);
    ((normalized.clamp(0., 1.) * 16383.).round() as u32) << 2
}

#[cfg(test)]
mod tests {
    use super::*;
    use bytemuck::Zeroable;
    #[test]
    fn hints_distinguish_slivers_and_are_scale_invariant() {
        let cost = |scale: f32, x: f32, y: f32| {
            let mut v = [GpuVertex::zeroed(); 3];
            v[1].pos = [x * scale, 0., 0.];
            v[2].pos = [0., y * scale, 0.];
            triangle_work(&v, &[0x020100], scale)
        };
        let tiny = cost(1., 0.1, 0.1);
        let line = cost(1., 1., 0.01);
        let broad = cost(1., 1., 1.);
        assert!(tiny < line && line < broad);
        assert_eq!(line, cost(16., 1., 0.01));
        for bits in [tiny, line, broad] {
            assert_eq!(bits & 0xffff0003, 0);
        }
    }
}
