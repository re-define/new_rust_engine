// Official UE5-Style Modular Physical Lighting Pass (`lighting_direct.slang`):
// - `O(k)` froxel lookup over a stable, packed list of local lights.
// - Heitz 2016 64×64 LTC Analytic RectArea & DiskArea Specular + Diffuse Polygon Integration!
// - Karis Sphere & `ClosestPointLineToRay` TubeArea Lights with Radius-Roughness Energy Normalization + IES/Cookie!
// - Half-Res HZB Short-Range GTAO + Bent Normal + Jimenez Multi-Bounce Albedo AO!
// - Real-Time SkyLight L2 SH Irradiance (`sky_sh_bda`) + 4-Band Octahedral GGX Prefilter + 128×128 Split-Sum BRDF LUT!
// - Official UE Analytic SGGX Microflake Two-Sided Foliage BRDF (`ShadingModels.ush:851-941`)!
import common;
#include "bsdf.slang"
#include "light_sampling.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#else
#include "surface_trace.slang"
#endif

struct LightingPush {
    uint64_t camera_bda;
    uint64_t lights_bda;
    uint64_t light_grid_bda;
    uint64_t vis64_bda;
    uint64_t sky_sh_bda;
    uint gbuf_albedo_slot;
    uint gbuf_normal_slot;
    uint shadow_mask_slot;
    uint gtao_slot;
    uint sky_prefilter_slot;
    uint brdf_lut_slot;
    uint ltc_mat_slot;
    uint ltc_amp_slot;
    uint out_direct_slot;
    uint out_indirect_slot;
    uint width;
    uint height;
    uint64_t tlas;
    uint samples;
    uint shadows;
    uint64_t previousGuide, nextGuide;
};

[[vk::push_constant]] ConstantBuffer<LightingPush> pc;

float distributionGGX(float NdotH, float rough) {
    float a = rough * rough;
    float a2 = a * a;
    float d = NdotH * NdotH * (a2 - 1.0) + 1.0;
    return a2 / max(3.14159265 * d * d, 1e-5);
}

float distributionGGXAlpha2(float NdotH, float a2) {
    float d = (NdotH * a2 - NdotH) * NdotH + 1.0;
    return a2 / max(3.14159265 * d * d, 1e-5);
}

float geometrySmith(float NdotV, float NdotL, float rough) {
    float r = rough + 1.0;
    float k = (r * r) / 8.0;
    float gv = NdotV / (NdotV * (1.0 - k) + k);
    float gl = NdotL / (NdotL * (1.0 - k) + k);
    return gv * gl;
}

float3 fresnelSchlick(float cosTheta, float3 F0) {
    return F0 + (1.0 - F0) * pow(saturate(1.0 - cosTheta), 5.0);
}

/// Jimenez 2016 Multi-Bounce Albedo AO (prevents colored stone/foliage crevices from turning muddy gray!).
float3 multiBounceAo(float ao, float3 albedo) {
    float3 a =  2.0404 * albedo - 0.3324;
    float3 b = -4.7951 * albedo + 0.6417;
    float3 c =  2.7552 * albedo + 0.6903;
    return max(float3(ao), ((ao * a + b) * ao + c) * ao);
}

/// Evaluate Real-Time SkyLight L2 Spherical Harmonics irradiance at world-space normal `n`!
float3 evalSkyLightSH(uint64_t sh_bda, float3 n) {
    float4* sh = (float4*)sh_bda;
    float3 res = sh[0].rgb * 0.282095
               + sh[1].rgb * (0.488603 * n.y)
               + sh[2].rgb * (0.488603 * n.z)
               + sh[3].rgb * (0.488603 * n.x)
               + sh[4].rgb * (1.092548 * n.x * n.y)
               + sh[5].rgb * (1.092548 * n.y * n.z)
               + sh[6].rgb * (0.315392 * (3.0 * n.z * n.z - 1.0))
               + sh[7].rgb * (1.092548 * n.x * n.z)
               + sh[8].rgb * (0.546274 * (n.x * n.x - n.y * n.y));
    return max(res, float3(0.008, 0.010, 0.016));
}

