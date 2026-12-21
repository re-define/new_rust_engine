//! CommittedClusterID indexes the build's full template stream. PrimitiveIndex
//! restarts at zero for every CLAS. Keep the padded index offsets from that
//! exact stream, including when a character has been partitioned by joint.
use super::*;
use bytemuck::{Pod, Zeroable};
use engine_rhi_vulkan::{MemoryClass, MemoryLocation};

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
pub(super) fn append_attributes(t: &ClusterTemplate, mesh: &MeshAsset, out: &mut Vec<Attribute>) {
    out.extend(t.vertices.iter().map(|&v| {
        let i = v as usize;
        Attribute {
            normal: engine_assets::pack_oct_normal_snorm16x2(
                mesh.normals.get(i).copied().unwrap_or([0., 1., 0.]),
            ),
            uv: mesh.uvs.get(i).copied().unwrap_or_default(),
        }
    }));
}

/// Shared with RayGeometry in shaders/ray_coverage.slang.
/// `topology` points to `[ClusterRange; clusters]` immediately followed by
/// `[Attribute; vertices]`, allowing multiple pose headers to share one
/// immutable asset-level topology/attribute buffer.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Header {
    pub(super) indices: u64,
    pub(super) positions: u64,
    pub(super) dynamic_normals: u64,
    pub(super) topology: u64,
    pub(super) clusters: u32,
    pub(super) vertices: u32,
    pub(super) _pad: [u32; 2],
}
const _: () = assert!(size_of::<Header>() == 48 && size_of::<Attribute>() == 12);

pub(super) fn build_topology_buffer(
    d: &Arc<VulkanDevice>,
    ranges: &[ClusterRange],
    attributes: &[Attribute],
) -> Result<GpuBuffer> {
    let ranges_bytes = bytemuck::cast_slice(ranges);
    let attrs_bytes = bytemuck::cast_slice(attributes);
    let mut data = buffer(
        d,
        "SharedAssetTopologyAttributes",
        (ranges_bytes.len() + attrs_bytes.len()) as u64,
    )?;
    data.write_mapped(0, ranges_bytes)?;
    data.write_mapped(ranges_bytes.len(), attrs_bytes)?;
    Ok(data)
}

pub(super) struct Batch {
    pub(super) geometry: ResidentClusters,
    pub(super) data: GpuBuffer,
}
#[derive(Clone, Copy)]
pub(super) struct Blas {
    pub(super) address: u64,
    pub(super) data: u64,
}
fn buffer(d: &Arc<VulkanDevice>, name: &str, bytes: u64) -> Result<GpuBuffer> {
    GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        bytes,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::CpuToGpu,
    )
}
impl Batch {
    pub(super) fn compile(
        d: &Arc<VulkanDevice>,
        resources: &mut BuildResources,
        input: &GeometryInput,
        attributes: &[Attribute],
        dynamic: Option<&GpuBuffer>,
    ) -> Result<(Self, [AccelerationBuild; 3])> {
        anyhow::ensure!(
            attributes.len() == input.positions.len(),
            "CLAS attributes missing"
        );
        let (geometry, builds) = resources.compile_trusted(d, input, dynamic)?;
        let positions = dynamic
            .or(geometry.positions.as_ref())
            .unwrap()
            .device_address;
        let ranges = bytemuck::cast_slice(&input.clusters);
        let attrs = bytemuck::cast_slice(attributes);
        let mut data = buffer(
            d,
            "CLAS surface attributes",
            (size_of::<Header>() + ranges.len() + attrs.len()) as u64,
        )?;
        let header = Header {
            indices: geometry.indices.device_address,
            positions,
            dynamic_normals: dynamic.map_or(0, |_| positions + input.positions.len() as u64 * 12),
            topology: data.device_address + size_of::<Header>() as u64,
            clusters: input.clusters.len().try_into()?,
            vertices: attributes.len().try_into()?,
            _pad: [0; 2],
        };
        data.write_mapped(0, bytemuck::bytes_of(&header))?;
        data.write_mapped(size_of::<Header>(), ranges)?;
        data.write_mapped(size_of::<Header>() + ranges.len(), attrs)?;
        Ok((Self { geometry, data }, builds))
    }

    pub(super) fn addresses(&self) -> impl ExactSizeIterator<Item = Blas> + '_ {
        self.geometry.bottom_addresses.iter().map(|&address| Blas {
            address,
            data: self.data.device_address,
        })
    }
    pub(super) fn handles(&self) -> impl Iterator<Item = BufferHandle> {
        [self.data.handle, self.geometry.indices.handle]
            .into_iter()
            .chain(self.geometry.positions.iter().map(|p| p.handle))
    }
    pub(super) fn declare(
        &self,
        frame: &mut engine_rhi_vulkan::ResourceFrame,
        site: engine_rhi_vulkan::ResourceSite,
    ) -> Result<()> {
        frame.buffer(self.data.handle, site, false)?;
        self.geometry.declare(frame, site)
    }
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

