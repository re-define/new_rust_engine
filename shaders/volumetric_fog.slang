// 160 × 90 × 64 Froxel Volumetric Fog Pipeline (`volumetric_fog.slang`, ported from UE5 `VolumetricFog.usf`).
// Packed into a standard bindless 2D `1280 × 720` (`8 × 8` tiles of `160 × 90` froxels) RGBA16F atlas:
// - `cs_inject`: Dispatched `[20, 12, 64]`. Computes height-exponential fog and a local mist band,
//   evaluates VSM shadowed sun/moon Henyey-Greenstein phase in-scattering (genuine volumetric god-rays!),
//   and loops ONLY over local lights in the matching 3D Clustered LightGrid froxel!
// - `cs_integrate`: Dispatched `[20, 12, 1]`. Front-to-back exponential transmittance integration across
//   slices `z = 0..63`, storing `(in_scatter.rgb, transmittance)` in `vol_fog_integrated`!
import common;
#include "air_segment.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#endif

struct VolFogPush {
    uint64_t cutouts;
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint64_t light_grid_bda;
    uint64_t vsm_frame_bda;
    uint64_t vsm_mapping_bda;
    uint64_t sky_sh_bda;
    uint64_t atmosphere_bda;
    uint vsm_pool_slot;
    uint in_fog_slot;
    uint out_fog_slot;
    uint _pad0;
};

[[vk::push_constant]] ConstantBuffer<VolFogPush> pc;

uint2 froxelToAtlasPx(uint3 coord) {
    uint tx = coord.z % VF_SIDE;
    uint ty = coord.z / VF_SIDE;
    return uint2(tx * VF_W + coord.x, ty * VF_H + coord.y);
}

float sliceToDepth(float z_idx) {
    return VF_Z_NEAR * pow(VF_Z_FAR / VF_Z_NEAR, z_idx / float(VF_D));
}

float sampleVsmShadowAtPoint(GpuVsmFrame f, uint* mapping, float3 abs_wp) {
    float3 q_sun = mul(f.world_to_sun, float4(abs_wp, 1.0)).xyz;
    uint first_l = vsmFirstLevel(f, q_sun.xy);
    uint n = f.limits.x;
    for (uint l = first_l; l < VSM_LEVELS; ++l) {
        int2 lp;
        float2 puv;
        if (!vsmPageCoords(f, q_sun.xy, l, lp, puv)) continue;
        uint vid = l * (n * n) + uint(lp.y) * n + uint(lp.x);
        uint packed = mapping[vid];
        uint slot = packed & 0xFFFFu;
        if (slot == 0u) continue;
        uint phys = slot - 1u;
        uint y_off = ((packed & 0x10000u) != 0u) ? 2048u : 0u;
        int2 tile_origin = int2(int((phys % VSM_POOL_TILES_X) * VSM_PAGE_TEXELS), int((phys / VSM_POOL_TILES_X) * VSM_PAGE_TEXELS + y_off));
        int2 tc = clamp(int2(puv * float(VSM_PAGE_TEXELS)), int2(0, 0), int2(int(VSM_PAGE_TEXELS) - 1, int(VSM_PAGE_TEXELS) - 1));
        float occ_z = gTextures[pc.vsm_pool_slot].Load(int3(tile_origin + tc, 0)).r;
        return ((q_sun.z + 0.55) >= occ_z) ? 1.0 : 0.0;
    }
    return 1.0;
}

