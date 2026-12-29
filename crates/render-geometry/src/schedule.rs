//! Logical feature replacement boundaries. Traversal depth and Hi-Z levels
//! depend on this frame, so those systems produce one GPU node per level.
use super::*;
use engine_render_core::{
    GraphProduct, RenderBlackboard, RenderSystem, RenderSystemGraph, SystemSpec as S, prod,
};

#[derive(Clone, Copy)]
enum VisibilityStage {
    InstancePatches,
    Clear,
    Instances(Phase),
    Seed,
    Traverse(Phase),
    Occlusion(Phase),
    Prefix(Phase),
    ScatterSoft(Phase),
    ScatterHardware(Phase),
    Hardware(Phase),
    SoftTriangles(Phase),
    SoftBricks(Phase),
    TessClusters(Phase),
    TessPatchSplit(Phase),
    TessPatchRaster(Phase),
    HiZ(Phase),
}
use VisibilityStage::*;

const CLUSTER_TRAVERSAL_READS: &[&str] = &[
    prod::Instances::NAME,
    prod::View::NAME,
    prod::GeometryPages::NAME,
    prod::SkinBuffer::NAME,
    prod::Materials::NAME,
    prod::HiZ::NAME,
];

const CLUSTER_TRAVERSAL_WRITES: &[&str] = &[
    prod::NodeQueue::NAME,
    prod::Candidates::NAME,
    prod::DeferredNodes::NAME,
    prod::ClusterArgs::NAME,
];

const BRICK_SCATTER_READS: &[&str] = &[
    prod::Bricks::NAME,
    prod::DepthBuckets::NAME,
    prod::ClusterArgs::NAME,
];

pub fn add_visibility_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("InstancePatches")
            .reads(&[prod::SceneTables::NAME])
            .writes(&[prod::Instances::NAME]),
        InstancePatches,
    );
    g.add(
        S::new("VisibilityClear").writes(&[
            prod::Visibility::NAME,
            prod::DepthBuckets::NAME,
            prod::Counters::NAME,
            prod::ClusterArgs::NAME,
            prod::WantedPages::NAME,
            prod::GeometryFeedback::NAME,
        ]),
        Clear,
    );
    for phase in [Phase::Main, Phase::Recovery] {
        add_culling_systems(g, phase);
        add_brick_sort_systems(g, phase);
        add_raster_systems(g, phase);
        add_tessellation_systems(g, phase);
        add_hiz_system(g, phase);
    }
}

fn add_culling_systems(g: &mut RenderSystemGraph, phase: Phase) {
    g.add(
        S::new(phase.choose("InstanceCull", "InstanceRecovery"))
            .after(phase.choose(&["VisibilityClear"][..], &["HiZMid"][..]))
            .reads(&[
                prod::Instances::NAME,
                prod::HiZ::NAME,
                prod::DrawBatches::NAME,
                prod::View::NAME,
            ])
            .writes(&[
                prod::VisibleInstances::NAME,
                prod::DeferredInstances::NAME,
                prod::Counters::NAME,
            ]),
        Instances(phase),
    );
    if phase == Phase::Main {
        g.add(
            S::new("ClusterSeed")
                .after(&["VisibilityClear"])
                .reads(CLUSTER_TRAVERSAL_READS)
                .writes(CLUSTER_TRAVERSAL_WRITES),
            Seed,
        );
    }
    g.add(
        S::new(phase.choose("ClusterTraversal", "ClusterRecovery"))
            .after(phase.choose(&["ClusterSeed"][..], &["HiZMid"][..]))
            .reads(CLUSTER_TRAVERSAL_READS)
            .writes(CLUSTER_TRAVERSAL_WRITES),
        Traverse(phase),
    );
    g.add(
        S::new(phase.choose("ClusterOcclusion", "ClusterRetest"))
            .after(phase.choose(&["ClusterTraversal"][..], &["ClusterRecovery"][..]))
            .reads(&[
                prod::Candidates::NAME,
                prod::Instances::NAME,
                prod::View::NAME,
                prod::SkinBuffer::NAME,
                prod::HiZ::NAME,
                prod::Materials::NAME,
            ])
            .writes(&[
                prod::Triangles::NAME,
                prod::Bricks::NAME,
                prod::DepthBuckets::NAME,
                prod::ClusterArgs::NAME,
                prod::GeometryFeedback::NAME,
            ]),
        Occlusion(phase),
    );
}

