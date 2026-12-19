//! VK_NV_cluster_acceleration_structure revision 4. ash 0.38 predates the NV
//! commands. Only this module mirrors the additional Vulkan ABI.
use crate::convert::vk_buffer;
use crate::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use anyhow::{Context, Result, ensure};
use ash::vk;
use bytemuck::{Pod, Zeroable};
use std::{
    ffi::{CStr, c_void},
    sync::Arc,
};

const NV_BASE: i32 = 1_000_569_000;
const EXT: &CStr = c"VK_NV_cluster_acceleration_structure";

#[repr(C)]
pub(crate) struct Features {
    ty: i32,
    next: *mut c_void,
    enabled: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceFeatures2 for Features {}
impl Features {
    pub fn new() -> Self {
        Self {
            ty: NV_BASE,
            next: std::ptr::null_mut(),
            enabled: 0,
        }
    }
    pub fn probe(
        &mut self,
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        available: &[vk::ExtensionProperties],
        names: &mut Vec<*const i8>,
    ) -> bool {
        let required = [
            EXT,
            ash::khr::acceleration_structure::NAME,
            ash::khr::deferred_host_operations::NAME,
            ash::khr::ray_query::NAME,
        ];
        if !required.iter().all(|&name| {
            available
                .iter()
                .any(|e| unsafe { CStr::from_ptr(e.extension_name.as_ptr()) == name })
        }) {
            return false;
        }
        let mut accel = vk::PhysicalDeviceAccelerationStructureFeaturesKHR::default();
        let mut query = vk::PhysicalDeviceRayQueryFeaturesKHR::default();
        let mut f = vk::PhysicalDeviceFeatures2::default()
            .push_next(self)
            .push_next(&mut accel)
            .push_next(&mut query);
        unsafe { instance.get_physical_device_features2(physical, &mut f) };
        self.next = std::ptr::null_mut();
        if self.enabled == 0 || accel.acceleration_structure == 0 || query.ray_query == 0 {
            return false;
        }
        names.extend(required.map(|name| name.as_ptr()));
        true
    }
}

#[repr(C)]
struct Properties {
    ty: i32,
    next: *mut c_void,
    vertices: u32,
    triangles: u32,
    scratch: u32,
    cluster: u32,
    template: u32,
    blas: u32,
    bounds: u32,
    geometry: u32,
}
unsafe impl vk::ExtendsPhysicalDeviceProperties2 for Properties {}

#[repr(C)]
struct TriangleInput {
    ty: i32,
    next: *const c_void,
    format: vk::Format,
    geometry: u32,
    unique: u32,
    triangles: u32,
    vertices: u32,
    total_triangles: u32,
    total_vertices: u32,
    truncate: u32,
}
#[repr(C)]
struct BottomInput {
    ty: i32,
    next: *const c_void,
    total: u32,
    per_blas: u32,
}
#[repr(C)]
struct Input {
    ty: i32,
    next: *const c_void,
    count: u32,
    flags: vk::BuildAccelerationStructureFlagsKHR,
    op: u32,
    mode: u32,
    params: *const c_void,
}
#[repr(C)]
struct Commands {
    ty: i32,
    next: *const c_void,
    input: Input,
    implicit: u64,
    scratch: u64,
    destinations: vk::StridedDeviceAddressRegionKHR,
    sizes: vk::StridedDeviceAddressRegionKHR,
    sources: vk::StridedDeviceAddressRegionKHR,
    count_address: u64,
    resolution: u32,
}
type Sizes = unsafe extern "system" fn(
    vk::Device,
    *const Input,
    *mut vk::AccelerationStructureBuildSizesInfoKHR<'_>,
);
type Record = unsafe extern "system" fn(vk::CommandBuffer, *const Commands);

pub struct MegaDevice {
    sizes: Sizes,
    record: Record,
    accel: ash::khr::acceleration_structure::Device,
    alignment: u64,
    scratch_alignment: u64,
    pub max_triangles: u32,
    pub max_vertices: u32,
}
impl MegaDevice {
    pub(crate) fn load(
        instance: &ash::Instance,
        physical: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Result<Self> {
        let mut p = Properties {
            ty: NV_BASE + 1,
            ..unsafe { std::mem::zeroed() }
        };
        let mut khr = vk::PhysicalDeviceAccelerationStructurePropertiesKHR::default();
        let mut props = vk::PhysicalDeviceProperties2::default()
            .push_next(&mut p)
            .push_next(&mut khr);
        unsafe { instance.get_physical_device_properties2(physical, &mut props) };
        let get = |name: &CStr| {
            unsafe { instance.get_device_proc_addr(device.handle(), name.as_ptr()) }
                .with_context(|| format!("missing {name:?}"))
        };
        // The extensions and feature bits were checked before device creation.
        let sizes = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), Sizes>(get(
                c"vkGetClusterAccelerationStructureBuildSizesNV",
            )?)
        };
        let record = unsafe {
            std::mem::transmute::<unsafe extern "system" fn(), Record>(get(
                c"vkCmdBuildClusterAccelerationStructureIndirectNV",
            )?)
        };
        Ok(Self {
            sizes,
            record,
            accel: ash::khr::acceleration_structure::Device::new(instance, device),
            alignment: u64::from(p.cluster.max(p.template).max(p.blas).max(256)),
            scratch_alignment: u64::from(
                p.scratch
                    .max(khr.min_acceleration_structure_scratch_offset_alignment)
                    .max(1),
            ),
            max_vertices: p.vertices,
            max_triangles: p.triangles,
        })
    }
}

