use anyhow::{Context, Result, bail, ensure};
use ash::vk::{self, Handle};
use engine_render_core::reconstruction::{
    ReconstructionMode, ReconstructionQuality, ReconstructionRequest,
};
use engine_rhi_vulkan::{
    CommandBufferHandle, ExtensionRequest, NativeDeviceProbe, VulkanDevice, vulkan_interop,
};
use std::{
    ffi::{CString, c_void},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    sync::Arc,
};

#[repr(C)]
#[derive(Default, Clone, Copy)]
pub(super) struct Image {
    pub image: vk::Image,
    pub view: vk::ImageView,
    pub format: vk::Format,
    pub width: u32,
    pub height: u32,
    pub padding: u32,
}
#[repr(C)]
#[derive(Default)]
pub(super) struct Frame {
    pub color: Image,
    pub output: Image,
    pub depth: Image,
    pub motion: Image,
    pub diffuse: Image,
    pub specular: Image,
    pub normals: Image,
    pub distance: Image,
    pub diffuse_distance: Image,
    pub disocclusion: Image,
    pub world_to_view: [f32; 16],
    pub view_to_clip: [f32; 16],
    pub jitter: [f32; 2],
    pub milliseconds: f32,
    pub reset: u32,
}
const _: () = assert!(size_of::<Image>() == 32 && size_of::<Frame>() == 464);

unsafe extern "C" {
    fn nre_ngx_open(data: *const u16, bin: *const u16, rr: u32, mode: u32) -> *mut c_void;
    fn nre_ngx_close(session: *mut c_void);
    fn nre_ngx_extensions(
        session: *mut c_void,
        instance: vk::Instance,
        gpu: vk::PhysicalDevice,
        count: *mut u32,
        list: *mut *mut vk::ExtensionProperties,
    ) -> u32;
    fn nre_ngx_init(
        session: *mut c_void,
        instance: vk::Instance,
        gpu: vk::PhysicalDevice,
        device: vk::Device,
        instance_fn: vk::PFN_vkGetInstanceProcAddr,
        device_fn: vk::PFN_vkGetDeviceProcAddr,
    ) -> u32;
    fn nre_ngx_size(session: *mut c_void, w: u32, h: u32, size: *mut u32) -> u32;
    fn nre_ngx_create(session: *mut c_void, cmd: vk::CommandBuffer) -> u32;
    fn nre_ngx_record(session: *mut c_void, cmd: vk::CommandBuffer, input: *mut Frame) -> u32;
}

