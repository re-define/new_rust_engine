//! Immutable BDA programs are interned by the compiled stream, independent of
//! parameter blocks and texture identities. Never overwrite an in-flight stream.
use super::*;
use crate::{GpuSystemGraph, RdgBufferId, RdgBufferUsage};
use engine_assets::SurfaceProgram;

#[derive(Default)]
pub(super) struct Programs {
    bindings: HashMap<MaterialKey, Arc<SurfaceProgram>>,
    resident: HashMap<Arc<SurfaceProgram>, (GpuBuffer, usize)>,
}
impl GpuSceneCache {
    pub(super) fn release_program(&mut self, key: MaterialKey) {
        let Some(program) = self.programs.bindings.remove(&key) else {
            return;
        };
        let (_, count) = self.programs.resident.get_mut(&program).unwrap();
        *count -= 1;
        if *count == 0 {
            let (old, _) = self.programs.resident.remove(&program).unwrap();
            self.deletions.push(self.retire_value(), old);
        }
    }
    pub(super) fn bind_program(
        &mut self,
        key: MaterialKey,
        program: Option<&Arc<SurfaceProgram>>,
    ) -> Result<u64> {
        if self.programs.bindings.get(&key) == program {
            return Ok(program.map_or(0, |p| self.programs.resident[p].0.device_address));
        }
        let mut address = 0;
        if let Some(p) = program {
            let (buffer, count) = match self.programs.resident.entry(p.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let bytes = bytemuck::cast_slice(p.words());
                    let mut buffer = GpuBuffer::new(
                        self.device.clone(),
                        MemoryClass::Scene,
                        "Material program",
                        bytes.len() as u64,
                        vk::BufferUsageFlags::STORAGE_BUFFER,
                        MemoryLocation::CpuToGpu,
                    )?;
                    buffer.write_mapped(0, bytes)?;
                    e.insert((buffer, 0))
                }
            };
            *count += 1;
            address = buffer.device_address;
        }
        self.release_program(key);
        if let Some(p) = program {
            self.programs.bindings.insert(key, p.clone());
        }
        Ok(address)
    }
    pub(super) fn declare_programs(
        &self,
        frame: &mut engine_rhi_vulkan::ResourceFrame,
        site: engine_rhi_vulkan::ResourceSite,
    ) -> Result<()> {
        for (buffer, _) in self.programs.resident.values() {
            frame.buffer(buffer.handle, site, false)?;
        }
        Ok(())
    }
    pub fn material_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        for buffer in [
            &self.material_table_buf,
            &self.vt.vt_table_buf,
            &self.vt.svt_page_table_buf,
        ]
        .into_iter()
        .chain(self.programs.resident.values().map(|(b, _)| b))
        {
            access.push((
                rdg.track_buffer(buffer.handle),
                RdgBufferUsage::AllShaderStorageRead,
            ));
        }
    }
    /// Surface queries share the hit-table, material and lighting inputs.
    /// Track each BDA target even when only a small subset of rays hit it.
    pub fn secondary_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        slot: usize,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        self.rays.surface_reads(rdg, access);
        self.material_reads(rdg, access);
        let fb = &self.frame_bufs[slot];
        for buffer in [
            &fb.world_lights,
            &fb.world_light_grid,
            &fb.world_surface_buf,
            &fb.vis_frame_buf,
            &fb.lights_buf,
        ] {
            access.push((
                rdg.track_buffer(buffer.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
    }
    pub fn shadow_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        frame_slot: usize,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) -> u64 {
        let cutouts = self.rays.cutouts;
        if cutouts != 0 {
            self.rays.surface_reads(rdg, access);
            self.material_reads(rdg, access);
            access.push((
                rdg.track_buffer(self.frame_bufs[frame_slot].vis_frame_buf.handle),
                RdgBufferUsage::ComputeStorageRead,
            ));
        }
        cutouts
    }
    pub fn pooled_program_count(&self) -> usize {
        self.programs.resident.len()
    }
}
