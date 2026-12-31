//! Pre-cull graph input validation and physical transient alias conflict checking / DAG linking.

use crate::types::ranges_overlap;
use crate::{
    DispatchSize, GpuCommand, GpuSystem, GpuSystemGraph, RdgAliasRegion, RdgBufferRange,
    RdgBufferUsage, RdgQueue,
};
use anyhow::ensure;
use engine_core::system_graph::Dependencies;

#[inline]
const fn valid_subresource_range(base: u32, count: u32, total: u32) -> bool {
    if count == 0 {
        base == 0
    } else {
        base < total && count <= total - base
    }
}

fn validate_pass_command(
    system: &GpuSystem,
    pass_buffers: &[RdgBufferRange],
) -> anyhow::Result<()> {
    let name = system.name;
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
            let args = RdgBufferRange::dispatch_args(args_buffer, args_offset);
            ensure!(
                args_offset.checked_add(args.size).is_some(),
                "{name} indirect argument range overflows at byte {args_offset} on {args_buffer:?}"
            );
            ensure!(
                system
                    .buffer_slice(pass_buffers)
                    .iter()
                    .any(|r| r.covers(args)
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
            let same_overlap = src == dst && ranges_overlap(src_offset, size, dst_offset, size);
            ensure!(
                !same_overlap && size != 0,
                "{name} needs non-overlapping copy ranges and a non-empty copy"
            );
        }
        _ => {}
    }
    Ok(())
}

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
                    valid_subresource_range(access.base_mip, access.mip_count, mips),
                    "{name} uses invalid mip range {} + {} of {mips} on image {}",
                    access.base_mip,
                    access.mip_count,
                    access.id.0
                );
                ensure!(
                    valid_subresource_range(access.base_layer, access.layer_count, layers),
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
            validate_pass_command(system, &self.pass_buffers)?;
        }
        Ok(())
    }
}

/// Logical dependency edges also need the stage of the *other* resource
/// when the two users end up on different queues. Queue eligibility alone
/// cannot tell us that before scheduling and fallback have finished.
pub(super) struct AliasEdge {
    pub from: usize,
    pub to: usize,
    pub target: usize,
}

pub(super) fn validate_and_link_aliases(
    kind: &str,
    users: &[Vec<usize>],
    alias_of: impl Fn(usize) -> Option<RdgAliasRegion>,
    is_external: impl Fn(usize) -> bool,
    systems: &[GpuSystem],
    dependencies: &mut Dependencies,
    multi_queue: bool,
) -> anyhow::Result<Vec<AliasEdge>> {
    let mut cross_queue = Vec::new();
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
            let (first_id, first, target, second) = if a[0] < b[0] {
                (i, a, j, b)
            } else {
                (j, b, i, a)
            };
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
                            cross_queue.push(AliasEdge { from, to, target });
                        }
                    }
                }
            }
        }
    }
    Ok(cross_queue)
}
