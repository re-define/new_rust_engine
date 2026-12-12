//! Diffuse multi-bounce lighting. Each level has its own half of a hash table.
//! Only the retired previous table is sampled, so collisions cannot tear RGB.
use bytemuck::{Pod, Zeroable};
use engine_render_core::{
    LightingAlgorithm, RdgBufferUsage as Buffer, RdgBuilder, RdgImageAccess as Image, RdgPassKind,
    RdgQueue, RdgUsage as Usage, RenderBlackboard,
    modules::{IndirectMode, ModuleBuildEnv},
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GiPush {
    camera: u64,
    vis: u64,
    tlas: u64,
    probes: u64,
    last_probes: u64,
    previous: u64,
    current: u64,
    lights: u64,
    direct: u32,
    indirect: u32,
    normal: u32,
    albedo: u32,
    cells: u32,
    history: u32,
}
pub struct Gi12;
impl LightingAlgorithm for Gi12 {
    fn name(&self) -> &'static str {
        "Gi12"
    }
    fn build_lighting_passes(
        &self,
        env: &ModuleBuildEnv,
        rdg: &mut RdgBuilder,
        bb: &mut RenderBlackboard,
    ) -> anyhow::Result<()> {
        if env.config.options.indirect != IndirectMode::Gi12 {
            return Ok(());
        }
        const CELLS: u32 = 1 << 17;
        let t = &env.gpu_scene.targets;
        let fb = &env.gpu_scene.frame_bufs[env.frame_slot];
        let (x, y) = (t.width.div_ceil(8), t.height.div_ceil(8));
        let names = ["GiHashA", "GiHashB"];
        let ping = env.snapshot.frame_index as usize & 1;
        let probe_names = ["GiProbesA", "GiProbesB"];
        let probe_bytes = u64::from(x) * u64::from(y) * 48;
        let probes = env.compute_buffer(rdg, probe_names[ping], probe_bytes)?;
        let last_probes = env.compute_buffer(rdg, probe_names[ping ^ 1], probe_bytes)?;
        // Last word is the frame stamp. A skipped frame invalidates both levels.
        let bytes = u64::from(CELLS) * 2 * 16 + 4;
        let previous = env.compute_buffer(rdg, names[ping ^ 1], bytes)?;
        let current = env.compute_buffer(rdg, names[ping], bytes)?;
        if previous.fresh {
            previous.clear(rdg, "GiInitHistory");
        }
        current.clear(rdg, "GiClearHash");
        let vis = rdg.track_buffer(t.vis64_buf.handle);
        let (normal, albedo) = (bb.gbuf_normal.unwrap(), bb.gbuf_albedo.unwrap());
        let (dir, ind) = (bb.raw_direct.unwrap(), bb.raw_indirect.unwrap());
        let pc = GiPush {
            camera: fb.camera_buf.device_address,
            vis: t.vis64_buf.device_address,
            tlas: env.gpu_scene.rays.tlas,
            probes: probes.address,
            last_probes: last_probes.address,
            previous: previous.address,
            current: current.address,
            lights: fb.lights_buf.device_address,
            direct: rdg.image_info(dir).sampled_slot,
            indirect: rdg.image_info(ind).storage_slot,
            normal: rdg.image_info(normal).sampled_slot,
            albedo: rdg.image_info(albedo).sampled_slot,
            cells: CELLS,
            history: u32::from(!previous.fresh),
        };
        let pipes = &env.gpu_scene.pipelines;
        let surface = vec![
            Image::all(normal, Usage::ShaderSampledRead),
            Image::all(albedo, Usage::ShaderSampledRead),
        ];
        let mut trace = surface.clone();
        trace.push(Image::all(dir, Usage::ShaderSampledRead));
        rdg.add_pass_full(
            "Gi12TraceProbes",
            RdgQueue::Graphics,
            trace,
            vec![
                (vis, Buffer::ComputeStorageRead),
                (previous.id, Buffer::ComputeStorageRead),
                (current.id, Buffer::ComputeStorageReadWrite),
                (probes.id, Buffer::ComputeStorageWrite),
                (last_probes.id, Buffer::ComputeStorageRead),
            ],
            RdgPassKind::Compute {
                pipeline: if pc.tlas != 0 {
                    pipes.gi_rt
                } else {
                    pipes.gi_trace
                },
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [x.div_ceil(8), y.div_ceil(8), 1],
            },
            false,
        );
        rdg.mark_external_buffer_output(current.id);
        let mut resolve = surface;
        resolve.push(Image::all(ind, Usage::ComputeStorageReadWrite));
        rdg.add_pass_full(
            "Gi12Resolve",
            RdgQueue::Graphics,
            resolve,
            vec![
                (vis, Buffer::ComputeStorageRead),
                (probes.id, Buffer::ComputeStorageRead),
            ],
            RdgPassKind::Compute {
                pipeline: pipes.gi_resolve,
                push_constants: bytemuck::bytes_of(&pc).to_vec(),
                groups: [x, y, 1],
            },
            false,
        );
        Ok(())
    }
}