/// One binding per TLAS instance. Slot zero contains the row count, so even
/// an empty world has a valid header. The BDA never escapes the frame.
/// Storage vectors stay at their high-water length across frames so parallel
/// static emission writes directly into disjoint slices without OS page faults,
/// worker Vec allocations, or redundant main-thread zero-fills.
#[derive(Default)]
pub(super) struct Instances {
    tlas_buf: Vec<RayInstance>,
    rows_buf: Vec<Binding>,
    len: usize,
    // Optional tail of the frame binding buffer. Static pages do not
    // get previous transforms or grow the index column.
    motion: Vec<u32>,
    deltas: Vec<[f32; 12]>,
    pub(super) needs_coverage: bool,
    pub(super) fixed_opaque: bool,
}
impl Instances {
    pub(super) fn new(n: usize) -> Self {
        let mut out = Self::default();
        out.reset(n);
        out
    }

    /// Prepare for a new frame while retaining high-water buffer storage.
    pub(super) fn reset(&mut self, min_cap: usize) {
        self.len = 0;
        if self.tlas_buf.capacity() < min_cap {
            self.tlas_buf.reserve(min_cap - self.tlas_buf.len());
        }
        if self.rows_buf.capacity() < min_cap + 1 {
            self.rows_buf.reserve((min_cap + 1) - self.rows_buf.len());
        }
        if self.rows_buf.is_empty() {
            self.rows_buf.push(Binding::zeroed());
        } else {
            self.rows_buf[0] = Binding::zeroed();
        }
        self.motion.clear();
        self.deltas.clear();
        self.needs_coverage = false;
        self.fixed_opaque = true;
    }

    #[inline]
    pub(super) fn tlas_slice(&self) -> &[RayInstance] {
        &self.tlas_buf[..self.len]
    }

    #[cfg(test)]
    #[inline]
    pub(super) fn rows_slice(&self) -> &[Binding] {
        &self.rows_buf[..self.len + 1]
    }

    pub(super) fn emit_animated(
        &mut self,
        model: Mat4,
        previous: Mat4,
        blas: Blas,
        surface: Surface,
    ) {
        if previous != model && previous.is_finite() {
            // The two translations use the *same* current view origin.
            // A camera move must not contribute to the hit's world velocity.
            self.deltas.push(transform(previous - model));
            self.motion.resize(self.len, 0);
            self.motion.push(self.deltas.len() as u32);
        }
        self.emit(model, blas, surface);
    }

    pub(super) fn emit(&mut self, model: Mat4, blas: Blas, surface: Surface) {
        self.emit_raw(transform(model), blas, surface);
    }

    #[inline]
    pub(super) fn emit_raw(&mut self, xform: [f32; 12], blas: Blas, surface: Surface) {
        let idx = self.len;
        let mask = 2 | u32::from(surface.casts);
        self.needs_coverage |= surface.material.cutout && surface.casts;
        self.fixed_opaque &= !surface.material.cutout && !surface.material.interpreted;
        let inst = RayInstance {
            transform: xform,
            id_and_mask: (idx as u32) | (mask << 24),
            flags: if surface.material.cutout {
                GeometryInstanceFlags::FORCE_NO_OPAQUE.as_raw() << 24
            } else {
                0
            },
            blas: blas.address,
        };
        let bind = Binding {
            batch: blas.data,
            material: surface.material.slot,
            tint: surface.tint,
        };
        if idx < self.tlas_buf.len() {
            self.tlas_buf[idx] = inst;
        } else {
            self.tlas_buf.push(inst);
        }
        let row_idx = idx + 1;
        if row_idx < self.rows_buf.len() {
            self.rows_buf[row_idx] = bind;
        } else {
            self.rows_buf.push(bind);
        }
        self.len = idx + 1;
    }

    /// Reserve `extra` contiguous output slots at the tail of `tlas_buf` and `rows_buf` without
    /// zero-filling previously allocated high-water elements, returning `(base_idx, tlas_out, rows_out)`.
    pub(super) fn reserve_static_tail(
        &mut self,
        extra: usize,
    ) -> (usize, &mut [RayInstance], &mut [Binding]) {
        let base = self.len;
        let end = base + extra;
        if self.tlas_buf.len() < end {
            self.tlas_buf.resize(end, RayInstance::zeroed());
        }
        if self.rows_buf.len() < end + 1 {
            self.rows_buf.resize(end + 1, Binding::zeroed());
        }
        (
            base,
            &mut self.tlas_buf[base..end],
            &mut self.rows_buf[base + 1..end + 1],
        )
    }