// =============================================================================
// Pass 1: Material + Direct VSM God-Rays + Clustered Local Light Scattering (`cs_inject`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_inject(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= VF_W || tid.y >= VF_H || tid.z >= VF_D) return;
    uint2 dst_px = froxelToAtlasPx(tid);

    if (pc.atmosphere_bda == 0) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }
    GpuAtmosphereParams atmo = *(GpuAtmosphereParams*)pc.atmosphere_bda;
    if (atmo.mist_density_and_globals.z <= 0.5) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    float2 uv = (float2(tid.xy) + 0.5) / float2(VF_W, VF_H);
    float2 ndc = uv * 2.0 - 1.0;

    float4 far_w = mul(cam.inv_view_proj, float4(ndc, 0.001, 1.0));
    float3 view_dir = normalize(far_w.xyz / max(abs(far_w.w), 1e-5));
    float3 view_fwd = normalize(float3(cam.view[2][0], cam.view[2][1], cam.view[2][2]));
    float cos_fwd = max(abs(dot(view_dir, view_fwd)), 0.25);

    float z0 = sliceToDepth(float(tid.z));
    float z1 = sliceToDepth(float(tid.z + 1u));
    float view_z = 0.5 * (z0 + z1);
    float ray_t = view_z / cos_fwd;

    float3 rel_pos = view_dir * ray_t;
    float3 abs_pos = rel_pos + cam.camera_world_pos.xyz;

    // Froxel coordinates are view depths. Convert to physical metres and
    // integrate only the portion of the slice inside the local fog volume.
    float width=max(z1-z0,1e-6);
    float segment=clamp(atmo.fog_extent.z-z0/cos_fwd,0.0,width/cos_fwd);
    float density=segment>0 ? fogDensity(cam,rel_pos)*segment/width : 0;
    float3 albedo=saturate(atmo.fog_albedo_and_aerial.rgb);

    if (density <= 1e-6) {
        gStorageImages[pc.out_fog_slot][dst_px] = float4(0.0, 0.0, 0.0, 0.0);
        return;
    }

    float3 L_dir = cam.shadow_direction_radius.xyz;

    float vsm_vis = 1.0;
#ifdef USE_RAY_QUERY
    vsm_vis = shadowRay(cam,pc.vsm_frame_bda,pc.cutouts, rel_pos, L_dir, 10000.0) ? 0 : 1;
#else
    if (pc.vsm_frame_bda != 0 && pc.vsm_mapping_bda != 0 && pc.vsm_pool_slot != 0xFFFFFFFFu) {
        GpuVsmFrame f = *(GpuVsmFrame*)pc.vsm_frame_bda;
        vsm_vis = sampleVsmShadowAtPoint(f, (uint*)pc.vsm_mapping_bda, abs_pos);
    }

#endif
    float3 scatter=fogSource(cam,rel_pos,view_dir,vsm_vis);

    // 3. Clustered LightGrid Local Point/Spot/Area Volumetric Glow (`O(k)` cluster lookup!)
    if (pc.light_grid_bda != 0 && pc.lights_bda != 0) {
        uint c_off = lightGridOffset(uv, view_z);

        uint* grid = (uint*)pc.light_grid_bda;
        GpuLight* lights = (GpuLight*)pc.lights_bda;
        uint cnt = min(grid[c_off], LG_MAX_LIGHTS);
        for (uint k = 0u; k < cnt; ++k) {
            GpuLight l = lights[localLightIndex(grid, c_off, k)];
            uint kind = (uint)(l.dir_and_type.w + 0.5);
            float3 to_l = localLightVector(l,kind,rel_pos);
            float d2 = dot(to_l, to_l);
            float rng = max(l.pos_and_range.w, 0.2);
            if (d2 >= rng * rng) continue;
            float3 toward = to_l * rsqrt(max(d2, 1e-4));
            float att = localAttenuation(l,kind,d2) * lightAngularWeight(l,kind,toward);
            att*=localBeamVisibility(cam,rel_pos,to_l);
            float l_phase = hgPhase(dot(view_dir, toward), atmo.fog_extent.w);
            scatter += l.color_and_power.rgb * (l.color_and_power.w * att * l_phase) * albedo;
        }
    }

    gStorageImages[pc.out_fog_slot][dst_px] = float4(scatter * density, density);
}

// =============================================================================
// Pass 2: Front-to-Back Exponential Optical-Depth Integration (`cs_integrate`)
// =============================================================================
[shader("compute")]
[numthreads(8, 8, 1)]
void cs_integrate(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= VF_W || tid.y >= VF_H) return;

    float4 path=float4(0,0,0,1);

    for (uint z = 0u; z < VF_D; ++z) {
        uint2 px = froxelToAtlasPx(uint3(tid.xy, z));
        float4 s = gTextures[pc.in_fog_slot].Load(int3(px, 0));
        float3 scat = s.rgb;
        float sigma_t = max(s.a, 0.0);

        float z0 = sliceToDepth(float(z));
        float z1 = sliceToDepth(float(z + 1u));
        if (sigma_t>1e-6) path=appendAir(path,airTransfer(scat/sigma_t,sigma_t*(z1-z0)));
        gStorageImages[pc.out_fog_slot][px]=path;
    }
}
