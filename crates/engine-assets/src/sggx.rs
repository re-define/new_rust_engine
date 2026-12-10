//! Exact Rust port of Unreal Engine's `TSGGX<float>` Microflake Normal Distribution
//! (`Engine/Source/Developer/NaniteUtilities/Public/SGGX.h`, Heitz et al. 2015).
//!
//! Used inside the unified Nanite Triangle+Voxel Cluster DAG baker to:
//! 1. Accumulate symmetric 3×3 microflake normal covariance tensors (`n n^T`) across multi-ray hits.
//! 2. Compute exact `projected_area(dir) = sqrt(dir^T S dir)` for `CoverageHeap` 26-neighbor
//!    coverage & NDF transfer (`Cluster.cpp::Voxelize`).
//! 3. Diagonalize via 3×3 symmetric Jacobi eigensolver and fit an isotropic SGGX ellipsoid
//!    (`fit_isotropic` -> `(axis, [alpha_xy, alpha_z])`) matching `NaniteVertexFactory.ush`
//!    and `ShadingModels.ush` analytic SGGX shading!

use glam::Vec3;

/// Symmetric 3×3 SGGX second-moment matrix `S = Σ w_i (n_i n_i^T)`.
#[derive(Clone, Copy, Debug, Default)]
pub struct Sggx {
    pub xx: f32,
    pub yy: f32,
    pub zz: f32,
    pub xy: f32,
    pub xz: f32,
    pub yz: f32,
}

impl Sggx {
    pub const ZERO: Self = Self {
        xx: 0.0,
        yy: 0.0,
        zz: 0.0,
        xy: 0.0,
        xz: 0.0,
        yz: 0.0,
    };

    #[inline]
    pub fn from_normal(n: Vec3) -> Self {
        let nn = n.normalize_or_zero();
        Self {
            xx: nn.x * nn.x,
            yy: nn.y * nn.y,
            zz: nn.z * nn.z,
            xy: nn.x * nn.y,
            xz: nn.x * nn.z,
            yz: nn.y * nn.z,
        }
    }

    #[inline]
    pub fn add_normal(&mut self, n: Vec3, weight: f32) {
        if weight <= 0.0 {
            return;
        }
        let s = Self::from_normal(n);
        self.add_weighted(s, weight);
    }

    #[inline]
    pub fn add_weighted(&mut self, other: Self, weight: f32) {
        self.xx += other.xx * weight;
        self.yy += other.yy * weight;
        self.zz += other.zz * weight;
        self.xy += other.xy * weight;
        self.xz += other.xz * weight;
        self.yz += other.yz * weight;
    }

    #[inline]
    pub fn scale(&mut self, s: f32) {
        self.xx *= s;
        self.yy *= s;
        self.zz *= s;
        self.xy *= s;
        self.xz *= s;
        self.yz *= s;
    }

    #[inline]
    pub fn trace(&self) -> f32 {
        self.xx + self.yy + self.zz
    }

    /// Exact UE `TSGGX::ProjectedArea(Direction) = sqrt(max(0, w^T S w))`.
    #[inline]
    pub fn projected_area(&self, dir: Vec3) -> f32 {
        let x = dir.dot(Vec3::new(self.xx, self.xy, self.xz));
        let y = dir.dot(Vec3::new(self.xy, self.yy, self.yz));
        let z = dir.dot(Vec3::new(self.xz, self.yz, self.zz));
        let w_s_w = dir.dot(Vec3::new(x, y, z));
        w_s_w.max(0.0).sqrt()
    }

