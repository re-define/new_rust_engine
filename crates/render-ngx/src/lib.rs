//! Optional NGX provider for Vulkan. No SDK linkage in the default build.

#[cfg(has_ngx)]
mod native;
#[cfg(any(has_ngx, all(test, windows)))]
mod paths;

use engine_render_api::reconstruction::{ReconstructionProvider, ReconstructionRequest};

/// Install this factory in the host application. Non-SDK builds still
/// accept the settings, reporting a precise reason for native fallback.
pub fn create(request: ReconstructionRequest) -> anyhow::Result<Box<dyn ReconstructionProvider>> {
    #[cfg(has_ngx)]
    {
        native::Provider::create(request)
    }
    #[cfg(not(has_ngx))]
    {
        anyhow::bail!(
            "NGX {request:?} unavailable. Use Win64 MSVC, the DLSS and Vulkan SDKs, and --features dlss"
        )
    }
}
