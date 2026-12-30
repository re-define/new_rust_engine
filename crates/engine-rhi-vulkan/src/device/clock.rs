//! `VK_KHR_calibrated_timestamps` / `VK_EXT_calibrated_timestamps` CPU↔GPU clock anchoring.

use super::ExtensionVariant;
use ash::vk;

#[derive(Clone, Copy, Debug)]
pub(crate) struct ClockAnchor {
    pub gpu_tick: u64,
    pub cpu_trace_ns: u64,
    pub max_deviation_ns: u64,
}

enum CalibratedLoader {
    Khr(ash::khr::calibrated_timestamps::Device),
    Ext(ash::ext::calibrated_timestamps::Device),
}

pub(crate) struct CalibratedTimestamps {
    loader: CalibratedLoader,
    host_domain: vk::TimeDomainKHR,
}

impl CalibratedTimestamps {
    pub(super) fn load(
        variant: ExtensionVariant,
        entry: &ash::Entry,
        instance: &ash::Instance,
        physical_device: vk::PhysicalDevice,
        device: &ash::Device,
    ) -> Option<Self> {
        let domains = match variant {
            ExtensionVariant::Khr => {
                let inst = ash::khr::calibrated_timestamps::Instance::load(entry, instance);
                unsafe { inst.get_physical_device_calibrateable_time_domains(physical_device) }
                    .ok()?
            }
            ExtensionVariant::Ext => {
                let inst = ash::ext::calibrated_timestamps::Instance::load(entry, instance);
                unsafe { inst.get_physical_device_calibrateable_time_domains(physical_device) }
                    .ok()?
            }
        };
        if !domains.contains(&vk::TimeDomainKHR::DEVICE) {
            return None;
        }
        #[cfg(target_os = "windows")]
        let preferred = [vk::TimeDomainKHR::QUERY_PERFORMANCE_COUNTER];
        #[cfg(not(target_os = "windows"))]
        let preferred = [
            vk::TimeDomainKHR::CLOCK_MONOTONIC,
            vk::TimeDomainKHR::CLOCK_MONOTONIC_RAW,
        ];
        let host_domain = preferred.into_iter().find(|d| domains.contains(d))?;
        let loader = match variant {
            ExtensionVariant::Khr => CalibratedLoader::Khr(
                ash::khr::calibrated_timestamps::Device::load(instance, device),
            ),
            ExtensionVariant::Ext => CalibratedLoader::Ext(
                ash::ext::calibrated_timestamps::Device::load(instance, device),
            ),
        };
        Some(Self {
            loader,
            host_domain,
        })
    }

    pub(crate) fn sample_anchor(&self, trace: &engine_core::trace::Trace) -> Option<ClockAnchor> {
        let t0 = trace.elapsed_ns()?;
        let infos = [
            vk::CalibratedTimestampInfoKHR::default().time_domain(vk::TimeDomainKHR::DEVICE),
            vk::CalibratedTimestampInfoKHR::default().time_domain(self.host_domain),
        ];
        let (stamps, max_dev) = match &self.loader {
            CalibratedLoader::Khr(dev) => unsafe { dev.get_calibrated_timestamps(&infos) }.ok()?,
            CalibratedLoader::Ext(dev) => unsafe { dev.get_calibrated_timestamps(&infos) }.ok()?,
        };
        let t1 = trace.elapsed_ns()?;
        let half_bracket = t1.saturating_sub(t0) / 2;
        Some(ClockAnchor {
            gpu_tick: *stamps.first()?,
            cpu_trace_ns: t0.saturating_add(half_bracket),
            max_deviation_ns: max_dev.saturating_add(half_bracket),
        })
    }
}
