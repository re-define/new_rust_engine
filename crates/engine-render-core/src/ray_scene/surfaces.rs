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

/// Shared with RayGeometry in shaders/ray_surface.slang. Cluster ranges
/// immediately follow this header, then attributes in template vertex order.
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Header {
    indices: u64,
    positions: u64,
    dynamic_normals: u64,
    clusters: u32,
    vertices: u32,
}
const _: () = assert!(size_of::<Header>() == 32 && size_of::<Attribute>() == 12);

pub(super) struct Batch {
    pub(super) geometry: ResidentClusters,
    pub(super) data: GpuBuffer,
}
#[derive(Clone, Copy)]
pub(super) struct Blas {
    pub(super) address: u64,
    data: u64,
}
fn buffer(d: &Arc<VulkanDevice>, name: &str, bytes: u64) -> Result<GpuBuffer> {
    GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        bytes,
        vk::BufferUsageFlags::STORAGE_BUFFER,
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
        let (geometry, builds) = resources.compile(d, input, dynamic)?;
        let positions = dynamic
            .or(geometry.positions.as_ref())
            .unwrap()
            .device_address;
        let header = Header {
            indices: geometry.indices.device_address,
            positions,
            dynamic_normals: dynamic.map_or(0, |_| positions + input.positions.len() as u64 * 12),
            clusters: input.clusters.len().try_into()?,
            vertices: attributes.len().try_into()?,
        };
        let ranges = bytemuck::cast_slice(&input.clusters);
        let attrs = bytemuck::cast_slice(attributes);
        let mut data = buffer(
            d,
            "CLAS surface attributes",
            (size_of::<Header>() + ranges.len() + attrs.len()) as u64,
        )?;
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
    pub(super) fn handles(&self) -> impl Iterator<Item = vk::Buffer> {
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
struct Binding {
    batch: u64,
    material: u32,
    tint: u32,
}

/// One binding per TLAS instance. Slot zero contains the row count, so even
/// an empty world has a valid header. The BDA never escapes the frame.
pub(super) struct Instances {
    pub(super) tlas: Vec<RayInstance>,
    rows: Vec<Binding>,
    // Optional tail of the frame binding buffer. Static pages do not
    // get previous transforms or grow the index column.
    motion: Vec<u32>,
    deltas: Vec<[f32; 12]>,
    pub(super) needs_coverage: bool,
    pub(super) fixed_opaque: bool,
}
impl Instances {
    pub(super) fn new(n: usize) -> Self {
        let mut rows = Vec::with_capacity(n + 1);
        rows.push(Binding::zeroed());
        Self {
            tlas: Vec::with_capacity(n),
            rows,
            motion: Vec::new(),
            deltas: Vec::new(),
            needs_coverage: false,
            fixed_opaque: true,
        }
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
            self.motion.resize(self.tlas.len(), 0);
            self.motion.push(self.deltas.len() as u32);
        }
        self.emit(model, blas, surface);
    }

    pub(super) fn emit(&mut self, model: Mat4, blas: Blas, surface: Surface) {
        let index = self.tlas.len() as u32;
        let mask = 2 | u32::from(surface.casts);
        self.needs_coverage |= surface.material.cutout && surface.casts;
        self.fixed_opaque &= !surface.material.cutout && !surface.material.interpreted;
        self.tlas.push(RayInstance {
            transform: transform(model),
            id_and_mask: index | (mask << 24),
            flags: if surface.material.cutout {
                vk::GeometryInstanceFlagsKHR::FORCE_NO_OPAQUE.as_raw() << 24
            } else {
                0
            },
            blas: blas.address,
        });
        self.rows.push(Binding {
            batch: blas.data,
            material: surface.material.slot,
            tint: surface.tint,
        });
    }
    pub(super) fn upload(
        &mut self,
        d: &Arc<VulkanDevice>,
        dst: &mut Option<GpuBuffer>,
    ) -> Result<(u64, vk::Buffer)> {
        anyhow::ensure!(
            self.tlas.len() <= 1 << 24,
            "TLAS surface index exceeds 24 bits"
        );
        // [header, bindings, optional 1-based motion indices, affine deltas].
        // Align the three float4 rows in each delta for device access.
        self.motion.resize(self.motion.len().next_multiple_of(4), 0);
        self.rows[0].batch = self.tlas.len() as u64 | ((self.motion.len() as u64) << 32);
        let bytes = bytemuck::cast_slice(&self.rows);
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
        assert_eq!(instances.tlas[0].id_and_mask, 0x02000000);
        assert_eq!(instances.tlas[1].id_and_mask, 0x03000001);
        assert_eq!(instances.rows[1].batch, instances.rows[2].batch);
        assert_ne!(instances.rows[1].material, instances.rows[2].material);
    }
}