#[derive(Clone, Copy)]
struct Limits {
    op: u32,
    count: u32,
    max_tri: u32,
    max_vert: u32,
    total_tri: u32,
    total_vert: u32,
}
impl Limits {
    fn with_input<T>(&self, call: impl FnOnce(Input) -> T) -> T {
        let tri = TriangleInput {
            ty: NV_BASE + 3,
            next: std::ptr::null(),
            format: vk::Format::R32G32B32_SFLOAT,
            geometry: 0,
            unique: 1,
            triangles: self.max_tri,
            vertices: self.max_vert,
            total_triangles: self.total_tri,
            total_vertices: self.total_vert,
            truncate: 0,
        };
        let bottom = BottomInput {
            ty: NV_BASE + 2,
            next: std::ptr::null(),
            total: self.total_tri,
            per_blas: self.max_tri,
        };
        call(Input {
            ty: NV_BASE + 5,
            next: std::ptr::null(),
            count: self.count,
            flags: vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE,
            op: self.op,
            mode: 1,
            params: if self.op == 1 {
                std::ptr::from_ref(&bottom).cast()
            } else {
                std::ptr::from_ref(&tri).cast()
            },
        })
    }
    fn sizes(self, d: &VulkanDevice) -> vk::AccelerationStructureBuildSizesInfoKHR<'static> {
        let mut s = vk::AccelerationStructureBuildSizesInfoKHR::default();
        self.with_input(|info| unsafe {
            (d.mega.as_ref().unwrap().sizes)(d.device.handle(), &info, &mut s)
        });
        s
    }
    fn single(self) -> Self {
        Self {
            count: 1,
            total_tri: self.max_tri,
            total_vert: self.max_vert,
            ..self
        }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
struct Template {
    id: u32,
    flags: u32,
    counts: u32,
    geometry: u32,
    index_stride: u16,
    vertex_stride: u16,
    geo_stride: u16,
    micro_stride: u16,
    indices: u64,
    vertices: u64,
    geometry_buffer: u64,
    micromap: u64,
    micro_indices: u64,
    bounds: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
struct Instantiate {
    id: u32,
    geometry: u32,
    template: u64,
    vertices: u64,
    stride: u64,
}
#[repr(C)]
#[derive(Clone, Copy, Zeroable, Pod)]
struct Bottom {
    count: u32,
    stride: u32,
    clusters: u64,
}
const _: () = assert!(
    size_of::<Template>() == 72 && size_of::<Instantiate>() == 32 && size_of::<Bottom>() == 16
);

fn align(a: u64, n: u64) -> u64 {
    a.next_multiple_of(n)
}
fn storage(d: &Arc<VulkanDevice>, bytes: u64, name: &str, alignment: u64) -> Result<GpuBuffer> {
    GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        bytes + alignment,
        BufferUsage::ACCELERATION_STRUCTURE_STORAGE | BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuOnly,
    )
}
fn upload<T: Pod>(d: &Arc<VulkanDevice>, name: &str, items: &[T]) -> Result<GpuBuffer> {
    let mut b = GpuBuffer::new(
        d.clone(),
        MemoryClass::RayTracing,
        name,
        std::mem::size_of_val(items) as u64,
        BufferUsage::STORAGE_BUFFER
            | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
            | BufferUsage::INDIRECT_BUFFER,
        MemoryLocation::CpuToGpu,
    )?;
    b.write_mapped(0, bytemuck::cast_slice(items))?;
    Ok(b)
}
#[derive(Clone)]
struct NvBuild {
    limits: Limits,
    src: u64,
    stride: u64,
    dst: u64,
    scratch: u64,
}
#[derive(Clone)]
struct TopBuild {
    instances: u64,
    count: u32,
    dst: vk::AccelerationStructureKHR,
    scratch: u64,
}
#[derive(Clone)]
pub struct AccelerationBuild(Build);
#[derive(Clone)]
enum Build {
    Clusters(NvBuild),
    Scene(TopBuild),
}
impl AccelerationBuild {
    pub(crate) fn validate(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        match &self.0 {
            Build::Clusters(b) => {
                let n = u64::from(b.limits.count);
                frame.device_address(b.src, b.stride * n, site, false)?;
                frame.device_address(b.dst, 8 * n, site, true)?;
                frame.device_address(b.scratch, 1, site, true)
            }
            Build::Scene(b) => {
                frame.device_address(
                    b.instances,
                    u64::from(b.count.max(1)) * size_of::<RayInstance>() as u64,
                    site,
                    false,
                )?;
                frame.acceleration(b.dst, site)?;
                frame.device_address(b.scratch, 1, site, true)
            }
        }
    }
    pub(crate) fn record(&self, d: &VulkanDevice, cmd: vk::CommandBuffer) {
        let ext = d.mega.as_ref().expect("enabled cluster acceleration");
        let region = |addr, stride, count: u32| vk::StridedDeviceAddressRegionKHR {
            device_address: addr,
            stride,
            size: stride * u64::from(count),
        };
        match &self.0 {
            Build::Clusters(b) => b.limits.with_input(|input| {
                let info = Commands {
                    ty: NV_BASE + 6,
                    next: std::ptr::null(),
                    input,
                    implicit: 0,
                    scratch: b.scratch,
                    destinations: region(b.dst, 8, b.limits.count),
                    sizes: region(0, 4, 0),
                    sources: region(b.src, b.stride, b.limits.count),
                    count_address: 0,
                    resolution: 0,
                };
                unsafe { (ext.record)(cmd, &info) };
            }),
            Build::Scene(b) => {
                let geometry = [instance_geometry(b.instances)];
                let info = top_info(&geometry)
                    .dst_acceleration_structure(b.dst)
                    .scratch_data(vk::DeviceOrHostAddressKHR {
                        device_address: b.scratch,
                    });
                let range =
                    vk::AccelerationStructureBuildRangeInfoKHR::default().primitive_count(b.count);
                unsafe {
                    ext.accel
                        .cmd_build_acceleration_structures(cmd, &[info], &[&[range]])
                };
            }
        }
        // Every stage consumes the previous stage's addresses, including the TLAS query.
        let stage = vk::PipelineStageFlags2::ACCELERATION_STRUCTURE_BUILD_KHR;
        let barrier = [vk::MemoryBarrier2::default()
            .src_stage_mask(stage)
            .src_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR,
            )
            .dst_stage_mask(stage | vk::PipelineStageFlags2::COMPUTE_SHADER)
            .dst_access_mask(
                vk::AccessFlags2::ACCELERATION_STRUCTURE_READ_KHR
                    | vk::AccessFlags2::ACCELERATION_STRUCTURE_WRITE_KHR
                    | vk::AccessFlags2::SHADER_READ,
            )];
        unsafe {
            d.device.cmd_pipeline_barrier2(
                cmd,
                &vk::DependencyInfo::default().memory_barriers(&barrier),
            )
        };
    }
}

