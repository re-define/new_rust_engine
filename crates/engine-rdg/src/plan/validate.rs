//! Pre-cull graph input validation and physical transient alias conflict checking / DAG linking.

use crate::{
    DispatchSize, GpuCommand, GpuSystem, GpuSystemGraph, RdgAliasRegion, RdgBufferUsage, RdgQueue,
};
use anyhow::ensure;
use engine_core::system_graph::Dependencies;

impl GpuSystemGraph {
    pub(super) fn validate_accesses(&self) -> anyhow::Result<()> {
        for id in &self.external_outputs {
            ensure!(
                (id.0 as usize) < self.images.len(),
                "unknown external image {id:?}"
            );
        }
        for id in &self.external_buffer_outputs {
            ensure!(
                (id.0 as usize) < self.buffers.len(),
                "unknown external buffer {id:?}"
            );
        }
        for (i, image) in self.images.iter().enumerate() {
            if let Some(region) = image.alias {
                ensure!(
                    region.byte_start < region.byte_end,
                    "invalid alias for image {i} on heap {}",
                    region.heap_id
                );
            }
        }
        for (i, buffer) in self.buffers.iter().enumerate() {
            if let Some(region) = buffer.alias {
                ensure!(
                    region.byte_start < region.byte_end,
                    "invalid alias for buffer {i} on heap {}",
                    region.heap_id
                );
            }
        }
        for system in &self.passes {
            let name = system.name;
            for access in system.image_slice(&self.pass_images) {
                let Some(image) = self.images.get(access.id.0 as usize) else {
                    anyhow::bail!("{name} uses unknown image {:?}", access.id);
                };
                let mips = image.mip_count() as u32;
                let layers = image.layer_count() as u32;
                ensure!(
                    if access.mip_count == 0 {
                        access.base_mip == 0
                    } else {
                        access.base_mip < mips && access.mip_count <= mips - access.base_mip
                    },
                    "{name} uses invalid mip range {} + {} of {mips} on image {}",
                    access.base_mip,
                    access.mip_count,
                    access.id.0
                );
                ensure!(
                    if access.layer_count == 0 {
                        access.base_layer == 0
                    } else {
                        access.base_layer < layers
                            && access.layer_count <= layers - access.base_layer
                    },
                    "{name} uses invalid layer range {} + {} of {layers} on image {}",
                    access.base_layer,
                    access.layer_count,
                    access.id.0
                );
            }
            for br in system.buffer_slice(&self.pass_buffers) {
                ensure!(
                    (br.id.0 as usize) < self.buffers.len(),
                    "{name} uses unknown buffer {:?}",
                    br.id
                );
            }
            match system.kind {
                GpuCommand::Dispatch {
                    size:
                        DispatchSize::Indirect {
                            args_buffer,
                            args_offset,
                        },
                    ..
                } => {
                    ensure!(
                        args_offset.is_multiple_of(4),
                        "{name} indirect offset is not word aligned"
                    );
                    ensure!(
                        system
                            .buffer_slice(&self.pass_buffers)
                            .iter()
                            .any(|r| r.id == args_buffer
                                && matches!(
                                    r.usage,
                                    RdgBufferUsage::IndirectArgsRead
                                        | RdgBufferUsage::IndirectAndComputeRead
                                        | RdgBufferUsage::IndirectAndComputeReadWrite
                                )),
                        "{name} uses conflicting indirect arguments on {args_buffer:?}"
                    );
                }
                GpuCommand::CopyBuffer {
                    src,
                    src_offset,
                    dst,
                    dst_offset,
                    size,
                } => {
                    let same_overlap = src == dst
                        && src_offset < dst_offset.saturating_add(size)
                        && dst_offset < src_offset.saturating_add(size);
                    ensure!(
                        !same_overlap && size != 0,
                        "{name} needs non-overlapping copy ranges and a non-empty copy"
                    );
                }
                _ => {}
            }
        }
        Ok(())
    }
}

pub(super) fn validate_and_link_aliases(
    kind: &str,
    users: &[Vec<usize>],
    alias_of: impl Fn(usize) -> Option<RdgAliasRegion>,
    is_external: impl Fn(usize) -> bool,
    systems: &[GpuSystem],
    dependencies: &mut Dependencies,
    multi_queue: bool,
) -> anyhow::Result<()> {
    for (i, a) in users.iter().enumerate().filter(|(_, u)| !u.is_empty()) {
        let region = alias_of(i).unwrap();
        for (j, b) in users
            .iter()
            .enumerate()
            .skip(i + 1)
            .filter(|(_, u)| !u.is_empty())
        {
            if !region.overlaps(alias_of(j).unwrap()) {
                continue;
            }
            let (first_id, first, second) = if a[0] < b[0] { (i, a, b) } else { (j, b, a) };
            let end = *first.last().unwrap();
            ensure!(
                end < second[0] && !is_external(first_id),
                "overlapping live {kind}s {i} and {j} in transient heap {} between {} and {}",
                region.heap_id,
                systems[end].name,
                systems[second[0]].name
            );
            dependencies.add(end, second[0]);
            if multi_queue {
                for &from in first {
                    for &to in second {
                        if systems[from].queue != RdgQueue::Graphics
                            || systems[to].queue != RdgQueue::Graphics
                        {
                            dependencies.add(from, to);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}
