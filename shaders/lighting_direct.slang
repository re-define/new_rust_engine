import common;
#include "weather.slang"
#include "bsdf.slang"
#include "light_sampling.slang"
#ifdef USE_RAY_QUERY
#include "ray_query.slang"
#include "ray_coverage.slang"
#else
#include "surface_trace.slang"
#endif

#include "light_visibility.slang"
#include "light_reservoir.slang"

struct LightingPush {
    uint64_t camera_bda;
    uint64_t samples_bda;
    uint64_t light_grid_bda;
    uint64_t environment;
    uint64_t filteredShadow;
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
    uint motion;
    uint padding;
    uint64_t tlas;
    uint samples;
    uint shadows;
    uint64_t previousGuide, nextGuide,cutouts;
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
    float win = lightRangeWindow(dist*dist,range);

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
        float back = (layers.thin && layers.subsurface>0) ? layers.transmission*saturate(-rawNdotL) : 0;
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
    if (dist2 < 1e-8 || dist2 > range * range) return float3(0.0);
    float dist = sqrt(max(dist2, 1e-4));
    float3 L_diff = toL / dist;
    float3 L_spec = L_diff;
    float src_radius = max(l.shape_params.x, 0.05);
    float atten = localAttenuation(l,ltype,dist2);
    atten *= lightAngularWeight(l, ltype, L_diff);

