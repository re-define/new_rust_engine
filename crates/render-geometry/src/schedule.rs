//! Logical feature replacement boundaries. Traversal depth and Hi-Z levels
//! depend on this frame, so those systems produce one GPU node per level.
use super::*;
use engine_render_core::{RenderSystemGraph, SystemSpec as S};

#[derive(Clone, Copy)]
pub(crate) enum VisibilityStage {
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
    HiZ(Phase),
}
use VisibilityStage::*;
pub fn add_visibility_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("InstancePatches")
            .reads(&["SceneTables"])
            .writes(&["Instances"]),
        InstancePatches,
    );
    g.add(
        S::new("VisibilityClear").writes(&[
            "Visibility",
            "DepthBuckets",
            "Counters",
            "ClusterArgs",
            "WantedPages",
            "GeometryFeedback",
        ]),
        Clear,
    );
    for phase in [Phase::Main, Phase::Recovery] {
        let instances = phase.choose("InstanceCull", "InstanceRecovery");
        let traverse = phase.choose("ClusterTraversal", "ClusterRecovery");
        let cut = phase.choose("ClusterOcclusion", "ClusterRetest");
        let prefix = phase.choose("DepthPrefix", "RecoveryDepthPrefix");
        let soft = phase.choose("SortSoftBricks", "RecoverySortSoftBricks");
        let hardware = phase.choose("SortHardwareBricks", "RecoverySortHardwareBricks");
        let raster = phase.choose("HardwareRaster", "RecoveryHardwareRaster");
        let triangles = phase.choose("SoftTriangles", "RecoverySoftTriangles");
        let bricks = phase.choose("SoftBricks", "RecoverySoftBricks");
        let hiz = phase.choose("HiZMid", "HiZFinal");
        g.add(
            S::new(instances)
                .reads(&["Instances", "HiZ", "DrawBatches", "View"])
                .writes(&["VisibleInstances", "DeferredInstances", "Counters"]),
            Instances(phase),
        );
        if phase == Phase::Main {
            g.add(
                S::new("ClusterSeed")
                    .reads(&[
                        "Instances",
                        "View",
                        "GeometryPages",
                        "SkinBuffer",
                        "Materials",
                        "HiZ",
                    ])
                    .writes(&["NodeQueue", "Candidates", "ClusterArgs", "DeferredNodes"]),
                Seed,
            );
        }
        g.add(
            S::new(traverse)
                .reads(&[
                    "Instances",
                    "View",
                    "GeometryPages",
                    "SkinBuffer",
                    "HiZ",
                    "Materials",
                ])
                .writes(&["NodeQueue", "Candidates", "DeferredNodes", "ClusterArgs"]),
            Traverse(phase),
        );
        g.add(
            S::new(cut)
                .reads(&[
                    "Candidates",
                    "Instances",
                    "View",
                    "SkinBuffer",
                    "HiZ",
                    "Materials",
                ])
                .writes(&[
                    "Triangles",
                    "Bricks",
                    "DepthBuckets",
                    "ClusterArgs",
                    "GeometryFeedback",
                ]),
            Occlusion(phase),
        );
        g.add(S::new(prefix).writes(&["DepthBuckets"]), Prefix(phase));
        g.add(
            S::new(soft)
                .reads(&["Bricks", "DepthBuckets", "ClusterArgs"])
                .writes(&["SortedSoft"]),
            ScatterSoft(phase),
        );
        g.add(
            S::new(hardware)
                .reads(&["Bricks", "DepthBuckets", "ClusterArgs"])
                .writes(&["SortedHardware"]),
            ScatterHardware(phase),
        );
        g.add(
            S::new(raster)
                .reads(&[
                    "View",
                    "Instances",
                    "SkinBuffer",
                    "Materials",
                    "TexturePages",
                    "ClusterArgs",
                    "VisibleInstances",
                    "Triangles",
                    "SortedHardware",
                ])
                .writes(&["Visibility", "Depth"]),
            Hardware(phase),
        );
        g.add(
            S::new(triangles)
                .reads(&[
                    "View",
                    "Instances",
                    "SkinBuffer",
                    "Triangles",
                    "ClusterArgs",
                ])
                .writes(&["Visibility"]),
            SoftTriangles(phase),
        );
        g.add(
            S::new(bricks)
                .reads(&["View", "Instances", "SkinBuffer", "SortedSoft"])
                .writes(&["Visibility", "ClusterArgs"]),
            SoftBricks(phase),
        );
        g.add(
            S::new(hiz).reads(&["Visibility", "View"]).writes(&["HiZ"]),
            HiZ(phase),
        );
    }
}
impl RenderSystem for VisibilityStage {
    fn is_enabled(&self, env: &RenderContext) -> bool {
        let scene = env.gpu_scene;
        let has_traditional = scene.active_instance_count > 0 && !scene.draw_batches.is_empty();
        match *self {
            InstancePatches => scene.dirty_patch_count > 0,
            Clear | Hardware(Phase::Main) | HiZ(Phase::Main) => true,
            Hardware(Phase::Recovery) | HiZ(Phase::Recovery) => {
                has_traditional || scene.clusters_active()
            }
            Instances(_) => has_traditional,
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
        let pipes = crate::pipelines::GeometryPipelines::get(env)?;
        let mut ctx = Geometry {
            scene,
            fb: env.frame_buffers(),
            pipes,
            audit: env.config.geometry.raster_audit,
            gpu,
        };
        match *self {
            InstancePatches => ctx.patches(),
            Clear => ctx.clear(),
            Instances(p) => ctx.instances(p),
            Seed => ctx.seed(),
            Traverse(p) => ctx.traverse(p)?,
            Occlusion(p) => ctx.occlusion(p),
            Prefix(p) => ctx.prefix(p),
            ScatterSoft(p) => ctx.scatter(p, false),
            ScatterHardware(p) => ctx.scatter(p, true),
            Hardware(p) => raster::hardware(
                env,
                ctx.gpu,
                &ctx.pipes,
                bb.depth_reverse_z,
                p,
                scene.clusters_active(),
            )?,
            SoftTriangles(p) => ctx.software(p, false),
            SoftBricks(p) => ctx.software(p, true),
            HiZ(p) => ctx.hiz(
                p,
                p == Phase::Recovery
                    && env
                        .config
                        .options
                        .rays
                        .screen_first(scene.rays.surface() != 0),
            ),
        }
        Ok(())
    }
}