/// Device-independent cluster layout consumed by the GPU template compiler.
#[repr(C)]
#[derive(Clone, Copy, Debug, Pod, Zeroable)]
pub struct ClusterRange {
    pub first_index: u32,
    pub first_vertex: u32,
    pub triangles: u32,
    pub vertices: u32,
}

#[derive(Default)]
pub struct GeometryInput {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<u8>,
    pub clusters: Vec<ClusterRange>,
    pub mesh_counts: Vec<u32>,
}

/// Retained for as long as any TLAS references these clusters.
pub struct ResidentClusters {
    storage: GpuBuffer,
    pub bottom_addresses: Vec<u64>,
    /// Original UINT8 template index stream, addressed by ClusterRange.
    pub indices: GpuBuffer,
    /// Deformed batches use their slot's position buffer instead.
    pub positions: Option<GpuBuffer>,
}
/// Temporary host inputs, NV templates and build scratch retire with the frame slot.
#[derive(Default)]
pub struct BuildResources(Vec<GpuBuffer>);
impl ResidentClusters {
    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        frame.buffer(self.indices.handle, site, false)?;
        if let Some(p) = &self.positions {
            frame.buffer(p.handle, site, false)?;
        }
        frame.buffer(self.storage.handle, site, false)
    }
}
impl BuildResources {
    /// Addresses nested inside the NV build input records are opaque to RDG.
    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        for buffer in &self.0 {
            frame.buffer(buffer.handle, site, false)?;
        }
        Ok(())
    }
    pub fn keep_buffer(&mut self, b: GpuBuffer) {
        self.0.push(b);
    }
    fn keep(&mut self, b: GpuBuffer) -> u64 {
        let address = b.device_address;
        self.0.push(b);
        address
    }
    fn command<T: Pod>(
        &mut self,
        d: &Arc<VulkanDevice>,
        limits: Limits,
        src: &[T],
        dst: u64,
        scratch: u64,
    ) -> Result<AccelerationBuild> {
        let src = self.keep(upload(d, "ClusterBuildInputs", src)?);
        Ok(AccelerationBuild(Build::Clusters(NvBuild {
            limits,
            src,
            stride: size_of::<T>() as u64,
            dst,
            scratch,
        })))
    }

    pub fn compile(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        self.compile_inner(d, data, animated, true)
    }

    /// Compile cluster acceleration structures from pre-validated `ClusterTemplate`
    /// data, skipping redundant hot-path byte-by-byte index verification.
    pub fn compile_trusted(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        self.compile_inner(d, data, animated, false)
    }

    fn compile_inner(
        &mut self,
        d: &Arc<VulkanDevice>,
        data: &GeometryInput,
        animated: Option<&GpuBuffer>,
        validate_indices: bool,
    ) -> Result<(ResidentClusters, [AccelerationBuild; 3])> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let count = u32::try_from(data.clusters.len())?;
        ensure!(
            count > 0
                && data.mesh_counts.iter().all(|&v| v > 0)
                && data.mesh_counts.iter().map(|&v| v as u64).sum::<u64>() == count as u64,
            "invalid cluster ranges"
        );
        let mut templates = Limits {
            op: 3,
            count,
            max_tri: 0,
            max_vert: 0,
            total_tri: 0,
            total_vert: 0,
        };
        let max_v = ext.max_vertices.min(256);
        let max_t = ext.max_triangles.min(511);
        for r in &data.clusters {
            ensure!(
                (1..=max_v).contains(&r.vertices) && (1..=max_t).contains(&r.triangles),
                "invalid cluster size"
            );
            if validate_indices {
                let begin = r.first_index as usize;
                let indices = data
                    .indices
                    .get(begin..begin + r.triangles as usize * 3)
                    .context("invalid cluster indices")?;
                ensure!(
                    indices.iter().all(|&i| u32::from(i) < r.vertices)
                        && r.first_vertex as usize + r.vertices as usize <= data.positions.len(),
                    "invalid local vertex"
                );
            } else {
                debug_assert!(
                    (r.first_index as usize + r.triangles as usize * 3) <= data.indices.len()
                        && (r.first_vertex as usize + r.vertices as usize) <= data.positions.len()
                );
            }
            templates.max_tri = templates.max_tri.max(r.triangles);
            templates.max_vert = templates.max_vert.max(r.vertices);
            templates.total_tri = templates
                .total_tri
                .checked_add(r.triangles)
                .context("too many triangles")?;
            templates.total_vert = templates
                .total_vert
                .checked_add(r.vertices)
                .context("too many vertices")?;
        }
        let instances = Limits { op: 4, ..templates };
        let bottom = Limits {
            op: 1,
            count: data.mesh_counts.len() as u32,
            max_tri: *data.mesh_counts.iter().max().unwrap(),
            total_tri: count,
            max_vert: 0,
            total_vert: 0,
        };
        let a = ext.alignment;
        let template_stride = align(templates.single().sizes(d).acceleration_structure_size, a);
        let instance_stride = align(instances.single().sizes(d).acceleration_structure_size, a);
        ensure!(
            template_stride > 0 && instance_stride > 0,
            "driver returned empty cluster sizes"
        );
        let scratch_bytes = [templates, instances, bottom]
            .into_iter()
            .map(|limits| limits.sizes(d).build_scratch_size)
            .max()
            .unwrap();
        let scratch = align(
            self.keep(storage(
                d,
                scratch_bytes,
                "ClusterScratch",
                ext.scratch_alignment,
            )?),
            ext.scratch_alignment,
        );
        let mut offset = instance_stride * u64::from(count);
        let mut bottom_addresses = Vec::with_capacity(data.mesh_counts.len());
        for &size in &data.mesh_counts {
            bottom_addresses.push(offset);
            let bytes = Limits {
                max_tri: size,
                ..bottom
            }
            .single()
            .sizes(d)
            .acceleration_structure_size;
            ensure!(bytes > 0, "empty cluster BLAS");
            offset += align(bytes, a);
        }
        let storage = storage(d, offset, "ClusterGeometry", a)?;
        let base = align(storage.device_address, a);
        for addr in &mut bottom_addresses {
            *addr += base;
        }
        let temp = align(
            self.keep(self::storage(
                d,
                template_stride * u64::from(count),
                "ClusterTemplates",
                a,
            )?),
            a,
        );
        let indices = upload(d, "TemplateIndices", &data.indices)?;
        let index = indices.device_address;
        let mut positions = None;
        let vertex = if let Some(buffer) = animated {
            ensure!(
                buffer.size >= std::mem::size_of_val(data.positions.as_slice()) as u64,
                "undersized animated CLAS buffer"
            );
            buffer.device_address
        } else {
            let p = upload(d, "ClusterVertices", &data.positions)?;
            let address = p.device_address;
            positions = Some(p);
            address
        };
        let mut dst = Vec::with_capacity(data.clusters.len() * 2 + data.mesh_counts.len());
        let mut src = Vec::with_capacity(data.clusters.len());
        let mut inst = Vec::with_capacity(data.clusters.len());
        for (id, r) in data.clusters.iter().enumerate() {
            let vertices = vertex + u64::from(r.first_vertex) * 12;
            let template = temp + template_stride * id as u64;
            dst.push(template);
            // 9-bit counts, full precision positions, UINT8 indices, opaque triangles.
            src.push(Template {
                id: id as u32,
                counts: r.triangles | (r.vertices << 9) | (1 << 24) | (1 << 28),
                geometry: 4 << 29,
                index_stride: 1,
                vertex_stride: 12,
                indices: index + u64::from(r.first_index),
                vertices,
                ..Template::zeroed()
            });
            inst.push(Instantiate {
                id: 0,
                geometry: 0,
                template,
                vertices,
                stride: 12,
            });
        }
        dst.extend((0..u64::from(count)).map(|i| base + i * instance_stride));
        dst.extend_from_slice(&bottom_addresses);
        let addresses = self.keep(upload(d, "ClusterAddresses", &dst)?);
        let refs = addresses + 8 * u64::from(count);
        let mut next = refs;
        let blases: Vec<_> = data
            .mesh_counts
            .iter()
            .map(|&count| {
                let info = Bottom {
                    count,
                    stride: 8,
                    clusters: next,
                };
                next += 8 * u64::from(count);
                info
            })
            .collect();
        let ops = [
            self.command(d, templates, &src, addresses, scratch)?,
            self.command(d, instances, &inst, refs, scratch)?,
            self.command(d, bottom, &blases, next, scratch)?,
        ];
        Ok((
            ResidentClusters {
                storage,
                bottom_addresses,
                positions,
                indices,
            },
            ops,
        ))
    }
}