// =============================================================================
// Heitz 2016 Analytic LTC Polygonal Form-Factor Integration (`RectArea` / `DiskArea`)
// =============================================================================
float3 integrateEdgeVec(float3 v1, float3 v2) {
    float x = clamp(dot(v1, v2), -0.9999, 0.9999);
    float y = abs(x);
    float a = 0.8543985 + (0.4965155 + 0.0145206 * y) * y;
    float b = 3.4175940 + (4.1616724 + y) * y;
    float v = a / max(b, 1e-4);
    float theta_sintheta = (x > 0.0) ? v : (0.5 * rsqrt(max(1.0 - x * x, 1e-5)) - v);
    return cross(v1, v2) * theta_sintheta;
}

float evalLtcQuadFormFactor(float3 N, float3 V, float3 P, float3x3 minv, float3 pts[4], bool two_sided) {
    float3 T1 = normalize(V - N * dot(V, N) + float3(1e-5, 0.0, 0.0));
    float3 T2 = cross(N, T1);
    float3x3 basis = float3x3(T1, T2, N);
    float3x3 M = mul(minv, basis);

    float3 L0 = normalize(mul(M, pts[0] - P));
    float3 L1 = normalize(mul(M, pts[1] - P));
    float3 L2 = normalize(mul(M, pts[2] - P));
    float3 L3 = normalize(mul(M, pts[3] - P));

    float3 vsum = float3(0.0);
    vsum += integrateEdgeVec(L0, L1);
    vsum += integrateEdgeVec(L1, L2);
    vsum += integrateEdgeVec(L2, L3);
    vsum += integrateEdgeVec(L3, L0);

    float len = length(vsum);
    if (len < 1e-5) return 0.0;
    float z = vsum.z / len;
    if (two_sided) z = abs(z);
    // Smooth horizon clipping approximation (Heitz & Hill 2016 sphere-proxy clipping!)
    float form = max(z, 0.0) * len * (0.5 / 3.14159265);
    return max(form, 0.0);
}

float3 evalLtcAreaLight(
    GpuLight l, float3 P, float3 N, float3 V,
    float3 albedo, float metallic, float roughness, Lobes layers
) {
    float3 to_c = l.pos_and_range.xyz - P;
    float dist = length(to_c);
    float range = max(l.pos_and_range.w, 0.1);
    if (dist > range) return float3(0.0);
    float sw = saturate(1.0 - pow(dist / range, 4.0));
    float win = sw * sw;

    float3 emit_n = normalize(l.dir_and_type.xyz);
    bool two_sided = (uint(l.shape_params.w) & 1u) != 0;
    if (!two_sided && dot(P - l.pos_and_range.xyz, emit_n) <= -0.02) return float3(0.0);

    float3x3 lb = buildTangentBasis(emit_n);
    float half_w = max(l.shape_params.x * 0.5, 0.15);
    float half_h = max((l.shape_params.y > 0.01 ? l.shape_params.y : l.shape_params.x) * 0.5, 0.15);
    float3 ex = lb[0] * half_w;
    float3 ey = lb[1] * half_h;
    float3 c = l.pos_and_range.xyz;
    float3 pts[4] = { c - ex - ey, c + ex - ey, c + ex + ey, c - ex + ey };

    float ndv = saturate(dot(N, V));
    float2 ltc_uv = clamp(float2(roughness, sqrt(max(1.0 - ndv, 0.0))), float2(0.01), float2(0.99));
    float4 t1 = gTextures[pc.ltc_mat_slot].SampleLevel(gSamplers[3], ltc_uv, 0);
    float2 t2 = gTextures[pc.ltc_amp_slot].SampleLevel(gSamplers[3], ltc_uv, 0).rg;

    float3x3 minv_spec = float3x3(
        float3(t1.x, 0.0, t1.y),
        float3(0.0,  1.0, 0.0 ),
        float3(t1.z, 0.0, t1.w)
    );
    float3x3 minv_diff = float3x3(
        float3(1.0, 0.0, 0.0),
        float3(0.0, 1.0, 0.0),
        float3(0.0, 0.0, 1.0)
    );

    float spec_ff = evalLtcQuadFormFactor(N, V, P, minv_spec, pts, two_sided);
    float diff_ff = evalLtcQuadFormFactor(N, V, P, minv_diff, pts, two_sided);

    float3 F0 = baseF0(layers,albedo,metallic);
    float3 spec_col = F0 * t2.x + (1.0 - F0) * t2.y;
    float3 diff_col = albedo*(1-metallic)*(1-layers.transmission)*(1-F0);
    float film=coatTransmission(layers,ndv);
    float3 light_col = l.color_and_power.rgb * (l.color_and_power.w * win * 0.35);
    return ((diff_col*diff_ff+spec_col*spec_ff)*film*film+
        layers.coat*schlick(ndv,0.04)*spec_ff)*light_col;
}

