//! Shading bins map one-to-one to indirect command slots in the GPU ABI.
use super::{MaterialPipelines, MaterialResolvePush};
use anyhow::Result;
use engine_assets::ShadingModel;
use engine_render_core::{
    DispatchSize, GpuCommand, RenderContext,
    layout::{MATERIAL_BIN_COUNT, MATERIAL_PBR_EXTENDED},
};
use engine_rhi::PipelineHandle;

/// Material dispatch slot. Plugins can replace its descriptor and pipeline through
/// [`MaterialPassRegistry`] while retaining the GPU classification layout.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct MaterialBinId(pub usize);

impl MaterialBinId {
    pub const PBR: Self = Self(ShadingModel::PBR.id() as usize);
    pub const TOON: Self = Self(ShadingModel::TOON.id() as usize);
    pub const FOLIAGE: Self = Self(ShadingModel::FOLIAGE.id() as usize);
    pub const WATER: Self = Self(ShadingModel::WATER.id() as usize);
    pub const EMITTER: Self = Self(ShadingModel::EMITTER.id() as usize);
    pub const TERRAIN: Self = Self(ShadingModel::TERRAIN.id() as usize);
    pub const PBR_EXTENDED: Self = Self(MATERIAL_PBR_EXTENDED);
}

#[derive(Clone, Copy)]
enum MaterialBinPipeline {
    Builtin(fn(&MaterialPipelines) -> PipelineHandle),
    Custom(fn(&RenderContext) -> Result<PipelineHandle>),
}

/// Registration record describing a single pixel-bin shading pass.
#[derive(Clone, Copy)]
pub struct MaterialBinDesc {
    pub id: MaterialBinId,
    pub name: &'static str,
    pipeline: MaterialBinPipeline,
}

impl MaterialBinDesc {
    const fn builtin(
        id: MaterialBinId,
        name: &'static str,
        pipeline: fn(&MaterialPipelines) -> PipelineHandle,
    ) -> Self {
        Self {
            id,
            name,
            pipeline: MaterialBinPipeline::Builtin(pipeline),
        }
    }

    /// Create a custom external pixel-bin descriptor for a plugin-provided shading pass.
    pub const fn custom(
        id: MaterialBinId,
        name: &'static str,
        pipeline: fn(&RenderContext) -> Result<PipelineHandle>,
    ) -> Self {
        Self {
            id,
            name,
            pipeline: MaterialBinPipeline::Custom(pipeline),
        }
    }

    pub(super) fn build_command(
        self,
        env: &RenderContext,
        pipes: &MaterialPipelines,
        pc: &MaterialResolvePush,
        size: DispatchSize,
    ) -> Result<GpuCommand> {
        let handle = match self.pipeline {
            MaterialBinPipeline::Builtin(f) => f(pipes),
            MaterialBinPipeline::Custom(f) => f(env)?,
        };
        Ok(size.command(handle, pc, false))
    }
}

/// Registry of pixel-bin shading passes consumed by [`crate::add_material_systems_with`].
#[derive(Clone)]
pub struct MaterialPassRegistry {
    bins: [MaterialBinDesc; MATERIAL_BIN_COUNT],
}

impl MaterialPassRegistry {
    pub fn builtin() -> Self {
        Self {
            bins: [
                MaterialBinDesc::builtin(MaterialBinId::PBR, "MaterialShadeBin_Pbr", |p| {
                    p.material_resolve_pbr
                }),
                MaterialBinDesc::builtin(MaterialBinId::TOON, "MaterialShadeBin_Toon", |p| {
                    p.material_resolve_toon
                }),
                MaterialBinDesc::builtin(MaterialBinId::FOLIAGE, "MaterialShadeBin_Foliage", |p| {
                    p.material_resolve_foliage
                }),
                MaterialBinDesc::builtin(MaterialBinId::WATER, "MaterialShadeBin_Water", |p| {
                    p.material_resolve_water
                }),
                MaterialBinDesc::builtin(MaterialBinId::EMITTER, "MaterialShadeBin_Emitter", |p| {
                    p.material_resolve_emitter
                }),
                MaterialBinDesc::builtin(MaterialBinId::TERRAIN, "MaterialShadeBin_Terrain", |p| {
                    p.material_resolve_terrain
                }),
                MaterialBinDesc::builtin(
                    MaterialBinId::PBR_EXTENDED,
                    "MaterialShadeBin_PbrExtended",
                    |p| p.material_resolve_pbr_extended,
                ),
            ],
        }
    }

    /// Override a slot supported by the material classification and reserve shaders.
    /// Adding a slot requires extending the GPU ABI and the shader variants first.
    pub fn register(&mut self, desc: MaterialBinDesc) {
        let id = desc.id.0;
        assert!(
            id < MATERIAL_BIN_COUNT,
            "material bin {id} exceeds GPU ABI capacity"
        );
        assert!(
            self.bins
                .iter()
                .all(|b| b.id == desc.id || b.name != desc.name),
            "duplicate material pass name {}",
            desc.name
        );
        self.bins[id] = desc;
    }