/// Growable per-slot `GpuOnly` scratch buffer shared across sequential cluster AS builds.
#[derive(Default)]
pub struct SharedScratchPool {
    buffer: Option<GpuBuffer>,
    capacity: u64,
}

impl SharedScratchPool {
    /// Ensure at least `bytes` of scratch capacity, retiring any replaced buffer into `retire`.
    pub fn ensure(
        &mut self,
        d: &Arc<VulkanDevice>,
        bytes: u64,
        retire: &mut BuildResources,
    ) -> Result<u64> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let needed = bytes.max(ext.scratch_alignment);
        if self.buffer.is_none() || self.capacity < needed {
            let alloc_bytes = needed.next_power_of_two().max(1 << 20);
            let next = storage(
                d,
                alloc_bytes,
                "SharedClusterScratch",
                ext.scratch_alignment,
            )?;
            if let Some(old) = self.buffer.replace(next) {
                retire.keep_buffer(old);
            }
            self.capacity = alloc_bytes;
        }
        Ok(align(
            self.buffer.as_ref().unwrap().device_address,
            ext.scratch_alignment,
        ))
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        if let Some(buf) = &self.buffer {
            frame.buffer(buf.handle, site, true)?;
        }
        Ok(())
    }
}

/// Asset-level NV cluster templates compiled once per `AssetId` (`op = 3`) and shared
/// across all deformed poses and flight slots.
pub struct SharedClusterTemplate {
    templates: GpuBuffer,
    pub indices: GpuBuffer,
    ranges: Vec<ClusterRange>,
    template_base: u64,
    template_stride: u64,
    instance_stride: u64,
    blas_bytes: u64,
    max_tri: u32,
    max_vert: u32,
    total_tri: u32,
    total_vert: u32,
    pub vertex_count: u32,
    pub cluster_count: u32,
}