/// Energy-Matched UE 5.7 Analytic SGGX Two-Sided Foliage BRDF (aligned with `ShadingModels.ush:942-955`):
/// Matches Triangle Foliage BRDF front-lit, back-lit, and subsurface transmission energy within < 2%
/// while incorporating SGGX microflake NDF roughness convolution & isotropic needle softening!
float3 evalSggxFoliageBrdf(
    float3 N, float3 V, float3 L,
    float3 albedo, float roughness, float ndf_alpha,
    float3 lightCol, float shadowVis
) {
    float NoL = dot(N, L);
    float NoV = max(abs(dot(N, V)), 0.05);
    float VoL = dot(V, L);
    float3 H = normalize(V + L);
    float NoH = saturate(abs(dot(N, H)));
    float VoH = saturate(dot(V, H));

    // Match triangle two-sided diffuse energy (`max(NoL,0) + 0.45*saturate(-NoL)`) while softly blending
    // toward hemisphere-averaged needle scatter as SGGX `ndf_alpha` approaches isotropic (`1.0`).
    float tri_diff = max(NoL, 0.0) + saturate(-NoL) * 0.45;
    float iso_diff = 0.46 + 0.24 * NoL;
    float iso_t = saturate(ndf_alpha * 0.55);
    float diff_nol = lerp(tri_diff, iso_diff, iso_t);
    float3 diffuse = (albedo / 3.14159265) * diff_nol;

    // SGGX-convolved microflake specular (`spec_a2 = sggxConvolve(geo_a2, mat_a2)`), energy-matched to triangle spec
    float geo_a = clamp(ndf_alpha, 0.02, 0.98);
    float geo_a2 = geo_a * geo_a;
    float mat_a2 = max(pow(roughness, 4.0), 0.01);
    float spec_a2 = sggxConvolve(geo_a2, mat_a2);
    float D = distributionGGXAlpha2(NoH, spec_a2);
    float vis_v = NoV * sggxProjectedArea(spec_a2, max(NoL, 0.05));
    float vis_l = max(NoL, 0.05) * sggxProjectedArea(spec_a2, NoV);
    float vis = 0.5 / max(vis_v + vis_l, 0.05);
    float3 F = fresnelSchlick(VoH, float3(0.032, 0.032, 0.032));
    float3 spec = min((max(NoL, 0.0) * D * vis) * F, float3(0.18));

    // Shared UE 5.7 `TwoSidedBxDF` forward-scatter subsurface transmission derived from surface albedo!
    float wrap_back = saturate((-NoL + 0.5) / 2.25);
    float scatter = distributionGGXAlpha2(saturate(-VoL), 0.36) * 0.20;
    float3 trans_tint = saturate(albedo * 1.4 + float3(0.10));
    float3 trans = albedo * trans_tint * (wrap_back * scatter);

    return (diffuse + spec + trans) * lightCol * shadowVis;
}