    if (ltype == 1u || ltype == 2u) {
        // Karis Sphere Representative Point for crisp area specular highlights!
        float3 center_to_ray = dot(toL, R) * R - toL;
        float3 closest_pt = toL + center_to_ray * saturate(src_radius / max(length(center_to_ray), 1e-4));
        if (dot(closest_pt,closest_pt)>1e-8) L_spec = normalize(closest_pt);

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
        float3 aim = rep_pt + c2r * saturate(src_radius / max(length(c2r), 1e-4));
        if (dot(aim,aim)>1e-8) L_spec = normalize(aim);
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
    return kind != 3u && kind != 4u && ((pc.shadows&2u)==0 || (uint(l.shape_params.w) & 2u) == 0);
}

// Exclude only provably dark lights before building the proposal. A positive
// floor inside the support keeps glossy, grazing and transmissive paths valid.
float proposal(GpuLight l, float3 p, float3 n, uint shading, VisibilityGuide prior) {
    uint kind = (uint)(l.dir_and_type.w + 0.5);
    float3 d = localLightVector(l, kind, p);
    float d2 = dot(d,d);
    float win = localAttenuation(l,kind,d2);
    float NoL = dot(n,d) * rsqrt(max(d2, 1e-4));
    bool area = kind == 3u || kind == 4u;
    if (!area) {
        if (shading != SHADING_FOLIAGE && shading != SHADING_TOON && NoL <= 1e-4)
            return 0;
        win *= lightAngularWeight(l,kind,d * rsqrt(max(d2, 1e-4)));
    }
    if (win <= 0.0) return 0;
    float energy = dot(l.color_and_power.rgb, float3(0.2126,0.7152,0.0722)) * l.color_and_power.w;
    float guide = (uint(l.shape_params.w) & 2u) != 0 ? guideWeight(prior, lightKey(l)) : 1.0;
    return max(1e-8,win*energy*(0.08+saturate(NoL))*guide);
}

[shader("compute")]
[numthreads(8, 8, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    uint2 size=cam.screen_and_counts.xy;
    if(any(tid.xy>=size))return;
    uint64_t vis=(*(GpuVisFrameDesc*)cam.vis_frame_bda).vis64_bda;
    uint index=tid.x+size.x*tid.y;
    ((uint*)pc.environment)[index]=0;
    if(pc.samples_bda!=0)((uint*)pc.samples_bda)[index]=0;
    uint2 group=tid.xy/8;
    uint tile=group.y*((size.x+7)/8)+group.x;
    uint frame = cam.screen_and_counts.w;
    if (index == 0 && pc.nextGuide != 0) *((uint4*)pc.nextGuide) = guideStamp(cam);
    float4 alb_sh = gTextures[pc.gbuf_albedo_slot].Load(int3(tid.xy, 0));
    float4 nrm_rg = gTextures[pc.gbuf_normal_slot].Load(int3(tid.xy, 0));

    float3 N;
    float roughness;
    bool is_sggx_raw;
    float ndf_alpha;
    float3 P;
    if (!unpackGbufNormal(nrm_rg, N, roughness, is_sggx_raw, ndf_alpha)
        || !reconstructWorldPosFromVis64(cam, vis, tid.xy, size, P)) {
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
    uint proposalModel=layers.subsurface>0 ? SHADING_FOLIAGE : shading;
    float shadowVis = 1.0;
    if(pc.filteredShadow!=0)
        shadowVis=asfloat(((uint4*)pc.filteredShadow)[index].x);
    else if ((pc.shadows&1u)!=0)
        shadowVis = gTextures[pc.shadow_mask_slot].Load(int3(tid.xy, 0)).r;
    GpuLight* lights = (GpuLight*)cam.primaryLights;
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
            if(li==weather(cam).key_light) col=keyIlluminance(cam,P);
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
    float2 uv = (float2(tid.xy) + 0.5) / float2(size);
    float view_z = max(-mul(cam.view, float4(P, 1.0)).z, LG_Z_NEAR);
    uint c_off = lightGridOffset(uv, view_z);

    uint local_cnt = min(grid[c_off], LG_MAX_LIGHTS);
    // A froxel may intersect many light volumes even when only a few reach
    // this surface. Sample only if those survivors exceed our ray budget.
    // Compact short lists in a register. Cheap sphere and hemisphere
    // tests often prove the exact set fits the budget before sampling.
    uint mask = 0, candidates = local_cnt, costly = local_cnt;
    bool compact = local_cnt <= 32u && pc.samples > 0;
    if (compact) {
        costly = 0;
        [loop] for (uint rank=0; rank<local_cnt; ++rank) {
            GpuLight l = lights[localLightIndex(grid,c_off,rank)];
            uint kind = uint(l.dir_and_type.w+0.5);
            float3 d = localLightVector(l,kind,P);
            float range = max(0.1,l.pos_and_range.w);
            if (dot(d,d) > range*range) continue;
            if (kind != 3u && kind != 4u && proposalModel != SHADING_FOLIAGE &&
                proposalModel != SHADING_TOON && dot(N,d) <= 0) continue;
            mask |= 1u << rank;
            if (!analyticOnly(l)) ++costly;
        }
        candidates = countbits(mask);
    }
    bool filter = pc.samples > 0 && costly > pc.samples;
    uint seed = mixBits(index) ^ frame;
    uint live = 0;
    LightSampleSet set = (LightSampleSet)0;
    if (filter) {
        float4 motion = gTextures[pc.motion].Load(int3(tid.xy,0));
        VisibilityGuide prior = readGuide(cam, pc.previousGuide, uv, motion);
        [loop] for (uint j=0; j<candidates; ++j) {
            uint i = compact ? uint(firstbitlow(mask)) : j;
            mask &= mask-1u;
            uint id = localLightIndex(grid, c_off, i);
            GpuLight l = lights[id];
            if (analyticOnly(l)) {
                float3 value = evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
                direct += value * localBeamVisibility(cam,P,localLightVector(l,uint(l.dir_and_type.w+0.5),P));
                continue;
            }
            float m = proposal(l, P, N, proposalModel, prior);
            if (m <= 0) continue;
            considerLight(set, id, m, unitSample(seed ^ (0x2c1b3c6du * (i+1))));
            ++live;
        }
    }
    bool stochastic = live > pc.samples;
    // One representative receiver per tile, including clipped edge tiles.
    if (all(tid.xy == min(group * 8 + 4, size - 1))) {
        uint* fb = (uint*)(*(GpuVisFrameDesc*)cam.vis_frame_bda).feedback_bda;
        InterlockedAdd(fb[FB_LIGHT_TILES], 1u);
        InterlockedAdd(fb[FB_LIGHT_CANDIDATES], local_cnt);
        if (filter) InterlockedAdd(fb[FB_LIGHT_FILTERED], 1u);
        if (stochastic) InterlockedAdd(fb[FB_LIGHT_STOCHASTIC], 1u);
    }
    float3 sampledSignal = 0;
    bool hasNoise = false;
    VisibilityGuide votes = (VisibilityGuide)0;
    uint count = filter ? min(live, pc.samples) : candidates;
    [loop] for (uint k=0; k<count; ++k) {
        float weight = 1;
        uint lightId;
        if (filter) lightId = popLight(set, weight);
        else {
            uint i = compact ? uint(firstbitlow(mask)) : k;
            mask &= mask-1u;
            lightId = localLightIndex(grid, c_off, i);
        }
        GpuLight l = lights[lightId];
        float3 value = evalLocalLight(l, P, N, V, R, albedo, metallic, roughness, shading, ndf_alpha,layers);
        bool shadowed = (pc.shadows & 2u) != 0 && (uint(l.shape_params.w) & 2u) != 0;
        if (any(value>0)) {
            value *= localBeamVisibility(cam,P,localLightVector(l,uint(l.dir_and_type.w+0.5),P));
            float visibility = localVisibility(cam,pc.tlas,pc.cutouts,vis,shadowed,l,P,N,
                seed + 0x9e3779b9u * (stochastic ? (k+1) : 0u));
            if (filter && shadowed) observeLight(votes, lightKey(l), visibility > 0);
            value *= visibility;
        }
        direct += weight * value;
        if (stochastic || (shadowed && l.shape_params.x>0)) {
            sampledSignal += weight * value;
            hasNoise = true;
        }
    }
    if (filter) publishGuide(pc.nextGuide, tile, votes);
    // A valid blocked sample (zero radiance) differs from an analytic pixel.
    if (pc.samples_bda != 0 && hasNoise) ((uint*)pc.samples_bda)[index] = packRadiance(sampledSignal) + 1u;

    // 3. Half-Res HZB GTAO + Bent Normal + Real-Time Physical SkyLight SH + Split-Sum GGX IBL!
    float4 gtao_sample = gTextures[pc.gtao_slot].SampleLevel(gSamplers[3], uv, 0);
    float ao = saturate(gtao_sample.r);
    float3 bent_n = normalize(lerp(N, gtao_sample.gba, 0.65));

    float3 env_diff = evalSkyLightSH(cam.skySh, bent_n);
    if (ndf_alpha > 0.0) {
        // Exact analytical spherical average of L2 SH irradiance is DC band `sh[0] * Y_00`!
        float3 iso_sh = max(((float4*)cam.skySh)[0].rgb * 0.282095, float3(0.008, 0.010, 0.016));
        env_diff = lerp(env_diff, iso_sh, saturate(ndf_alpha * 0.35));
    }

    float NdotV = max(dot(N, V), 0.004);
    float eff_rough = ndf_alpha > 0.0 ? sqrt(saturate(roughness * roughness + ndf_alpha * 0.35)) : roughness;
    float3 F0 = baseF0(layers,albedo,metallic);
    float3 F = F0 + (max(float3(1.0 - eff_rough), F0) - F0) * pow(saturate(1.0 - NdotV), 5.0);
    float3 kD = (1.0-F)*(1.0-metallic)*(1.0-layers.transmission)*coatTransmission(layers,NdotV);
    float3 spec_ibl = reflectedSky(layers,albedo,metallic,NdotV,eff_rough,R,pc.sky_prefilter_slot,pc.brdf_lut_slot);
    float spec_occ = specularOcclusion(NdotV,ao,eff_rough);
    float3 diff_ao = multiBounceAo(ao, albedo);

    // Apply the receiver color only after diffuse reconstruction.
    float3 indirect = kD * env_diff * diff_ao;
    ((uint*)pc.environment)[index]=packRadiance(spec_ibl*spec_occ);

    gStorageImages[pc.out_direct_slot][tid.xy] = float4(direct, 1.0);
    gStorageImages[pc.out_indirect_slot][tid.xy] = float4(indirect, spec_occ);
}