/// Per-slot multi-pose CLAS+BLAS allocation instantiated from one `SharedClusterTemplate`.
pub struct SharedClusterInstances {
    storage: GpuBuffer,
    control: GpuBuffer,
    pub bottom_addresses: Vec<u64>,
    pub scratch_bytes: u64,
    cluster_count: u32,
    max_tri: u32,
    max_vert: u32,
    per_pose_tri: u32,
    per_pose_vert: u32,
    capacity: u32,
    inst_src: u64,
    inst_dst: u64,
    blas_src: u64,
    blas_dst: u64,
}

impl SharedClusterTemplate {
    /// Compile a single asset's NV cluster templates once from pre-validated `ClusterTemplate` data.
    pub fn compile(
        d: &Arc<VulkanDevice>,
        slot_resources: &mut BuildResources,
        scratch_pool: &mut SharedScratchPool,
        ranges: &[ClusterRange],
        positions: &[[f32; 3]],
        indices_bytes: &[u8],
    ) -> Result<(Self, AccelerationBuild)> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        let count = u32::try_from(ranges.len())?;
        ensure!(count > 0, "empty shared cluster template");
        let max_v = ext.max_vertices.min(256);
        let max_t = ext.max_triangles.min(511);
        let mut limits = Limits {
            op: 3,
            count,
            max_tri: 0,
            max_vert: 0,
            total_tri: 0,
            total_vert: 0,
        };
        for r in ranges {
            ensure!(
                (1..=max_v).contains(&r.vertices) && (1..=max_t).contains(&r.triangles),
                "invalid cluster size"
            );
            debug_assert!(
                (r.first_index as usize + r.triangles as usize * 3) <= indices_bytes.len()
                    && (r.first_vertex as usize + r.vertices as usize) <= positions.len()
            );
            limits.max_tri = limits.max_tri.max(r.triangles);
            limits.max_vert = limits.max_vert.max(r.vertices);
            limits.total_tri = limits
                .total_tri
                .checked_add(r.triangles)
                .context("too many triangles")?;
            limits.total_vert = limits
                .total_vert
                .checked_add(r.vertices)
                .context("too many vertices")?;
        }
        let a = ext.alignment;
        let inst_limits = Limits { op: 4, ..limits };
        let blas_limits = Limits {
            op: 1,
            count: 1,
            max_tri: count,
            total_tri: count,
            max_vert: 0,
            total_vert: 0,
        };
        let template_stride = align(limits.single().sizes(d).acceleration_structure_size, a);
        let instance_stride = align(inst_limits.single().sizes(d).acceleration_structure_size, a);
        let blas_bytes = align(blas_limits.single().sizes(d).acceleration_structure_size, a);
        ensure!(
            template_stride > 0 && instance_stride > 0 && blas_bytes > 0,
            "driver returned empty shared cluster sizes"
        );
        let scratch_bytes = limits.sizes(d).build_scratch_size;
        let scratch = scratch_pool.ensure(d, scratch_bytes, slot_resources)?;

        let templates = storage(
            d,
            template_stride * u64::from(count),
            "SharedAssetClusterTemplates",
            a,
        )?;
        let template_base = align(templates.device_address, a);
        let indices = upload(d, "SharedAssetTemplateIndices", indices_bytes)?;
        let bind_positions = slot_resources.keep(upload(d, "SharedAssetBindPositions", positions)?);

        let mut dst = Vec::with_capacity(ranges.len());
        let mut src = Vec::with_capacity(ranges.len());
        for (id, r) in ranges.iter().enumerate() {
            let template_addr = template_base + template_stride * id as u64;
            dst.push(template_addr);
            src.push(Template {
                id: id as u32,
                counts: r.triangles | (r.vertices << 9) | (1 << 24) | (1 << 28),
                geometry: 4 << 29,
                index_stride: 1,
                vertex_stride: 12,
                indices: indices.device_address + u64::from(r.first_index),
                vertices: bind_positions + u64::from(r.first_vertex) * 12,
                ..Template::zeroed()
            });
        }
        let dst_buf = slot_resources.keep(upload(d, "SharedAssetTemplateDst", &dst)?);
        let compile_cmd = slot_resources.command(d, limits, &src, dst_buf, scratch)?;