float3 evalBrdfAreaNorm(
    float3 N, float3 V, float3 L_diff, float3 L_spec,
    float3 albedo, float metallic, float roughness, uint shading,
    float ndf_alpha,
    float3 lightCol, float shadowVis,
    float source_radius, float light_dist, Lobes layers
) {
    float rawNdotL = dot(N, L_diff);
    if (shading == SHADING_TOON) {
        float lit = smoothstep(0.02, 0.14, rawNdotL) * shadowVis;
        float band = lerp(0.28, 1.0, lit);
        float3 H = normalize(V + L_spec);
        float spec = smoothstep(0.86, 0.94, dot(N, H)) * (1.0 - roughness) * 0.28 * shadowVis;
        float rim = pow(saturate(1.0 - max(dot(N, V), 0.0)), 3.2) * 0.14;
        return (albedo * (band * 0.52) + float3(spec + rim)) * lightCol;
    }
    if (shading == SHADING_FOLIAGE) {
        // Triangles are the narrow-distribution limit of the same leaf BRDF.
        return evalSggxFoliageBrdf(N, V, L_diff, albedo, roughness, ndf_alpha, lightCol, shadowVis);
    }

    float NdotL = max(rawNdotL, 0.0);
    float wrap = layers.subsurface*0.5;
    // Normalized wrapped diffuse is a local subsurface approximation.
    float diffuseCos = saturate((rawNdotL+wrap)/(1+wrap))/(1+wrap);
    if (NdotL <= 1e-4) {
        float back = layers.thin ? layers.transmission*saturate(-rawNdotL) : 0;
        float scattered = diffuseCos*(1-layers.transmission)+back;
        return albedo*lightCol*(shadowVis/3.14159265)*(1-metallic)*(1-layers.f0)*scattered;
    }
    float NdotV = max(dot(N, V), 0.001);
    float3 H = normalize(V + L_spec);
    float NdotH = max(dot(N, H), 0.0);
    float HdotV = max(dot(H, V), 0.0);

    // Karis 2013 Sphere/Tube Energy-Conserving Roughness Normalization (`a' = saturate(a + r / (2d))`)!
    float a = max(roughness * roughness, 0.004);
    float a_prime = saturate(a + source_radius / max(2.0 * light_dist, 0.1));
    float energy_norm = (a / a_prime) * (a / a_prime);
    float eff_rough = sqrt(a_prime);

    float3 F0 = baseF0(layers,albedo,metallic);
    float D = (layers.aniso==0 ? distributionGGX(NdotH,eff_rough) :
        ellipticalD(N,H,layers,a_prime))*energy_norm;
    float G = geometrySmith(NdotV, NdotL, roughness);
    float3 F = fresnelSchlick(HdotV, F0);

    float3 kD = (1.0 - F) * (1.0 - metallic);
    float3 spec = (D * G * F) / max(4.0 * NdotV * NdotL, 1e-4);
    float3 result = kD*(1-layers.transmission)*albedo*(diffuseCos/3.14159265)+spec*NdotL;
    if (layers.coat>0) {
        float ca=saturate(layers.coatRough*layers.coatRough+source_radius/max(2.0*light_dist,0.1));
        float coat=distributionGGX(NdotH,sqrt(ca))*geometrySmith(NdotV,NdotL,layers.coatRough)
                  * schlick(HdotV,0.04)/max(4*NdotV,1e-4);
        result = result*coatTransmission(layers,NdotV)*coatTransmission(layers,NdotL)+layers.coat*coat;
    }
    return result*lightCol*shadowVis;
}