fn wide(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn check(result: u32, op: &str) -> Result<()> {
    ensure!(result == 1, "NGX {op} failed (0x{result:08x})");
    Ok(())
}

fn runtime_dir(binary: &str) -> Result<PathBuf> {
    if let Some(path) = std::env::var_os("NGX_RUNTIME_DIR") {
        let p = PathBuf::from(path);
        ensure!(p.is_absolute(), "NGX_RUNTIME_DIR must be absolute");
        return Ok(p);
    }
    let exe = std::env::current_exe()?;
    let dir = exe.parent().context("executable directory")?;
    if dir.join(binary).is_file() {
        return Ok(dir.to_owned());
    }
    // Resolve developer builds relative to the executable. A packaged
    // application must not embed a path to the builder's source checkout.
    let sdk = std::env::var_os("NGX_SDK_ROOT")
        .map(PathBuf::from)
        .or_else(|| {
            dir.ancestors()
                .find(|p| p.ends_with("target"))
                .map(|p| p.join("ngx-sdk"))
        })
        .context(
            "NGX runtime not found. Set NGX_RUNTIME_DIR or install the DLL beside the executable",
        )?;
    // The NGX loader accepts a conventional drive letter path.
    let path = sdk
        .join("lib/Windows_x86_64/rel")
        .canonicalize()
        .context("NGX runtime not found. Set NGX_RUNTIME_DIR or install the SDK")?;
    let path = path.to_string_lossy();
    Ok(PathBuf::from(path.trim_start_matches(r"\\?\")))
}

pub(super) struct Session {
    raw: NonNull<c_void>,
    // Driver discovery and initialization may retain both wide-string addresses.
    _data: Vec<u16>,
    _bin: Vec<u16>,
    device: Option<Arc<VulkanDevice>>,
}

// A session has one owner during startup, then is accessed serially on
// the RHI thread behind the provider's mutex. No FFI call retains Rust borrows.
unsafe impl Send for Session {}
impl Drop for Session {
    fn drop(&mut self) {
        if let Some(device) = &self.device {
            let _ = device.wait_idle();
        }
        // SAFETY: The session and paths are live, there are no outstanding calls.
        unsafe { nre_ngx_close(self.raw.as_ptr()) };
    }
}

impl Session {
    pub(super) fn open(request: ReconstructionRequest) -> Result<Self> {
        let rr = request.mode == ReconstructionMode::RayReconstruction;
        let binary = if rr {
            "nvngx_dlssd.dll"
        } else {
            "nvngx_dlss.dll"
        };
        let dir = runtime_dir(binary)?;
        ensure!(
            dir.join(binary).is_file(),
            "{binary} missing in {}",
            dir.display()
        );
        let data = std::env::var_os("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(std::env::temp_dir)
            .join("NewRustEngine/NGX");
        std::fs::create_dir_all(&data)?;
        let (_data, _bin) = (wide(&data), wide(&dir));
        use ReconstructionQuality::*;
        let quality = match request.quality {
            Native => 0,
            Quality => 1,
            Balanced => 2,
            Performance => 3,
            UltraPerformance => 4,
        };
        // SAFETY: NUL-terminated strings remain allocated through shutdown.
        let raw = NonNull::new(unsafe {
            nre_ngx_open(_data.as_ptr(), _bin.as_ptr(), rr.into(), quality)
        })
        .context("allocating NGX session")?;
        Ok(Self {
            raw,
            _data,
            _bin,
            device: None,
        })
    }

    fn extensions(
        &mut self,
        instance: vk::Instance,
        gpu: vk::PhysicalDevice,
    ) -> Result<Vec<CString>> {
        let mut count = 0;
        let mut props = ptr::null_mut();
        // SAFETY: NGX owns the list. Copy it before calling any other SDK entry.
        check(
            unsafe { nre_ngx_extensions(self.raw.as_ptr(), instance, gpu, &mut count, &mut props) },
            "extension discovery",
        )?;
        if count == 0 {
            return Ok(Vec::new());
        }
        ensure!(
            !props.is_null() && count < 4096,
            "invalid NGX extension list"
        );
        let list = unsafe { std::slice::from_raw_parts(props, count as usize) };
        let names = list
            .iter()
            .map(|p| p.extension_name_as_c_str().map(|s| s.to_owned()))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(names)
    }

    pub(super) fn initialize(
        &mut self,
        device: Arc<VulkanDevice>,
        output: [u32; 2],
    ) -> Result<[u32; 2]> {
        if self.device.is_some() {
            bail!("NGX session initialized twice");
        }
        ensure!(
            output.iter().all(|&n| n >= 32),
            "reconstruction requires at least 32x32"
        );
        self.device = Some(device.clone());
        // SAFETY: Driver handles and loader functions belong to this retained device.
        check(
            unsafe {
                nre_ngx_init(
                    self.raw.as_ptr(),
                    vulkan_interop::raw_instance(&device),
                    vulkan_interop::raw_physical_device(&device),
                    vulkan_interop::raw_device(&device),
                    vulkan_interop::get_instance_proc_addr(&device),
                    vulkan_interop::get_device_proc_addr(&device),
                )
            },
            "Vulkan capabilities",
        )?;
        let mut size = [0; 2];
        check(
            unsafe { nre_ngx_size(self.raw.as_ptr(), output[0], output[1], size.as_mut_ptr()) },
            "optimal resolution",
        )?;
        ensure!(
            size.iter().zip(output).all(|(&v, max)| v > 0 && v <= max),
            "invalid NGX input size {size:?} for {output:?}"
        );
        let mut rc = 0;
        vulkan_interop::immediate_submit_raw(&device, |cmd| {
            // SAFETY: Called once on an active primary graphics command buffer.
            rc = unsafe { nre_ngx_create(self.raw.as_ptr(), cmd) };
        })?;
        check(rc, "create feature")?;
        Ok(size)
    }

    pub(super) unsafe fn record(
        &mut self,
        cmd: vk::CommandBuffer,
        frame: &mut Frame,
    ) -> Result<()> {
        // SAFETY: The caller owns an active primary buffer and live graph images.
        check(
            unsafe { nre_ngx_record(self.raw.as_ptr(), cmd, frame) },
            "evaluate feature",
        )
    }
}

impl ExtensionRequest for Session {
    fn instance_extensions(&mut self) -> Result<Vec<CString>> {
        self.extensions(vk::Instance::null(), vk::PhysicalDevice::null())
    }
    fn device_extensions(&mut self, probe: NativeDeviceProbe) -> Result<Vec<CString>> {
        let NativeDeviceProbe::Vulkan {
            instance_raw,
            physical_device_raw,
        } = probe;
        self.extensions(
            vk::Instance::from_raw(instance_raw),
            vk::PhysicalDevice::from_raw(physical_device_raw),
        )
    }
}

use engine_render_core::{
    RenderImageResource,
    reconstruction::{ReconstructionFrame, ReconstructionProvider},
};
use std::sync::Mutex;
pub(super) struct Provider {
    session: Mutex<Session>,
    name: &'static str,
}
impl Provider {
    pub(super) fn create(
        request: ReconstructionRequest,
    ) -> Result<Box<dyn ReconstructionProvider>> {
        let name = match request.mode {
            ReconstructionMode::Native => bail!("native reconstruction does not require NGX"),
            ReconstructionMode::RayReconstruction => "DlssRayReconstruction",
            ReconstructionMode::SuperResolution
                if request.quality == ReconstructionQuality::Native =>
            {
                "Dlaa"
            }
            ReconstructionMode::SuperResolution => "DlssSuperResolution",
        };
        Ok(Box::new(Self {
            session: Mutex::new(Session::open(request)?),
            name,
        }))
    }
}
impl ExtensionRequest for Provider {
    fn instance_extensions(&mut self) -> Result<Vec<CString>> {
        self.session.get_mut().unwrap().instance_extensions()
    }
    fn device_extensions(&mut self, probe: NativeDeviceProbe) -> Result<Vec<CString>> {
        self.session.get_mut().unwrap().device_extensions(probe)
    }
}
impl From<RenderImageResource> for Image {
    fn from(i: RenderImageResource) -> Self {
        Image {
            image: vulkan_interop::to_vk_image(i.image),
            view: vulkan_interop::to_vk_image_view(i.view),
            format: vulkan_interop::to_vk_format(i.format),
            width: i.extent.width,
            height: i.extent.height,
            padding: 0,
        }
    }
}
impl ReconstructionProvider for Provider {
    fn name(&self) -> &'static str {
        self.name
    }
    fn jitter_phases(&self) -> u32 {
        32
    }
    fn initialize(
        &mut self,
        device: engine_render_core::reconstruction::NativeDeviceHandle,
        output: [u32; 2],
    ) -> Result<[u32; 2]> {
        let vk_dev = device
            .downcast_arc::<VulkanDevice>()
            .ok_or_else(|| anyhow::anyhow!("NGX requires a VulkanDevice"))?;
        self.session.get_mut().unwrap().initialize(vk_dev, output)
    }
    unsafe fn record(&self, cmd: CommandBufferHandle, f: &ReconstructionFrame) -> Result<()> {
        let mut frame = Frame {
            color: f.color.into(),
            output: f.output.into(),
            depth: f.reverse_z.into(),
            motion: f.motion.into(),
            world_to_view: f.world_to_view,
            view_to_clip: f.view_to_clip,
            jitter: f.jitter_pixels,
            milliseconds: f.delta_ms,
            reset: f.reset.into(),
            ..Default::default()
        };
        if let Some(g) = f.guides {
            frame.diffuse = g.diffuse.into();
            frame.specular = g.specular.into();
            frame.normals = g.normal_roughness.into();
            frame.distance = g.hit_distance.into();
            frame.diffuse_distance = g.diffuse_distance.into();
            frame.disocclusion = g.disocclusion.into();
        }
        let mut session = self
            .session
            .lock()
            .map_err(|_| anyhow::anyhow!("NGX session lock poisoned"))?;
        // SAFETY: The graph owns the image views until submission has completed.
        unsafe { session.record(vulkan_interop::to_vk_command_buffer(cmd), &mut frame) }
    }
}