        Ok((
            Self {
                templates,
                indices,
                ranges: ranges.to_vec(),
                template_base,
                template_stride,
                instance_stride,
                blas_bytes,
                max_tri: limits.max_tri,
                max_vert: limits.max_vert,
                total_tri: limits.total_tri,
                total_vert: limits.total_vert,
                vertex_count: u32::try_from(positions.len())?,
                cluster_count: count,
            },
            compile_cmd,
        ))
    }

    /// Instantiate `capacity` pose BLASes from this already-compiled NV template into one
    /// `GpuOnly` CLAS+BLAS buffer and one packed `CpuToGpu` control buffer (zero `op=3` compile).
    pub fn instantiate(
        &self,
        d: &Arc<VulkanDevice>,
        capacity: usize,
        positions_base: u64,
        pose_stride_bytes: u64,
    ) -> Result<SharedClusterInstances> {
        let ext = d.mega.as_ref().context("Mega Geometry unavailable")?;
        ensure!(capacity > 0, "empty shared cluster instantiation");
        let a = ext.alignment;
        let cap_u32 = u32::try_from(capacity)?;
        let total_clusters = self
            .cluster_count
            .checked_mul(cap_u32)
            .context("cluster count overflow")?;

        let inst_limits = Limits {
            op: 4,
            count: total_clusters,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            total_tri: self
                .total_tri
                .checked_mul(cap_u32)
                .context("triangle count overflow")?,
            total_vert: self
                .total_vert
                .checked_mul(cap_u32)
                .context("vertex count overflow")?,
        };
        let blas_limits = Limits {
            op: 1,
            count: cap_u32,
            max_tri: self.cluster_count,
            total_tri: total_clusters,
            max_vert: 0,
            total_vert: 0,
        };
        let scratch_bytes = inst_limits
            .sizes(d)
            .build_scratch_size
            .max(blas_limits.sizes(d).build_scratch_size);

        let clas_region_bytes = self.instance_stride * u64::from(total_clusters);
        let blas_region_bytes = self.blas_bytes * u64::from(cap_u32);
        let storage = storage(
            d,
            clas_region_bytes + blas_region_bytes,
            "SharedPoseClusterGeometry",
            a,
        )?;
        let base = align(storage.device_address, a);

        let mut bottom_addresses = Vec::with_capacity(capacity);
        for pose in 0..capacity {
            bottom_addresses.push(base + clas_region_bytes + self.blas_bytes * pose as u64);
        }

        // Pack [clas_dst_addrs | blas_dst_addrs | Instantiate[total_clusters] | Bottom[capacity]]
        // into one single CpuToGpu buffer to minimize Vulkan allocation count.
        let addr_count = total_clusters as usize + capacity;
        let addrs_bytes = addr_count * size_of::<u64>();
        let inst_offset = align(addrs_bytes as u64, 16) as usize;
        let inst_bytes = total_clusters as usize * size_of::<Instantiate>();
        let blas_offset = align((inst_offset + inst_bytes) as u64, 16) as usize;
        let blas_bytes_ctrl = capacity * size_of::<Bottom>();
        let total_ctrl = blas_offset + blas_bytes_ctrl;

        let mut control = GpuBuffer::new(
            d.clone(),
            MemoryClass::RayTracing,
            "SharedPoseClusterControl",
            total_ctrl as u64,
            BufferUsage::STORAGE_BUFFER
                | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY
                | BufferUsage::INDIRECT_BUFFER,
            MemoryLocation::CpuToGpu,
        )?;

        let mut addrs = Vec::with_capacity(addr_count);
        addrs.extend((0..u64::from(total_clusters)).map(|i| base + i * self.instance_stride));
        addrs.extend_from_slice(&bottom_addresses);

        let mut insts = Vec::with_capacity(total_clusters as usize);
        for pose in 0..capacity {
            let pose_verts = positions_base + pose as u64 * pose_stride_bytes;
            for (c, r) in self.ranges.iter().enumerate() {
                insts.push(Instantiate {
                    id: 0,
                    geometry: 0,
                    template: self.template_base + self.template_stride * c as u64,
                    vertices: pose_verts + u64::from(r.first_vertex) * 12,
                    stride: 12,
                });
            }
        }

        let ctrl_base = control.device_address;
        let inst_dst = ctrl_base;
        let blas_dst = ctrl_base + u64::from(total_clusters) * 8;
        let mut blases = Vec::with_capacity(capacity);
        for pose in 0..capacity {
            blases.push(Bottom {
                count: self.cluster_count,
                stride: 8,
                clusters: inst_dst + u64::from(self.cluster_count) * pose as u64 * 8,
            });
        }

        control.write_mapped(0, bytemuck::cast_slice(&addrs))?;
        control.write_mapped(inst_offset, bytemuck::cast_slice(&insts))?;
        control.write_mapped(blas_offset, bytemuck::cast_slice(&blases))?;

        Ok(SharedClusterInstances {
            storage,
            control,
            bottom_addresses,
            scratch_bytes,
            cluster_count: self.cluster_count,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            per_pose_tri: self.total_tri,
            per_pose_vert: self.total_vert,
            capacity: cap_u32,
            inst_src: ctrl_base + inst_offset as u64,
            inst_dst,
            blas_src: ctrl_base + blas_offset as u64,
            blas_dst,
        })
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
        written: bool,
    ) -> Result<()> {
        frame.buffer(self.templates.handle, site, written)?;
        frame.buffer(self.indices.handle, site, false)
    }
}

impl SharedClusterInstances {
    /// Produce `[instantiate_clas, build_blas]` commands for `active_poses` (`1..=capacity`)
    /// bound to the current slot scratch address.
    pub fn commands(&self, scratch: u64, active_poses: u32) -> [AccelerationBuild; 2] {
        let count_poses = active_poses.clamp(1, self.capacity);
        let active_clusters = self.cluster_count * count_poses;
        let inst_limits = Limits {
            op: 4,
            count: active_clusters,
            max_tri: self.max_tri,
            max_vert: self.max_vert,
            total_tri: self.per_pose_tri * count_poses,
            total_vert: self.per_pose_vert * count_poses,
        };
        let blas_limits = Limits {
            op: 1,
            count: count_poses,
            max_tri: self.cluster_count,
            total_tri: active_clusters,
            max_vert: 0,
            total_vert: 0,
        };
        [
            AccelerationBuild(Build::Clusters(NvBuild {
                limits: inst_limits,
                src: self.inst_src,
                stride: size_of::<Instantiate>() as u64,
                dst: self.inst_dst,
                scratch,
            })),
            AccelerationBuild(Build::Clusters(NvBuild {
                limits: blas_limits,
                src: self.blas_src,
                stride: size_of::<Bottom>() as u64,
                dst: self.blas_dst,
                scratch,
            })),
        ]
    }

    pub fn declare(
        &self,
        frame: &mut crate::ResourceFrame,
        site: crate::ResourceSite,
    ) -> Result<()> {
        frame.buffer(self.storage.handle, site, true)?;
        frame.buffer(self.control.handle, site, true)
    }
}