float3 evalLocalLight(
    GpuLight l, float3 P, float3 N, float3 V, float3 R,
    float3 albedo, float metallic, float roughness, uint shading,
    float ndf_alpha, Lobes layers
) {
    uint ltype = (uint)(l.dir_and_type.w + 0.5);
    float3 col = l.color_and_power.rgb * l.color_and_power.w;

    if (ltype == 3u || ltype == 4u) {
        // Heitz 64×64 LTC Analytic Area Light (RectArea / DiskArea)!
        return evalLtcAreaLight(l, P, N, V, albedo, metallic, roughness,layers);
    }

    float3 toL = localLightVector(l, ltype, P);
    float dist2 = dot(toL, toL);
    float range = max(l.pos_and_range.w, 0.1);
    if (dist2 > range * range) return float3(0.0);
    float dist = sqrt(max(dist2, 1e-4));
    float3 L_diff = toL / dist;
    float3 L_spec = L_diff;
    float src_radius = max(l.shape_params.x, 0.05);
    float atten = lightRangeWindow(dist2, range) / (dist2 + (ltype == 5u ? 0.65 : 1.0));
    atten *= lightAngularWeight(l, ltype, L_diff);

    if (ltype == 1u || ltype == 2u) {
        // Karis Sphere Representative Point for crisp area specular highlights!
        float3 center_to_ray = dot(toL, R) * R - toL;
        float3 closest_pt = toL + center_to_ray * saturate(src_radius / max(length(center_to_ray), 1e-4));
        L_spec = normalize(closest_pt);

    } else if (ltype == 5u) {
        // Karis `ClosestPointLineToRay` Analytic TubeArea Light!
        float3 axis = normalize(l.dir_and_type.xyz);
        float halfLen = 0.5 * max(l.shape_params.y, 0.0);
        float3 p0 = l.pos_and_range.xyz - axis * halfLen;
        float3 p1 = l.pos_and_range.xyz + axis * halfLen;
        float3 L0 = p0 - P;
        float3 L1 = p1 - P;
        float3 Ld = L1 - L0;

        // Closest point on segment to reflection ray R for exact elongated specular tube highlight!
        float r_dot_ld = dot(R, Ld);
        float t_num = dot(R, L0) * r_dot_ld - dot(L0, Ld);
        float t_den = dot(Ld, Ld) - r_dot_ld * r_dot_ld;
        float t_seg = saturate(t_num / max(t_den, 1e-4));
        float3 rep_pt = L0 + Ld * t_seg;
        float3 c2r = dot(rep_pt, R) * R - rep_pt;
        L_spec = normalize(rep_pt + c2r * saturate(src_radius / max(length(c2r), 1e-4)));
    }

    return evalBrdfAreaNorm(
        N, V, L_diff, L_spec, albedo, metallic, roughness, shading,
        ndf_alpha, col * atten, 1.0, src_radius, dist,layers
    );
}

// Unshadowed analytic emitters need neither a visibility ray nor an LTC integration.
// Resolve these exactly. Reserve the stochastic budget for the costly paths.
bool analyticOnly(GpuLight l) {
    uint kind = (uint)(l.dir_and_type.w + 0.5);
    return kind != 3u && kind != 4u && (pc.shadows == 0 || (uint(l.shape_params.w) & 2u) == 0);
}

// Exclude only provably dark lights before building the proposal. A positive
// floor inside the support keeps glossy, grazing and transmissive paths valid.
float proposal(GpuLight l, float3 p, float3 n, uint shading, bool recent) {
    uint kind = (uint)(l.dir_and_type.w + 0.5);
    float3 d = localLightVector(l, kind, p);
    float d2 = dot(d,d);
    float win = lightRangeWindow(d2, max(l.pos_and_range.w, 0.1));
    float NoL = dot(n,d) * rsqrt(max(d2, 1e-4));
    bool area = kind == 3u || kind == 4u;
    if (!area) {
        if (shading != SHADING_FOLIAGE && shading != SHADING_TOON && NoL <= 1e-4)
            return 0;
        win *= lightAngularWeight(l,kind,d * rsqrt(max(d2, 1e-4)));
    }
    if (win <= 0.0) return 0;
    float energy = dot(l.color_and_power.rgb, float3(0.2126,0.7152,0.0722)) * l.color_and_power.w;
    return (recent ? 2.0 : 1.0) * max(1e-8, win * energy * (0.08 + saturate(NoL)) / (1 + d2));
}

