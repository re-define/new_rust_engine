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
        let Some(program) = self.world.programs.bindings.remove(&key) else {
            return;
        };
        let (_, count) = self.world.programs.resident.get_mut(&program).unwrap();
        *count -= 1;
        if *count == 0 {
            let (old, _) = self.world.programs.resident.remove(&program).unwrap();
            self.shared
                .deletions
                .push(self.shared.device.reserved_graphics_timeline(), old);
        }
    }
    pub(super) fn bind_program(
        &mut self,
        key: MaterialKey,
        program: Option<&Arc<SurfaceProgram>>,
    ) -> Result<u64> {
        if self.world.programs.bindings.get(&key) == program {
            return Ok(program.map_or(0, |p| self.world.programs.resident[p].0.device_address));
        }
        let mut address = 0;
        if let Some(p) = program {
            let (buffer, count) = match self.world.programs.resident.entry(p.clone()) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => {
                    let bytes = bytemuck::cast_slice(p.words());
                    let mut buffer = GpuBuffer::new(
                        self.shared.device.clone(),
                        MemoryClass::Scene,
                        "Material program",
                        bytes.len() as u64,
                        BufferUsage::STORAGE_BUFFER,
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
            self.world.programs.bindings.insert(key, p.clone());
        }
        Ok(address)
    }
    pub(super) fn declare_programs(
        &self,
        frame: &mut dyn engine_rhi::ResourceAuditFrame,
        site: engine_rhi::ResourceSiteDesc,
    ) -> Result<()> {
        for (buffer, _) in self.world.programs.resident.values() {
            frame.audit_buffer(buffer.handle, site, false)?;
        }
        Ok(())
    }
    pub fn material_reads(
        &self,
        rdg: &mut GpuSystemGraph,
        access: &mut Vec<(RdgBufferId, RdgBufferUsage)>,
    ) {
        for buffer in [
            &self.world.material_table_buf,
            &self.world.vt.vt_table_buf,
            &self.world.vt.svt_page_table_buf,
        ]
        .into_iter()
        .chain(self.world.programs.resident.values().map(|(b, _)| b))
        {
            access.push((
                rdg.track_buffer(buffer.handle),
                RdgBufferUsage::AllShaderStorageRead,
            ));
        }
    }
    pub fn pooled_program_count(&self) -> usize {
        self.world.programs.resident.len()
    }
}
