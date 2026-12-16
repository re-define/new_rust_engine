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
    pub(super) needs_coverage: bool,
}
impl Instances {
    pub(super) fn new(n: usize) -> Self {
        let mut rows = Vec::with_capacity(n + 1);
        rows.push(Binding::zeroed());
        Self {
            tlas: Vec::with_capacity(n),
            rows,
            needs_coverage: false,
        }
    }
    pub(super) fn emit(&mut self, model: Mat4, blas: Blas, surface: Surface) {
        let index = self.tlas.len() as u32;
        let mask = 2 | u32::from(surface.casts);
        self.needs_coverage |= surface.material.cutout && surface.casts;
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
        self.rows[0].batch = self.tlas.len() as u64;
        let bytes = bytemuck::cast_slice(&self.rows);
        let size = bytes.len() as u64;
        if dst.as_ref().is_none_or(|b| b.size < size) {
            *dst = Some(buffer(
                d,
                "TLAS surface bindings",
                size.next_power_of_two(),
            )?);
        }
        let b = dst.as_mut().unwrap();
        b.write_mapped(0, bytes)?;
        Ok((b.device_address, b.handle))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
