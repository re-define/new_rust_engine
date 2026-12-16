//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{RayShadows, Vsm};
use engine_render_core::{RenderSystemGraph, SystemSpec as S};

/// Both backends publish ShadowMask. Only the selected backend records work.
pub fn add_shadow_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RayShadow")
            .reads(&["GBuffer", "Visibility", "TLAS", "View", "Materials"])
            .writes(&["ShadowMask"]),
        RayShadows,
    );
    g.add(
        S::new("VsmClearMask").writes(&["DynamicMask"]),
        Vsm::ClearMask,
    );
    g.add(
        S::new("VsmInvalidate")
            .reads(&[
                "Instances",
                "ShadowView",
                "SkinBuffer",
                "Materials",
                "GeometryPages",
            ])
            .writes(&["DynamicMask"]),
        Vsm::Invalidate,
    );
    g.add(
        S::new("VsmMark")
            .after(&["HiZFinal"])
            .reads(&["Visibility", "ShadowView"])
            .writes(&["WantedPages"]),
        Vsm::Mark,
    );
    g.add(
        S::new("VsmAllocate")
            .reads(&["WantedPages", "DynamicMask"])
            .writes(&["VsmMapping", "DirtyPages"]),
        Vsm::Allocate,
    );
    g.add(
        S::new("ShadowTraversal")
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "WantedPages",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "Candidates", "ClusterArgs"]),
        Vsm::Traverse,
    );
    g.add(
        S::new("ShadowCull")
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "Candidates",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "ShadowJobs", "ClusterArgs", "GeometryFeedback"]),
        Vsm::Cull,
    );
    g.add(
        S::new("ShadowCheck").writes(&["ShadowJobs", "VsmMapping", "ClusterArgs"]),
        Vsm::Check,
    );
    g.add(
        S::new("ShadowRetry")
            .reads(&[
                "GeometryPages",
                "VsmMapping",
                "WantedPages",
                "Instances",
                "Materials",
                "SkinBuffer",
            ])
            .writes(&["NodeQueue", "ShadowJobs", "ClusterArgs", "GeometryFeedback"]),
        Vsm::Retry,
    );
    g.add(
        S::new("ShadowCheckRetry").writes(&["ShadowJobs", "VsmMapping", "ClusterArgs"]),
        Vsm::CheckRetry,
    );
    g.add(
        S::new("IndexedShadowCull")
            .reads(&["Instances", "VsmMapping", "WantedPages", "DrawBatches"])
            .writes(&["IndexedShadowLists"]),
        Vsm::Indexed,
    );
    g.add(
        S::new("VsmClearTiles")
            .reads(&["DirtyPages"])
            .writes(&["VsmDepth"]),
        Vsm::ClearTiles,
    );
    g.add(
        S::new("VsmRasterNear")
            .reads(&[
                "VsmMapping",
                "NodeQueue",
                "ShadowJobs",
                "IndexedShadowLists",
                "SkinBuffer",
            ])
            .writes(&["VsmDepth"]),
        Vsm::RasterNear,
    );
    g.add(
        S::new("VsmRasterFar")
            .reads(&[
                "NodeQueue",
                "ShadowJobs",
                "IndexedShadowLists",
                "SkinBuffer",
            ])
            .writes(&["FarDepth"]),
        Vsm::RasterFar,
    );
    g.add(
        S::new("VsmMerge")
            .reads(&["VsmDepth", "DirtyPages"])
            .writes(&["VsmPool"]),
        Vsm::Merge,
    );
    g.add(
        S::new("VsmResolve")
            .reads(&["FarDepth", "VsmPool", "GBuffer", "Visibility", "VsmMapping"])
            .writes(&["ShadowMask"]),
        Vsm::Resolve,
    );
}