    /// Finalize parallel writes into the reserved static tail. When every chunk wrote its full
    /// slot count (zero degenerate transforms), this is O(1) with zero copies. If any chunk
    /// skipped degenerate rows, compacts in-place and renumbers `id_and_mask`.
    pub(super) fn commit_static_tail(
        &mut self,
        base: usize,
        chunks: &[(usize, usize, bool, bool)],
    ) {
        let mut cursor = 0usize;
        let mut needs_renumber = false;
        for &(start_rel, written, cov, fixed) in chunks {
            self.needs_coverage |= cov;
            self.fixed_opaque &= fixed;
            if start_rel != cursor {
                needs_renumber = true;
                if written > 0 {
                    self.tlas_buf
                        .copy_within(base + start_rel..base + start_rel + written, base + cursor);
                    self.rows_buf.copy_within(
                        base + 1 + start_rel..base + 1 + start_rel + written,
                        base + 1 + cursor,
                    );
                }
            }
            cursor += written;
        }
        if needs_renumber {
            for i in 0..cursor {
                let slot = base + i;
                let mask_hi = self.tlas_buf[slot].id_and_mask & 0xff00_0000;
                self.tlas_buf[slot].id_and_mask = (slot as u32) | mask_hi;
            }
        }
        self.len = base + cursor;
    }