fn add_brick_sort_systems(g: &mut RenderSystemGraph, phase: Phase) {
    let after_prefix = phase.choose(&["DepthPrefix"][..], &["RecoveryDepthPrefix"][..]);
    g.add(
        S::new(phase.choose("DepthPrefix", "RecoveryDepthPrefix"))
            .after(phase.choose(&["ClusterOcclusion"][..], &["ClusterRetest"][..]))
            .writes(&[prod::DepthBuckets::NAME]),
        Prefix(phase),
    );
    g.add(
        S::new(phase.choose("SortSoftBricks", "RecoverySortSoftBricks"))
            .after(after_prefix)
            .reads(BRICK_SCATTER_READS)
            .writes(&[prod::SortedSoft::NAME]),
        ScatterSoft(phase),
    );
    g.add(
        S::new(phase.choose("SortHardwareBricks", "RecoverySortHardwareBricks"))
            .after(after_prefix)
            .reads(BRICK_SCATTER_READS)
            .writes(&[prod::SortedHardware::NAME]),
        ScatterHardware(phase),
    );
}

fn add_raster_systems(g: &mut RenderSystemGraph, phase: Phase) {
    g.add(
        S::new(phase.choose("HardwareRaster", "RecoveryHardwareRaster"))
            .after(phase.choose(
                &["InstanceCull", "SortHardwareBricks"][..],
                &["InstanceRecovery", "RecoverySortHardwareBricks"][..],
            ))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
                prod::RvtPages::NAME,
                prod::ClusterArgs::NAME,
                prod::VisibleInstances::NAME,
                prod::Triangles::NAME,
                prod::SortedHardware::NAME,
            ])
            .writes(&[prod::Visibility::NAME, prod::Depth::NAME]),
        Hardware(phase),
    );
    g.add(
        S::new(phase.choose("SoftTriangles", "RecoverySoftTriangles"))
            .after(phase.choose(&["ClusterOcclusion"][..], &["ClusterRetest"][..]))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::RvtPages::NAME,
                prod::Triangles::NAME,
                prod::ClusterArgs::NAME,
            ])
            .writes(&[prod::Visibility::NAME]),
        SoftTriangles(phase),
    );
    g.add(
        S::new(phase.choose("SoftBricks", "RecoverySoftBricks"))
            .after(phase.choose(&["SortSoftBricks"][..], &["RecoverySortSoftBricks"][..]))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::SortedSoft::NAME,
            ])
            .writes(&[prod::Visibility::NAME, prod::ClusterArgs::NAME]),
        SoftBricks(phase),
    );
}

fn add_tessellation_systems(g: &mut RenderSystemGraph, phase: Phase) {
    g.add(
        S::new(phase.choose("TessClusters", "RecoveryTessClusters"))
            .after(phase.choose(&["ClusterOcclusion"][..], &["ClusterRetest"][..]))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
                prod::RvtPages::NAME,
                prod::Triangles::NAME,
            ])
            .writes(&[
                prod::Visibility::NAME,
                prod::TessPatches::NAME,
                prod::ClusterArgs::NAME,
            ]),
        TessClusters(phase),
    );
    g.add(
        S::new(phase.choose("TessPatchSplit", "RecoveryTessPatchSplit"))
            .after(phase.choose(&["TessClusters"][..], &["RecoveryTessClusters"][..]))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::HiZ::NAME,
                prod::Triangles::NAME,
                prod::TessPatches::NAME,
            ])
            .writes(&[
                prod::TessPatches::NAME,
                prod::VisiblePatches::NAME,
                prod::ClusterArgs::NAME,
            ]),
        TessPatchSplit(phase),
    );
    g.add(
        S::new(phase.choose("TessPatchRaster", "RecoveryTessPatchRaster"))
            .after(phase.choose(&["TessPatchSplit"][..], &["RecoveryTessPatchSplit"][..]))
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::TexturePages::NAME,
                prod::RvtPages::NAME,
                prod::Triangles::NAME,
                prod::TessPatches::NAME,
                prod::VisiblePatches::NAME,
                prod::ClusterArgs::NAME,
            ])
            .writes(&[prod::Visibility::NAME]),
        TessPatchRaster(phase),
    );
}

