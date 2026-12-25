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
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        frame.audit_buffer(self.data.handle, site, false)?;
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