fn instance_geometry(address: u64) -> vk::AccelerationStructureGeometryKHR<'static> {
    let data = vk::AccelerationStructureGeometryInstancesDataKHR::default().data(
        vk::DeviceOrHostAddressConstKHR {
            device_address: address,
        },
    );
    vk::AccelerationStructureGeometryKHR::default()
        .geometry_type(vk::GeometryTypeKHR::INSTANCES)
        .geometry(vk::AccelerationStructureGeometryDataKHR { instances: data })
}
fn top_info<'a>(
    geometry: &'a [vk::AccelerationStructureGeometryKHR<'a>],
) -> vk::AccelerationStructureBuildGeometryInfoKHR<'a> {
    vk::AccelerationStructureBuildGeometryInfoKHR::default()
        .ty(vk::AccelerationStructureTypeKHR::TOP_LEVEL)
        .mode(vk::BuildAccelerationStructureModeKHR::BUILD)
        .flags(vk::BuildAccelerationStructureFlagsKHR::PREFER_FAST_TRACE)
        .geometries(geometry)
}

#[derive(Clone, Copy, Pod, Zeroable)]
#[repr(C)]
pub struct RayInstance {
    pub transform: [f32; 12],
    pub id_and_mask: u32,
    pub flags: u32,
    pub blas: u64,
}
const _: () =
    assert!(size_of::<RayInstance>() == size_of::<vk::AccelerationStructureInstanceKHR>());

pub struct RayTopLevel {
    storage: GpuBuffer,
    scratch: GpuBuffer,
    input: GpuBuffer,
    handle: vk::AccelerationStructureKHR,
    pub address: u64,
    capacity: usize,
}
impl RayTopLevel {
    pub fn prepare(
        d: &Arc<VulkanDevice>,
        slot: &mut Option<Self>,
        items: &[RayInstance],
    ) -> Result<AccelerationBuild> {
        let ext = d.mega.as_ref().context("ray queries unavailable")?;
        if slot.as_ref().is_none_or(|s| s.capacity < items.len()) {
            let capacity = items.len().max(1).next_power_of_two();
            let input = GpuBuffer::new(
                d.clone(),
                MemoryClass::RayTracing,
                "TLAS instances",
                (capacity * size_of::<RayInstance>()) as u64,
                BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
                MemoryLocation::CpuToGpu,
            )?;
            let geometry = [instance_geometry(input.device_address)];
            let mut sizes = vk::AccelerationStructureBuildSizesInfoKHR::default();
            unsafe {
                ext.accel.get_acceleration_structure_build_sizes(
                    vk::AccelerationStructureBuildTypeKHR::DEVICE,
                    &top_info(&geometry),
                    &[capacity as u32],
                    &mut sizes,
                )
            };
            let scratch = storage(
                d,
                sizes.build_scratch_size,
                "TLAS scratch",
                ext.scratch_alignment,
            )?;
            let storage = storage(d, sizes.acceleration_structure_size, "TLAS", 0)?;
            let create = vk::AccelerationStructureCreateInfoKHR::default()
                .buffer(vk_buffer(storage.handle))
                .size(sizes.acceleration_structure_size)
                .ty(vk::AccelerationStructureTypeKHR::TOP_LEVEL);
            let handle = unsafe { ext.accel.create_acceleration_structure(&create, None) }?;
            let address = unsafe {
                ext.accel.get_acceleration_structure_device_address(
                    &vk::AccelerationStructureDeviceAddressInfoKHR::default()
                        .acceleration_structure(handle),
                )
            };
            d.validation.acceleration(handle, storage.handle);
            *slot = Some(Self {
                input,
                scratch,
                storage,
                handle,
                address,
                capacity,
            });
        }
        let s = slot.as_mut().unwrap();
        s.input.write_mapped(0, bytemuck::cast_slice(items))?;
        Ok(AccelerationBuild(Build::Scene(TopBuild {
            dst: s.handle,
            count: items.len() as u32,
            instances: s.input.device_address,
            scratch: align(s.scratch.device_address, ext.scratch_alignment),
        })))
    }
}
impl Drop for RayTopLevel {
    fn drop(&mut self) {
        self.storage.device.release_acceleration(self.handle);
        unsafe {
            self.storage
                .device
                .mega
                .as_ref()
                .unwrap()
                .accel
                .destroy_acceleration_structure(self.handle, None)
        };
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn triangle_template_to_tlas() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        let Some(ext) = device.mega.as_ref() else {
            return Ok(());
        };
        println!(
            "NV cluster limits {} verts {} tris align {}",
            ext.max_vertices, ext.max_triangles, ext.alignment
        );
        let mut temp = BuildResources::default();
        let mesh = GeometryInput {
            positions: vec![
                [0., 0., 0.],
                [0., 1., 0.],
                [1., 0., 0.],
                [1., 1., 0.],
                [2., 0., 0.],
                [2., 1., 0.],
                [3., 0., 0.],
            ],
            indices: vec![0, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0],
            clusters: vec![
                ClusterRange {
                    first_index: 0,
                    first_vertex: 0,
                    triangles: 2,
                    vertices: 4,
                },
                ClusterRange {
                    first_index: 8,
                    first_vertex: 4,
                    triangles: 1,
                    vertices: 3,
                },
            ],
            mesh_counts: vec![2],
        };
        let (resident, commands) = temp.compile(&device, &mesh, None)?;
        let mut tlas = None;
        let top = RayTopLevel::prepare(
            &device,
            &mut tlas,
            &[RayInstance {
                transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                id_and_mask: 0x0200abcd,
                flags: 0,
                blas: resident.bottom_addresses[0],
            }],
        )?;
        device.immediate_submit_raw(|cmd| {
            for c in commands {
                c.record(&device, cmd);
            }
            top.record(&device, cmd);
        })?;
        // Exercise both indexed triangles and a miss. A valid address alone
        // cannot detect incorrect template strides or packed index types.
        let spv = std::env::temp_dir().join(format!("test-ray-{}.spv", std::process::id()));
        let status =
            std::process::Command::new(std::env::var_os("SLANGC").unwrap_or("slangc".into()))
                .args([
                    "src/test_ray.slang",
                    "-profile",
                    "spirv_1_6",
                    "-capability",
                    "spvRayQueryKHR",
                    "-target",
                    "spirv",
                    "-entry",
                    "main",
                    "-o",
                ])
                .arg(&spv)
                .status()?;
        ensure!(status.success(), "test ray shader compilation failed");
        let module = device.create_shader_module(&std::fs::read(&spv)?)?;
        std::fs::remove_file(&spv)?;
        let output = GpuBuffer::new(
            device.clone(),
            MemoryClass::Readback,
            "RayHits",
            64,
            BufferUsage::STORAGE_BUFFER,
            MemoryLocation::GpuToCpu,
        )?;
        let cs = vk::ShaderStageFlags::COMPUTE;
        let ranges = [vk::PushConstantRange::default().stage_flags(cs).size(16)];
        let vk = &device.device;
        unsafe {
            let layout = vk.create_pipeline_layout(
                &vk::PipelineLayoutCreateInfo::default().push_constant_ranges(&ranges),
                None,
            )?;
            let stage = vk::PipelineShaderStageCreateInfo::default()
                .stage(cs)
                .module(module)
                .name(c"main");
            let pipeline = vk
                .create_compute_pipelines(
                    vk::PipelineCache::null(),
                    &[vk::ComputePipelineCreateInfo::default()
                        .layout(layout)
                        .stage(stage)],
                    None,
                )
                .map_err(|(_, e)| e)?[0];
            device.immediate_submit_raw(|cmd| {
                vk.cmd_bind_pipeline(cmd, vk::PipelineBindPoint::COMPUTE, pipeline);
                vk.cmd_push_constants(
                    cmd,
                    layout,
                    cs,
                    0,
                    bytemuck::cast_slice(&[tlas.as_ref().unwrap().address, output.device_address]),
                );
                vk.cmd_dispatch(cmd, 1, 1, 1);
            })?;
            vk.destroy_pipeline(pipeline, None);
            vk.destroy_pipeline_layout(layout, None);
            vk.destroy_shader_module(module, None);
        }
        assert_eq!(
            bytemuck::cast_slice::<_, u32>(&output.read_mapped()?[..64]),
            &[
                0xabcd, 0, 0, 0x4040, 0xabcd, 0, 1, 0x8040, 0, 0, 0, 0, 0xabcd, 1, 0, 0x4040
            ]
        );
        Ok(())
    }

