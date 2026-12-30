//! Logical products and replacement slots. Concrete GPU accesses live with each kernel.
use crate::{RayShadows, Vsm};
use engine_render_core::{GraphProduct, RenderSystemGraph, SystemSpec as S, prod};

const DAG_SHADOW_READS: &[&str] = &[
    prod::View::NAME,
    prod::ShadowView::NAME,
    prod::GeometryPages::NAME,
    prod::VsmMapping::NAME,
    prod::WantedPages::NAME,
    prod::Instances::NAME,
    prod::Materials::NAME,
    prod::SkinBuffer::NAME,
];

const CULL_WRITES: &[&str] = &[
    prod::NodeQueue::NAME,
    prod::ShadowJobs::NAME,
    prod::ClusterArgs::NAME,
    prod::GeometryFeedback::NAME,
];

const CHECK_WRITES: &[&str] = &[
    prod::ShadowJobs::NAME,
    prod::VsmMapping::NAME,
    prod::ClusterArgs::NAME,
];

/// Both backends publish ShadowMask. Only the selected backend records work.
pub fn add_shadow_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("RayShadow")
            .reads(&[
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::TLAS::NAME,
                prod::View::NAME,
                prod::Materials::NAME,
            ])
            .writes(&[prod::ShadowMask::NAME]),
        RayShadows,
    );
    add_vsm_page_systems(g);
    add_vsm_cull_systems(g);
    add_vsm_raster_and_resolve(g);
}

fn add_vsm_page_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("VsmClearMask").writes(&[prod::DynamicMask::NAME]),
        Vsm::ClearMask,
    );
    g.add(
        S::new("VsmInvalidate")
            .reads(&[
                prod::View::NAME,
                prod::Instances::NAME,
                prod::ShadowView::NAME,
                prod::SkinBuffer::NAME,
                prod::Materials::NAME,
                prod::GeometryPages::NAME,
            ])
            .writes(&[prod::DynamicMask::NAME]),
        Vsm::Invalidate,
    );
    g.add(
        S::new("VsmMark")
            .after(&["HiZFinal", "VsmClearMask"])
            .reads(&[
                prod::View::NAME,
                prod::Visibility::NAME,
                prod::ShadowView::NAME,
            ])
            .writes(&[prod::WantedPages::NAME]),
        Vsm::Mark,
    );
    g.add(
        S::new("VsmAllocate")
            .reads(&[
                prod::ShadowView::NAME,
                prod::WantedPages::NAME,
                prod::DynamicMask::NAME,
            ])
            .writes(&[prod::VsmMapping::NAME, prod::DirtyPages::NAME]),
        Vsm::Allocate,
    );
}

fn add_vsm_cull_systems(g: &mut RenderSystemGraph) {
    g.add(
        S::new("ShadowTraversal").reads(DAG_SHADOW_READS).writes(&[
            prod::NodeQueue::NAME,
            prod::Candidates::NAME,
            prod::ClusterArgs::NAME,
        ]),
        Vsm::Traverse,
    );
    g.add(
        S::new("ShadowCull")
            .reads(&[
                prod::View::NAME,
                prod::ShadowView::NAME,
                prod::GeometryPages::NAME,
                prod::VsmMapping::NAME,
                prod::WantedPages::NAME,
                prod::Candidates::NAME,
                prod::Instances::NAME,
                prod::Materials::NAME,
                prod::SkinBuffer::NAME,
            ])
            .writes(CULL_WRITES),
        Vsm::Cull,
    );
    g.add(S::new("ShadowCheck").writes(CHECK_WRITES), Vsm::Check);
    g.add(
        S::new("ShadowRetry")
            .reads(DAG_SHADOW_READS)
            .writes(CULL_WRITES),
        Vsm::Retry,
    );
    g.add(
        S::new("ShadowCheckRetry").writes(CHECK_WRITES),
        Vsm::CheckRetry,
    );
    g.add(
        S::new("IndexedShadowCull")
            .reads(&[
                prod::View::NAME,
                prod::ShadowView::NAME,
                prod::Instances::NAME,
                prod::VsmMapping::NAME,
                prod::WantedPages::NAME,
                prod::DrawBatches::NAME,
            ])
            .writes(&[prod::IndexedShadowLists::NAME]),
        Vsm::Indexed,
    );
}

fn add_vsm_raster_and_resolve(g: &mut RenderSystemGraph) {
    g.add(
        S::new("VsmClearTiles")
            .reads(&[prod::DirtyPages::NAME])
            .writes(&[prod::VsmDepth::NAME]),
        Vsm::ClearTiles,
    );
    g.add(
        S::new("VsmRasterNear")
            .reads(&[
                prod::View::NAME,
                prod::ShadowView::NAME,
                prod::VsmMapping::NAME,
                prod::NodeQueue::NAME,
                prod::ShadowJobs::NAME,
                prod::IndexedShadowLists::NAME,
                prod::SkinBuffer::NAME,
            ])
            .writes(&[prod::VsmDepth::NAME]),
        Vsm::RasterNear,
    );
    g.add(
        S::new("VsmRasterFar")
            .reads(&[
                prod::View::NAME,
                prod::NodeQueue::NAME,
                prod::ShadowJobs::NAME,
                prod::IndexedShadowLists::NAME,
                prod::SkinBuffer::NAME,
            ])
            .writes(&[prod::FarDepth::NAME]),
        Vsm::RasterFar,
    );
    g.add(
        S::new("VsmMerge")
            .reads(&[prod::VsmDepth::NAME, prod::DirtyPages::NAME])
            .writes(&[prod::VsmPool::NAME]),
        Vsm::Merge,
    );
    g.add(
        S::new("VsmResolve")
            .reads(&[
                prod::View::NAME,
                prod::ShadowView::NAME,
                prod::FarDepth::NAME,
                prod::VsmPool::NAME,
                prod::GBuffer::NAME,
                prod::Visibility::NAME,
                prod::VsmMapping::NAME,
            ])
            .writes(&[prod::ShadowMask::NAME]),
        Vsm::Resolve,
    );
}