    pub(super) fn upload(
        &mut self,
        d: &Arc<VulkanDevice>,
        dst: &mut Option<GpuBuffer>,
    ) -> Result<(u64, BufferHandle)> {
        anyhow::ensure!(self.len <= 1 << 24, "TLAS surface index exceeds 24 bits");
        // [header, bindings, optional 1-based motion indices, affine deltas].
        // Align the three float4 rows in each delta for device access.
        self.motion.resize(self.motion.len().next_multiple_of(4), 0);
        self.rows_buf[0].batch = self.len as u64 | ((self.motion.len() as u64) << 32);
        let bytes = bytemuck::cast_slice(&self.rows_buf[..self.len + 1]);
        let motion = bytemuck::cast_slice::<_, u8>(&self.motion);
        let deltas = bytemuck::cast_slice::<_, u8>(&self.deltas);
        let size = (bytes.len() + motion.len() + deltas.len()) as u64;
        if dst.as_ref().is_none_or(|b| b.size < size) {
            *dst = Some(buffer(
                d,
                "TLAS surface bindings",
                size.next_power_of_two(),
            )?);
        }
        let b = dst.as_mut().unwrap();
        b.write_mapped(0, bytes)?;
        if !motion.is_empty() {
            b.write_mapped(bytes.len(), motion)?;
            b.write_mapped(bytes.len() + motion.len(), deltas)?;
        }
        Ok((b.device_address, b.handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn hit_motion_is_sparse_and_uses_the_current_origin() {
        let mut table = Instances::new(5);
        let b = Blas {
            address: 9,
            data: 7,
        };
        let surface = Surface {
            material: RayMaterial {
                slot: 5,
                cutout: false,
                interpreted: false,
            },
            casts: true,
            tint: 0,
        };
        let now = Mat4::from_translation(glam::Vec3::new(1., 3., -4.));
        let prev =
            Mat4::from_translation(glam::Vec3::new(5., 2., -5.)) * Mat4::from_rotation_y(0.5);
        table.emit(now, b, surface);
        table.emit_animated(now, prev, b, surface);
        table.emit_animated(now, now, b, surface);
        table.emit_animated(prev, now, b, surface);
        table.emit(now, b, surface);
        assert_eq!(table.motion, [0, 1, 0, 2]);
        assert_eq!(table.deltas.len(), 2);
        let p = glam::Vec3::new(1., 2., 3.);
        let d = table.deltas[0];
        let row = |i: usize| glam::Vec4::from_slice(&d[i * 4..]).dot(p.extend(1.));
        let actual = glam::Vec3::new(row(0), row(1), row(2));
        let expected = prev.transform_point3(p) - now.transform_point3(p);
        assert!(actual.abs_diff_eq(expected, 1e-6));
    }
    #[test]
    fn common_hit_variant_requires_every_surface_even_non_casters_to_be_fixed_and_opaque() {
        let b = Blas {
            address: 42,
            data: 27,
        };
        for (cutout, interpreted) in [(true, false), (false, true), (false, false)] {
            let mut instances = Instances::new(2);
            let mut surface = Surface {
                material: RayMaterial::default(),
                tint: u32::MAX,
                casts: false,
            };
            instances.emit(Mat4::IDENTITY, b, surface);
            assert!(instances.fixed_opaque);
            surface.material = RayMaterial {
                slot: 2,
                cutout,
                interpreted,
            };
            instances.emit(Mat4::IDENTITY, b, surface);
            assert_eq!(instances.fixed_opaque, !cutout && !interpreted);
            assert!(!instances.needs_coverage);
        }
    }

    #[test]
    fn shared_geometry_can_be_visible_without_casting_and_have_distinct_materials() {
        let mut instances = Instances::new(2);
        let b = Blas {
            address: 42,
            data: 27,
        };
        for material in 0..2 {
            instances.emit(
                Mat4::IDENTITY,
                b,
                Surface {
                    material: RayMaterial {
                        slot: material,
                        cutout: material == 1,
                        interpreted: false,
                    },
                    tint: u32::MAX,
                    casts: material == 1,
                },
            );
        }
        assert!(instances.needs_coverage);
        assert_eq!(instances.tlas_slice()[0].id_and_mask, 0x02000000);
        assert_eq!(instances.tlas_slice()[1].id_and_mask, 0x03000001);
        assert_eq!(
            instances.rows_slice()[1].batch,
            instances.rows_slice()[2].batch
        );
        assert_ne!(
            instances.rows_slice()[1].material,
            instances.rows_slice()[2].material
        );
    }

    #[test]
    fn persistent_static_tail_fast_path_and_compaction_preserve_indices() {
        let mut instances = Instances::default();
        let b = Blas {
            address: 100,
            data: 200,
        };
        let opaque = Surface {
            material: RayMaterial {
                slot: 3,
                cutout: false,
                interpreted: false,
            },
            tint: 7,
            casts: true,
        };
        // Frame 1: 1 dynamic + 4 static written cleanly (zero-copy O(1) commit).
        instances.reset(5);
        instances.emit(Mat4::IDENTITY, b, opaque);
        let (base, tlas, rows) = instances.reserve_static_tail(4);
        assert_eq!(base, 1);
        for i in 0..4 {
            tlas[i] = RayInstance {
                transform: [1., 0., 0., i as f32, 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: ((base + i) as u32) | (3u32 << 24),
                flags: 0,
                blas: b.address + i as u64,
            };
            rows[i] = Binding {
                batch: b.data,
                material: 10 + i as u32,
                tint: i as u32,
            };
        }
        instances.commit_static_tail(base, &[(0, 2, false, true), (2, 2, false, true)]);
        assert_eq!(instances.tlas_slice().len(), 5);
        for i in 0..5 {
            assert_eq!(
                instances.tlas_slice()[i].id_and_mask & 0x00ff_ffff,
                i as u32
            );
        }

        // Frame 2: reuse high-water buffer with a gap (chunk 0 skipped 1 degenerate row).
        instances.reset(5);
        instances.emit(Mat4::IDENTITY, b, opaque);
        let (base2, tlas2, rows2) = instances.reserve_static_tail(4);
        assert_eq!(base2, 1);
        // Chunk 0 writes only slot 0 (1 of 2), Chunk 1 writes slots 2..4 (2 of 2).
        tlas2[0].id_and_mask = 1 | (3u32 << 24);
        tlas2[0].blas = 10;
        rows2[0].material = 10;
        tlas2[2].id_and_mask = 3 | (2u32 << 24);
        tlas2[2].blas = 20;
        rows2[2].material = 20;
        tlas2[3].id_and_mask = 4 | (3u32 << 24);
        tlas2[3].blas = 30;
        rows2[3].material = 30;
        instances.commit_static_tail(base2, &[(0, 1, false, true), (2, 2, true, false)]);
        assert_eq!(instances.tlas_slice().len(), 4);
        assert!(instances.needs_coverage);
        assert!(!instances.fixed_opaque);
        assert_eq!(instances.tlas_slice()[1].blas, 10);
        assert_eq!(instances.tlas_slice()[2].blas, 20);
        assert_eq!(instances.tlas_slice()[2].id_and_mask, 2 | (2u32 << 24));
        assert_eq!(instances.tlas_slice()[3].blas, 30);
        assert_eq!(instances.tlas_slice()[3].id_and_mask, 3 | (3u32 << 24));
        assert_eq!(instances.rows_slice()[3].material, 20);
        assert_eq!(instances.rows_slice()[4].material, 30);
    }
}