fn add_hiz_system(g: &mut RenderSystemGraph, phase: Phase) {
    g.add(
        S::new(phase.choose("HiZMid", "HiZFinal"))
            .after(phase.choose(
                &[
                    "HardwareRaster",
                    "SoftTriangles",
                    "SoftBricks",
                    "TessPatchRaster",
                ][..],
                &[
                    "RecoveryHardwareRaster",
                    "RecoverySoftTriangles",
                    "RecoverySoftBricks",
                    "RecoveryTessPatchRaster",
                ][..],
            ))
            .reads(&[prod::Visibility::NAME, prod::View::NAME])
            .writes(&[prod::HiZ::NAME]),
        HiZ(phase),
    );
}

impl RenderSystem for VisibilityStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let scene = env.gpu_scene;
        let has_traditional =
            scene.world.active_instance_count > 0 && !scene.world.draw_batches.is_empty();
        match *self {
            InstancePatches => scene.world.dirty_patch_count > 0,
            Clear | Hardware(Phase::Main) | HiZ(Phase::Main) => true,
            Hardware(Phase::Recovery) | HiZ(Phase::Recovery) => {
                has_traditional || scene.clusters_active()
            }
            Instances(_) => has_traditional,
            Prefix(_) | ScatterSoft(_) | ScatterHardware(_) | SoftBricks(_) => {
                scene.clusters_active() && scene.has_voxel_bricks()
            }
            TessClusters(_) | TessPatchSplit(_) | TessPatchRaster(_) => {
                scene.clusters_active() && scene.has_tessellation()
            }
            _ => scene.clusters_active(),
        }
    }
    fn record(
        &self,
        env: &RenderContext,
        gpu: &mut GpuSystemGraph,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        let scene = env.gpu_scene;
        let pipes = pipelines::GeometryPipelines::get(env)?;
        let mut ctx = Geometry {
            env,
            scene,
            fb: env.frame_buffers(),
            pipes,
            audit: env.config.geometry.raster_audit,
            gpu,
        };
        match *self {
            InstancePatches => ctx.patches(),
            Clear => ctx.clear(),
            Instances(p) => ctx.instances(p)?,
            Seed => ctx.seed()?,
            Traverse(p) => ctx.traverse(p)?,
            Occlusion(p) => ctx.occlusion(p)?,
            Prefix(p) => ctx.prefix(p)?,
            ScatterSoft(p) => ctx.scatter(p, false)?,
            ScatterHardware(p) => ctx.scatter(p, true)?,
            Hardware(p) => raster::hardware(env, ctx.gpu, &ctx.pipes, bb.depth_reverse_z, p)?,
            SoftTriangles(p) => ctx.software(p, false)?,
            SoftBricks(p) => ctx.software(p, true)?,
            TessClusters(p) => ctx.tess_clusters(p)?,
            TessPatchSplit(p) => ctx.tess_patch_split(p)?,
            TessPatchRaster(p) => ctx.tess_patch_rasterize(p)?,
            HiZ(p) => ctx.hiz(
                p,
                p == Phase::Recovery
                    && env
                        .config
                        .options
                        .rays
                        .screen_first(scene.world.rays.surface() != 0),
            ),
        }
        Ok(())
    }
}