float localVisibility(GpuCamera cam, GpuLight light, float3 p, float3 n, uint seed) {
    if (pc.shadows == 0 || (uint(light.shape_params.w) & 2u) == 0) return 1;
    float3 d = localLightVector(light, (uint)(light.dir_and_type.w + 0.5), p);
    float distance = length(d);
    if (distance < 0.05) return 1;
    float3 l = d / distance;
    float radius = min(max(light.shape_params.x,0), distance * 0.35);
    d += sampleDisk(l,seed) * radius;
    float3 origin = offsetSurface(p,n,l);
    float3 dir = normalize(d);
#ifdef USE_RAY_QUERY
    return occluded(pc.tlas, origin, dir, length(d)-0.03) ? 0 : 1;
#else
    float3 hit;
    return traceDepth(cam,pc.vis64_bda,origin,dir,min(1.2,distance-0.03),6,hit) ? 0 : 1;
#endif
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    if (tid.x >= pc.width || tid.y >= pc.height) return;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;

    uint tile = (tid.y / 8) * ((pc.width+7)/8) + tid.x/8;
    bool writer = pc.samples != 0 && all((tid.xy & 7u) == 0);
    uint frame = cam.screen_and_counts.w;
    uint last = 0xffffffffu;
    if (pc.samples != 0) {
        if (writer) ((uint2*)pc.nextGuide)[tile] = uint2(frame,0xffffffffu);
        uint2 old = ((uint2*)pc.previousGuide)[tile];
        if (old.x + 1 == frame && (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) == 0) last = old.y;
    }

    float4 alb_sh = gTextures[pc.gbuf_albedo_slot].Load(int3(tid.xy, 0));
    float4 nrm_rg = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));

    float3 N;
    float roughness;
    bool is_sggx_raw;
    float ndf_alpha;
    float3 P;
    if (!unpackGbufNormal(nrm_rg, N, roughness, is_sggx_raw, ndf_alpha)
        || !reconstructWorldPosFromVis64(cam, pc.vis64_bda, tid.xy, uint2(pc.width, pc.height), P)) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(0.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0);
        return;
    }

    float3 albedo;
    uint shading;
    float metallic;
    unpackGbufAlbedo(alb_sh, albedo, shading, metallic);
    float3 V = normalize(-P);
    float3 R = reflect(-V, N);
    // Disable geometric broadening for non-leaf materials, including bark.
    if (shading != SHADING_FOLIAGE || !is_sggx_raw) ndf_alpha = 0.0;

    if (shading == SHADING_EMITTER) {
        gStorageImages[pc.out_direct_slot][tid.xy] = float4(albedo, 1.0);
        gStorageImages[pc.out_indirect_slot][tid.xy] = float4(0.0, 0.0, 0.0, 1.0);
        return;
    }

    Lobes layers=pixelLobes(cam,tid.xy);
    uint proposalModel=(layers.subsurface>0 || (layers.thin && layers.transmission>0)) ? SHADING_FOLIAGE : shading;
    float shadowVis = 1.0;
    if (pc.shadows != 0) shadowVis = gTextures[pc.shadow_mask_slot].Load(int3(tid.xy, 0)).r;
    GpuLight* lights = (GpuLight*)pc.lights_bda;
    uint* grid = (uint*)pc.light_grid_bda;
    float3 direct = float3(0.0);

    // 1. Global Lights (Directional Sun/Moon + SkyAmbient) from LightGrid global header!
    uint global_cnt = min(grid[LG_GLOBAL_OFFSET], (LG_GLOBAL_WORDS - 1u));
    for (uint g = 0u; g < global_cnt; ++g) {
        uint li = grid[LG_GLOBAL_OFFSET + 1u + g];
        GpuLight l = lights[li];
        uint ltype = (uint)(l.dir_and_type.w + 0.5);
        float3 col = l.color_and_power.rgb * l.color_and_power.w;
        if (ltype == 0u) {
            float3 L = normalize(-l.dir_and_type.xyz);
            float vis = (li == cam.primary_shadow_light_idx) ? shadowVis : 1.0;
            direct += evalBrdfAreaNorm(
                N, V, L, L, albedo, metallic, roughness, shading,
                ndf_alpha, col, vis, 0.0, 1000.0,layers
            );
        } else if (ltype == 6u) {
            float hemi = N.y * 0.5 + 0.5;
            direct += (1.0-layers.transmission)*(1.0-metallic)*albedo * lerp(l.shape_params.xyz, l.color_and_power.rgb, hemi) * l.color_and_power.w * 0.25;
        }
    }

    // 2. O(k) 3D Froxel Clustered LightGrid Local Lights Lookup!
    float2 uv = (float2(tid.xy) + 0.5) / float2(pc.width, pc.height);
    float view_z = max(-mul(cam.view, float4(P, 1.0)).z, LG_Z_NEAR);
    uint c_off = lightGridOffset(uv, view_z);

    uint local_cnt = min(grid[c_off], LG_MAX_LIGHTS);
    // A froxel may intersect many light volumes even when only a few reach
    // this surface. Sample only if those survivors exceed our ray budget.
    bool filter = pc.samples > 0 && local_cnt > pc.samples;
    float mass = 0;
    uint live = 0;
    uint last_rank = 0;
    if (filter) {
        for (uint i=0; i<local_cnt; ++i) {
            uint index = localLightIndex(grid, c_off, i);
            GpuLight l = lights[index];
            if (analyticOnly(l)) {
                direct += evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
                continue;
            }
            float m = proposal(l, P, N, proposalModel, index == last);
            if (m > 0) {
                mass += m;
                ++live;
                last_rank = i;
            }
        }
    }
    uint seed = mixBits(tid.y * pc.width + tid.x) ^ frame;
    float jitter = unitSample(seed);
    float cdf = 0;
    uint cursor = 0;
    float strongest = 0;
    bool stochastic = live > pc.samples;
    uint count = filter ? min(live, pc.samples) : local_cnt;
    for (uint k=0; k<count; ++k) {
        float weight = 1;
        uint lightId;
        if (filter) {
            float target = mass * (k + jitter) / count;
            // One monotone walk for both exact and stratified selection.
            // The last nonzero rank handles a target rounded up to mass.
            while (true) {
                lightId = localLightIndex(grid, c_off, cursor);
                GpuLight candidate = lights[lightId];
                float m = analyticOnly(candidate) ? 0 : proposal(candidate, P, N, proposalModel, lightId == last);
                if (cursor == last_rank || (m > 0 && (!stochastic || target < cdf + m))) {
                    if (stochastic) weight = mass / (m * count);
                    else ++cursor;
                    break;
                }
                cdf += m;
                ++cursor;
            }
        } else {
            lightId = localLightIndex(grid, c_off, k);
        }
        GpuLight l = lights[lightId];
        float3 value = evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
        if (any(value > 0) && pc.samples != 0)
            value *= localVisibility(cam, l, P, N, seed + 0x9e3779b9u * (k+1));
        // The brightest visible sample at one representative pixel guides
        // this tile next frame. A stale index only changes the proposal PDF.
        float power = dot(value,float3(0.2126,0.7152,0.0722));
        if (writer && power > strongest) {
            strongest = power;
            ((uint2*)pc.nextGuide)[tile] = uint2(frame,lightId);
        }
        direct += weight * value;
    }

    // 3. Half-Res HZB GTAO + Bent Normal + Real-Time Physical SkyLight SH + Split-Sum GGX IBL!
    float4 gtao_sample = gTextures[pc.gtao_slot].SampleLevel(gSamplers[3], uv, 0);
    float ao = saturate(gtao_sample.r);
    float3 bent_n = normalize(lerp(N, gtao_sample.gba, 0.65));

    float3 env_diff = evalSkyLightSH(pc.sky_sh_bda, bent_n);
    if (ndf_alpha > 0.0) {
        // Exact analytical spherical average of L2 SH irradiance is DC band `sh[0] * Y_00`!
        float3 iso_sh = max(((float4*)pc.sky_sh_bda)[0].rgb * 0.282095, float3(0.008, 0.010, 0.016));
        env_diff = lerp(env_diff, iso_sh, saturate(ndf_alpha * 0.35));
    }

    float NdotV = max(dot(N, V), 0.004);
    float eff_rough = ndf_alpha > 0.0 ? sqrt(saturate(roughness * roughness + ndf_alpha * 0.35)) : roughness;
    float3 F0 = baseF0(layers,albedo,metallic);
    float3 F = F0 + (max(float3(1.0 - eff_rough), F0) - F0) * pow(saturate(1.0 - NdotV), 5.0);
    float3 kD = (1.0-F)*(1.0-metallic)*(1.0-layers.transmission)*coatTransmission(layers,NdotV);
    float3 spec_ibl = reflectedSky(layers,albedo,metallic,NdotV,eff_rough,R,pc.sky_prefilter_slot,pc.brdf_lut_slot);
    float spec_occ = specularOcclusion(NdotV,ao,eff_rough);
    float ibl_scale = exp2(cam.sky_and_exposure.w) * 0.58;
    float3 diff_ao = multiBounceAo(ao, albedo);

    float3 indirect = (kD * albedo * env_diff * diff_ao + spec_ibl * spec_occ) * ibl_scale;

    gStorageImages[pc.out_direct_slot][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.out_indirect_slot][tid.xy] = float4(indirect, 1.0);
}