    #[test]
    fn shared_template_instantiates_multiple_poses_into_tlas() -> Result<()> {
        let device = VulkanDevice::new(false)?;
        if device.mega.is_none() {
            return Ok(());
        }
        let positions = [
            [0., 0., 0.],
            [0., 1., 0.],
            [1., 0., 0.],
            [1., 1., 0.],
            [2., 0., 0.],
            [2., 1., 0.],
            [3., 0., 0.],
        ];
        let indices = [0u8, 1, 2, 2, 1, 3, 0, 0, 0, 1, 2, 0];
        let ranges = [
            ClusterRange {
                first_index: 0,
                first_vertex: 0,
                triangles: 2,
                vertices: 4,
            },
            ClusterRange {
                first_index: 8,
                first_vertex: 4,
                triangles: 1,
                vertices: 3,
            },
        ];
        let mut slot_resources = BuildResources::default();
        let mut scratch_pool = SharedScratchPool::default();
        let (shared, compile_cmd) = SharedClusterTemplate::compile(
            &device,
            &mut slot_resources,
            &mut scratch_pool,
            &ranges,
            &positions,
            &indices,
        )?;
        let pose_stride = (positions.len() as u64 * 28).next_multiple_of(16);
        let mut deformed = GpuBuffer::new(
            device.clone(),
            MemoryClass::RayTracing,
            "TestDeformedPoses",
            pose_stride * 2,
            BufferUsage::STORAGE_BUFFER | BufferUsage::ACCELERATION_STRUCTURE_BUILD_INPUT_READ_ONLY,
            MemoryLocation::CpuToGpu,
        )?;
        deformed.write_mapped(0, bytemuck::cast_slice(&positions))?;
        let shifted: Vec<[f32; 3]> = positions.iter().map(|p| [p[0] + 10., p[1], p[2]]).collect();
        deformed.write_mapped(pose_stride as usize, bytemuck::cast_slice(&shifted))?;

        let instances = shared.instantiate(&device, 2, deformed.device_address, pose_stride)?;
        let scratch = scratch_pool.ensure(&device, instances.scratch_bytes, &mut slot_resources)?;
        let [inst_cmd, blas_cmd] = instances.commands(scratch, 2);

        let mut tlas = None;
        let top = RayTopLevel::prepare(
            &device,
            &mut tlas,
            &[
                RayInstance {
                    transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                    id_and_mask: 0x02001111,
                    flags: 0,
                    blas: instances.bottom_addresses[0],
                },
                RayInstance {
                    transform: [1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0.],
                    id_and_mask: 0x02002222,
                    flags: 0,
                    blas: instances.bottom_addresses[1],
                },
            ],
        )?;
        device.immediate_submit_raw(|cmd| {
            compile_cmd.record(&device, cmd);
            inst_cmd.record(&device, cmd);
            blas_cmd.record(&device, cmd);
            top.record(&device, cmd);
        })?;
        assert_eq!(instances.bottom_addresses.len(), 2);
        assert_ne!(instances.bottom_addresses[0], instances.bottom_addresses[1]);
        Ok(())
    }
}
