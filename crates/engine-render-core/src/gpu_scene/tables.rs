//! One ordered update per dirty slot. Adjacent slots share one transfer command.
use super::*;

fn stage_table<T: bytemuck::Pod>(
    table: &mut BTreeMap<u32, T>,
    buffer: vk::Buffer,
    staging: &mut StagingRingBuffer,
    copies: &mut Vec<StagingCopyCmd>,
) -> Result<()> {
    if table.is_empty() {
        return Ok(());
    }
    let mut values = Vec::with_capacity(table.len());
    let mut iter = table.iter().peekable();
    while let Some((&start, &first)) = iter.next() {
        values.clear();
        values.push(first);
        while let Some((_, &next)) = iter.next_if(|(slot, _)| **slot == start + values.len() as u32)
        {
            values.push(next);
        }
        let slice = bytemuck::cast_slice(&values);
        let alloc = staging.allocate_and_write(slice, 16)?.ok_or_else(|| {
            anyhow::anyhow!(
                "staging ring exhausted while updating {} slots of {}",
                values.len(),
                std::any::type_name::<T>()
            )
        })?;
        copies.push(StagingCopyCmd {
            src_buffer: alloc.buffer,
            src_offset: alloc.offset,
            dst_buffer: buffer,
            dst_offset: u64::from(start) * std::mem::size_of::<T>() as u64,
            size: alloc.size,
        });
    }
    table.clear();
    Ok(())
}

impl GpuSceneCache {
    /// Scene tables are required by this frame. Upload before optional streaming traffic.
    pub(crate) fn stage_scene_tables(
        &mut self,
        staging: &mut StagingRingBuffer,
        cur_tl: u64,
        copies: &mut Vec<StagingCopyCmd>,
    ) -> Result<()> {
        let before = copies.len();
        stage_table(
            &mut self.pending_mat_uploads,
            self.material_table_buf.handle,
            staging,
            copies,
        )?;
        stage_table(
            &mut self.pending_mesh_uploads,
            self.mesh_table_buf.handle,
            staging,
            copies,
        )?;
        stage_table(
            &mut self.pending_assembly_uploads,
            self.assembly_transforms_buf.handle,
            staging,
            copies,
        )?;
        if copies.len() != before {
            staging.mark_submitted(cur_tl);
        }
        Ok(())
    }
}
