//! Modular Material & Surface Palette Registry Module (`RenderModule`).
//! Publishes material classification metadata onto `RenderBlackboard` for downstream
//! lighting & shading stages without coupling materials to specific lighting algorithms.

use anyhow::Result;
use engine_render_core::{
    RdgBuilder, RenderBlackboard, RenderModule, RenderStage, modules::ModuleBuildEnv,
};

#[derive(Clone, Copy, Debug)]
pub struct MaterialFrameSummary {
    pub draw_batches: usize,
    pub uploaded_textures: usize,
}

pub struct SurfaceMaterialModule;

impl RenderModule for SurfaceMaterialModule {
    fn name(&self) -> &'static str {
        "render-material::SurfaceMaterialModule"
    }

    fn stage(&self) -> RenderStage {
        RenderStage::MaterialShading
    }

    fn build_passes(
        &self,
        env: &ModuleBuildEnv,
        _rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> Result<()> {
        bb.insert_custom(MaterialFrameSummary {
            draw_batches: env.gpu_scene.draw_batches.len(),
            uploaded_textures: env.gpu_scene.textures.len(),
        });
        Ok(())
    }
}