    pub fn bins(&self) -> &[MaterialBinDesc] {
        &self.bins
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ShadeBindings;
    use engine_render_core::{
        GpuSystemGraph, RdgBufferRange, RdgBufferUsage, RdgImageAccess, RdgQueue, RdgUsage,
        RenderImageResource,
    };
    use engine_rhi::{
        AccessFlags, BufferHandle, CompiledPassSubmit, Extent3D, Format, ImageAspect, ImageHandle,
        ImageLayout, ImageViewHandle,
    };

    #[test]
    fn override_uses_the_same_slot_as_the_reserve_shader() {
        let mut graph = GpuSystemGraph::new();
        let [albedo, normal, motion, atlas] = [1, 2, 3, 4].map(|id| {
            graph.register_image(
                RenderImageResource {
                    image: ImageHandle::from_raw(id),
                    view: ImageViewHandle::from_raw(id),
                    format: Format::R16G16B16A16Sfloat,
                    aspect: ImageAspect::COLOR,
                    extent: Extent3D {
                        width: 8,
                        height: 8,
                        depth: 1,
                    },
                    mip_levels: 1,
                    array_layers: 1,
                    sampled_slot: id as u32,
                    storage_slot: id as u32,
                },
                ImageLayout::Undefined,
            )
        });
        let args = BufferHandle::from_raw(5);
        let args_buffer = graph.track_buffer(args);
        let list = BufferHandle::from_raw(6);
        let pixels = graph.track_buffer(list);
        graph.fill_buffer("Reserve", args_buffer, 0);
        graph.fill_buffer("Scatter", pixels, 0);
        graph.add_system(
            "Bake",
            RdgQueue::Graphics,
            vec![RdgImageAccess::all(atlas, RdgUsage::ComputeStorageWrite)],
            vec![],
            GpuCommand::compute(PipelineHandle::null(), &(), [1; 3]),
            false,
        );
        let bindings = ShadeBindings {
            sampled_images: vec![RdgImageAccess::all(atlas, RdgUsage::ShaderSampledRead)],
            buffers: vec![RdgBufferRange::whole(
                pixels,
                RdgBufferUsage::ComputeStorageRead,
            )],
            args_buffer,
        };
        let mut registry = MaterialPassRegistry::builtin();
        let extended = MaterialBinId::PBR_EXTENDED;
        registry.register(MaterialBinDesc::custom(
            extended,
            "CustomPbr",
            |_| unreachable!(),
        ));
        for desc in registry.bins() {
            let command = bindings
                .dispatch(desc.id)
                .command(PipelineHandle::null(), &(), false);
            bindings.submit(&mut graph, desc.name, [albedo, normal, motion], command);
        }
        graph.mark_external_output(albedo);
        let (packet, _) = graph.compile(1, vec![]).unwrap();
        let mut dispatched = 0;
        for pass in packet.batches.iter().flat_map(|batch| &batch.passes) {
            let CompiledPassSubmit::ComputeDispatchIndirect {
                name,
                barriers,
                args_buffer,
                args_offset,
                ..
            } = pass
            else {
                continue;
            };
            assert_eq!(*name, registry.bins()[dispatched].name);
            assert_eq!(*name == "CustomPbr", dispatched == extended.0);
            assert_eq!(*args_buffer, args);
            assert_eq!(*args_offset, dispatched as u64 * 16);
            if dispatched == 0 {
                assert!(barriers.buffer_barriers.iter().any(|b| b.buffer == args
                    && b.dst_access.contains(AccessFlags::INDIRECT_COMMAND_READ)));
                assert!(
                    barriers.buffer_barriers.iter().any(|b| b.buffer == list
                        && b.dst_access.contains(AccessFlags::SHADER_STORAGE_READ))
                );
                assert!(
                    barriers
                        .image_barriers
                        .iter()
                        .any(|b| b.image == ImageHandle::from_raw(4)
                            && b.dst_access.contains(AccessFlags::SHADER_SAMPLED_READ))
                );
            } else {
                assert!(
                    barriers.image_barriers.is_empty(),
                    "disjoint bins must overlap"
                );
            }
            dispatched += 1;
        }
        assert_eq!(dispatched, registry.bins().len());
    }

    #[test]
    #[should_panic(expected = "exceeds GPU ABI capacity")]
    fn rejects_out_of_range_indirect_dispatch_before_graph_recording() {
        MaterialPassRegistry::builtin().register(MaterialBinDesc::custom(
            MaterialBinId(MATERIAL_BIN_COUNT),
            "OutOfBounds",
            |_| unreachable!(),
        ));
    }
}
