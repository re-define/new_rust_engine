//! Optional NGX provider for Vulkan. No SDK linkage in the default build.

#[cfg(has_ngx)]
mod native;

use engine_render_core::reconstruction::{ReconstructionProvider, ReconstructionRequest};

/// Install this factory in the host application. Non-SDK builds still
/// accept the settings, reporting a precise reason for native fallback.
pub fn create(request: ReconstructionRequest) -> anyhow::Result<Box<dyn ReconstructionProvider>> {
    #[cfg(has_ngx)]
    {
        native::Provider::create(request)
    }
    #[cfg(not(has_ngx))]
    {
        let _ = request;
        anyhow::bail!(
            "NGX unavailable in this build. Use Win64 MSVC, the DLSS and Vulkan SDKs, and --features dlss"
        )
    }
}

#[cfg(all(test, has_ngx))]
mod tests {
    use super::native::Session;
    use engine_render_core::reconstruction::{
        ReconstructionMode as Mode, ReconstructionQuality as Quality, ReconstructionRequest,
    };
    use engine_rhi_vulkan::VulkanDevice;

    #[test]
    #[ignore = "requires NVIDIA NGX SDK, runtime and a supported GPU"]
    fn create_and_release_each_mode() -> anyhow::Result<()> {
        for (mode, quality) in [
            (Mode::SuperResolution, Quality::Native),
            (Mode::SuperResolution, Quality::Quality),
            (Mode::RayReconstruction, Quality::Native),
            (Mode::RayReconstruction, Quality::Quality),
        ] {
            let request = ReconstructionRequest { mode, quality };
            let mut session = Session::open(request)?;
            let device = VulkanDevice::with_extensions(
                false,
                Default::default(),
                Default::default(),
                Some(&mut session),
            )?;
            let size = session.initialize(device, [1920, 1080])?;
            println!("{request:?} {size:?} -> 1920x1080");
            assert_eq!(size == [1920, 1080], quality == Quality::Native);
        }
        Ok(())
    }
}