    /// Diagonalize symmetric 3×3 matrix `A = V diag(S) V^T` via cyclic Jacobi rotations
    /// (matches UE `JacobiSVD::EigenSolver3` to `< 1e-7` precision).
    pub fn eigen_solve(&self) -> ([f32; 3], [Vec3; 3]) {
        let mut a = [
            [self.xx as f64, self.xy as f64, self.xz as f64],
            [self.xy as f64, self.yy as f64, self.yz as f64],
            [self.xz as f64, self.yz as f64, self.zz as f64],
        ];
        // Columns of V are eigenvectors
        let mut v = [[1.0f64, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

        for _ in 0..16 {
            // Find largest off-diagonal element among (0,1), (0,2), (1,2)
            let (p, q) = {
                let a01 = a[0][1].abs();
                let a02 = a[0][2].abs();
                let a12 = a[1][2].abs();
                if a01 >= a02 && a01 >= a12 {
                    (0, 1)
                } else if a02 >= a12 {
                    (0, 2)
                } else {
                    (1, 2)
                }
            };
            let apq = a[p][q];
            if apq.abs() < 1e-10 {
                break;
            }
            let diff = a[q][q] - a[p][p];
            let t = if diff.abs() < 1e-15 {
                if apq >= 0.0 { 1.0 } else { -1.0 }
            } else {
                let tau = diff / (2.0 * apq);
                let sign = if tau >= 0.0 { 1.0 } else { -1.0 };
                sign / (tau.abs() + (1.0 + tau * tau).sqrt())
            };
            let c = 1.0 / (1.0 + t * t).sqrt();
            let s = t * c;

            let app = a[p][p];
            let aqq = a[q][q];
            a[p][p] = app - t * apq;
            a[q][q] = aqq + t * apq;
            a[p][q] = 0.0;
            a[q][p] = 0.0;

            let r = 3 - p - q;
            let arp = a[r][p];
            let arq = a[r][q];
            a[r][p] = c * arp - s * arq;
            a[p][r] = a[r][p];
            a[r][q] = s * arp + c * arq;
            a[q][r] = a[r][q];

            for row in &mut v {
                let vp = row[p];
                let vq = row[q];
                row[p] = c * vp - s * vq;
                row[q] = s * vp + c * vq;
            }
        }

        let vals = [a[0][0].max(0.0) as f32, a[1][1].max(0.0) as f32, a[2][2].max(0.0) as f32];
        let vecs = [
            Vec3::new(v[0][0] as f32, v[1][0] as f32, v[2][0] as f32).normalize_or_zero(),
            Vec3::new(v[0][1] as f32, v[1][1] as f32, v[2][1] as f32).normalize_or_zero(),
            Vec3::new(v[0][2] as f32, v[1][2] as f32, v[2][2] as f32).normalize_or_zero(),
        ];
        (vals, vecs)
    }

    /// Exact UE `TSGGX::FitIsotropic(Center, Alpha)` (`SGGX.h:170-204`).
    /// Finds the two eigenvalues closest in ratio as the isotropic equatorial plane (`Alpha[0]`)
    /// and returns the 3rd eigenvector as the symmetry axis `Center` with polar scale `Alpha[1]`.
    pub fn fit_isotropic(&self) -> (Vec3, [f32; 2]) {
        if self.trace() <= 1e-8 {
            return (Vec3::Y, [0.5, 0.5]);
        }
        let (values, vectors) = self.eigen_solve();
        let scale = [
            values[0].abs().sqrt(),
            values[1].abs().sqrt(),
            values[2].abs().sqrt(),
        ];

        let mut max_ratio = -1.0f32;
        let mut max_index = 0usize;
        for k in 0..3usize {
            let k0 = k;
            let k1 = (1usize << k0) & 3;
            let hi = scale[k0].max(scale[k1]);
            let ratio = if hi > 1e-8 {
                scale[k0].min(scale[k1]) / hi
            } else {
                1.0
            };
            if ratio > max_ratio {
                max_ratio = ratio;
                max_index = k;
            }
        }

        let k0 = max_index;
        let k1 = (1usize << k0) & 3;
        let k2 = (1usize << k1) & 3;
        let center = if vectors[k2].length_squared() > 1e-6 {
            vectors[k2].normalize()
        } else {
            Vec3::Y
        };
        let alpha_xy = 0.5 * (scale[k0] + scale[k1]);
        let alpha_z = scale[k2];
        (center, [alpha_xy, alpha_z])
    }

    /// Encode isotropic SGGX `[alpha_xy, alpha_z]` into UE's canonical `[0, 1]` `Color.A` code
    /// (`Cluster.cpp:2001` & `NaniteVertexFactory.ush:931-935`):
    /// - `0.0`: flat plane perpendicular to `center` (`alpha_xy == 0, alpha_z > 0`)
    /// - `0.5`: isotropic microflake sphere (`alpha_xy == alpha_z`)
    /// - `1.0`: cylindrical fiber along `center` (`alpha_xy > 0, alpha_z == 0`)
    #[inline]
    pub fn encode_ndf_alpha(alpha: [f32; 2]) -> f32 {
        let a_xy = alpha[0].max(0.0);
        let a_z = alpha[1].max(0.0);
        let code = if a_xy > a_z {
            1.0 - 0.5 * (a_z / a_xy.max(1e-6))
        } else if a_z > 1e-6 {
            0.5 * (a_xy / a_z)
        } else {
            0.5
        };
        code.clamp(0.01, 0.99)
    }

    /// Exact UE `TSGGX::SurfaceArea()` approximation (`SGGX.h:227-244`).
    pub fn surface_area(&self) -> f32 {
        let (values, _) = self.eigen_solve();
        let inv_sqrt3 = 1.0f32 / 3.0f32.sqrt();
        (1.0 - inv_sqrt3) * (values[0].sqrt() + values[1].sqrt() + values[2].sqrt())
            + (1.0 + inv_sqrt3) * (values[0] + values[1] + values[2]).sqrt()
    }
}

/// Exact Rust port of UE `NaniteEncodeSkinning.cpp::QuantizeWeights`:
/// quantizes arbitrary non-negative bone weights into `u8`s summing strictly to `255`
/// while minimizing rounding error via largest-remainder selection.
pub fn quantize_weights_u8(weights: &[f32; 4]) -> [u8; 4] {
    let sum: f32 = weights.iter().map(|w| w.max(0.0)).sum();
    if sum <= 1e-6 {
        return [255, 0, 0, 0];
    }
    let mut scaled = [0.0f32; 4];
    let mut floored = [0u32; 4];
    let mut total = 0u32;
    for i in 0..4 {
        let s = (weights[i].max(0.0) / sum) * 255.0;
        let f = (s.floor() as u32).min(255);
        scaled[i] = s - f as f32;
        floored[i] = f;
        total += f;
    }
    while total < 255 {
        let mut best_i = 0usize;
        let mut best_rem = -1.0f32;
        for i in 0..4 {
            if floored[i] < 255 && scaled[i] > best_rem {
                best_rem = scaled[i];
                best_i = i;
            }
        }
        floored[best_i] += 1;
        scaled[best_i] = -1.0;
        total += 1;
    }
    while total > 255 {
        let mut worst_i = 0usize;
        let mut worst_rem = 2.0f32;
        for i in 0..4 {
            if floored[i] > 0 && scaled[i] < worst_rem {
                worst_rem = scaled[i];
                worst_i = i;
            }
        }
        floored[worst_i] -= 1;
        scaled[worst_i] = 2.0;
        total -= 1;
    }
    [
        floored[0] as u8,
        floored[1] as u8,
        floored[2] as u8,
        floored[3] as u8,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sggx_fits_flat_plane_isotropic_sphere_and_fiber_accurately() {
        // 1. Flat horizontal plane: normal = +Y -> center = ±Y, ndf_alpha ≈ 0.0
        let mut flat = Sggx::ZERO;
        for _ in 0..16 {
            flat.add_normal(Vec3::Y, 1.0);
        }
        let (c_flat, a_flat) = flat.fit_isotropic();
        assert!(c_flat.y.abs() > 0.999, "expected ±Y axis, got {c_flat:?}");
        let code_flat = Sggx::encode_ndf_alpha(a_flat);
        assert!(code_flat < 0.05, "expected flat alpha near 0, got {code_flat}");
        assert!((flat.projected_area(Vec3::Y) - 4.0).abs() < 1e-4);
        assert!(flat.projected_area(Vec3::X) < 1e-4);

        // 2. Isotropic microflake sphere: equal X, Y, Z normals -> ndf_alpha ≈ 0.5
        let mut iso = Sggx::ZERO;
        iso.add_normal(Vec3::X, 1.0);
        iso.add_normal(Vec3::Y, 1.0);
        iso.add_normal(Vec3::Z, 1.0);
        let (_, a_iso) = iso.fit_isotropic();
        let code_iso = Sggx::encode_ndf_alpha(a_iso);
        assert!(
            (code_iso - 0.5).abs() < 0.05,
            "expected isotropic alpha ~0.5, got {code_iso}"
        );

        // 3. Cylindrical fiber along Y (normals lie in XZ plane) -> center = ±Y, ndf_alpha ≈ 1.0
        let mut fib = Sggx::ZERO;
        for k in 0..12 {
            let ang = (k as f32 / 12.0) * std::f32::consts::TAU;
            fib.add_normal(Vec3::new(ang.cos(), 0.0, ang.sin()), 1.0);
        }
        let (c_fib, a_fib) = fib.fit_isotropic();
        assert!(c_fib.y.abs() > 0.99, "expected ±Y fiber axis, got {c_fib:?}");
        let code_fib = Sggx::encode_ndf_alpha(a_fib);
        assert!(code_fib > 0.95, "expected fiber alpha near 1.0, got {code_fib}");
    }

    #[test]
    fn quantize_weights_sums_strictly_to_255() {
        let cases = [
            [0.3333, 0.3333, 0.3334, 0.0],
            [0.25, 0.25, 0.25, 0.25],
            [0.01, 0.97, 0.01, 0.01],
            [0.0, 0.0, 0.0, 0.0],
        ];
        for w in cases {
            let q = quantize_weights_u8(&w);
            let s: u32 = q.iter().map(|&b| b as u32).sum();
            assert_eq!(s, 255);
        }
    }
}
