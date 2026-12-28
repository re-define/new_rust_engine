struct LightResponse {
    float3 diffuse, specular;
};
LightResponse response(float3 diffuse,float3 specular) {
    LightResponse r={diffuse,specular};
    return r;
}
float3 combined(LightResponse r) { return r.diffuse+r.specular; }

// Receiver response shared by the exhaustive and sampled direct paths.
// Include after LightingPush for the LTC lookup slots.
float distributionGGXAlpha2(float NdotH, float a2) {
    float d = (NdotH * a2 - NdotH) * NdotH + 1.0;
    return a2 / max(3.14159265 * d * d, 1e-5);
}

float distributionGGX(float NdotH, float rough) {
    float a = rough * rough;
    return distributionGGXAlpha2(NdotH, a * a);
}

float geometrySmith(float NdotV, float NdotL, float rough) {
    float r = rough + 1.0;
    float k = (r * r) / 8.0;
    float gv = NdotV / (NdotV * (1.0 - k) + k);
    float gl = NdotL / (NdotL * (1.0 - k) + k);
    return gv * gl;
}

float3 fresnelSchlick(float cosTheta, float3 F0) {
    float a = saturate(1.0 - cosTheta);
    float a2 = a * a;
    return F0 + (1.0 - F0) * (a2 * a2 * a);
}

/// Jimenez 2016 Multi-Bounce Albedo AO (prevents colored stone/foliage crevices from turning muddy gray!).
float3 multiBounceAo(float ao, float3 albedo) {
    float3 a =  2.0404 * albedo - 0.3324;
    float3 b = -4.7951 * albedo + 0.6417;
    float3 c =  2.7552 * albedo + 0.6903;
    return max(float3(ao), ((ao * a + b) * ao + c) * ao);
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
    float3 vp = V - N * dot(V, N);
    float3 T1 = (dot(vp, vp) > 1e-6) ? normalize(vp) : buildTangentBasis(N)[0];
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
    // `integrateEdgeVec` already includes `1 / (2*pi)`; `max(z, 0) * len` is the exact form factor in `[0, 1]`.
    return max(z, 0.0) * len;
}

LightResponse evalLtcAreaLight(
    GpuLight l, float3 P, float3 N, float3 V,
    float3 albedo, float metallic, float roughness, Lobes layers
) {
    float3 to_c = l.pos_and_range.xyz - P;
    float dist = length(to_c);
    float range = max(l.pos_and_range.w, 0.1);
    if (dist > range) return (LightResponse)0;
    float win = lightRangeWindow(dist*dist,range);

    uint ltype = (uint)(l.dir_and_type.w + 0.5);
    float3 emit_n = normalize(l.dir_and_type.xyz);
    bool two_sided = (uint(l.shape_params.w) & 1u) != 0;
    if (!two_sided && dot(P - l.pos_and_range.xyz, emit_n) <= -0.02) return (LightResponse)0;

    float3x3 lb = buildTangentBasis(emit_n);
    // `DiskArea` (`ltype == 4`) packs `shape_params.x = radius`; match disk area `pi * r^2` with square half-extent `r * sqrt(pi/4)`.
    float half_w = (ltype == 4u)
        ? max(l.shape_params.x * 0.8862269, 0.15)
        : max(l.shape_params.x * 0.5, 0.15);
    float half_h = (ltype == 4u)
        ? half_w
        : max((l.shape_params.y > 0.01 ? l.shape_params.y : l.shape_params.x) * 0.5, 0.15);
    float3 ex = lb[0] * half_w;
    float3 ey = lb[1] * half_h;
    float3 c = l.pos_and_range.xyz;
    // Counter-clockwise winding as seen from front (`+emit_n`) so `vsum.z > 0` for receivers facing the emitter.
    float3 pts[4] = { c - ex - ey, c - ex + ey, c + ex + ey, c + ex - ey };

    float ndv = saturate(dot(N, V));
    float2 ltc_uv = clamp(float2(roughness, sqrt(max(1.0 - ndv, 0.0))), float2(0.01), float2(0.99));
    float4 t1 = gTextures[pc.ltc&65535u].SampleLevel(gSamplers[3], ltc_uv, 0);
    float2 t2 = gTextures[pc.ltc>>16].SampleLevel(gSamplers[3], ltc_uv, 0).rg;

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
    return response(diff_col*(diff_ff*film*film)*light_col,
        (spec_col*film*film+layers.coat*schlick(ndv,0.04))*spec_ff*light_col);
}

// Blend the two-sided leaf response toward an SGGX distribution
// for broad clusters and voxels. Narrow leaves share the triangle limit.
LightResponse evalSggxFoliageBrdf(
    float3 N, float3 V, float3 L,
    float3 albedo, float roughness, float ndf_alpha,
    float3 lightCol, float shadowVis
) {
    float NoL = dot(N, L);
    float NoV = max(abs(dot(N, V)), 0.05);
    float VoL = dot(V, L);
    float3 hv = V + L;
    float h2 = dot(hv, hv);
    float3 H = (h2 > 1e-8) ? (hv * rsqrt(h2)) : N;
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

    // Shared UE 5.7 `TwoSidedBxDF` forward-scatter subsurface transmission derived from surface albedo
    float wrap_back = saturate((-NoL + 0.5) / 2.25);
    float scatter = distributionGGXAlpha2(saturate(-VoL), 0.36) * 0.20;
    float3 trans_tint = leafTransmissionTint(albedo);
    float3 trans = albedo * trans_tint * (wrap_back * scatter);

    return response((diffuse+trans)*lightCol*shadowVis,spec*lightCol*shadowVis);
}

LightResponse evalBrdfAreaNorm(
    float3 N, float3 V, float3 L_diff, float3 L_spec,
    float3 albedo, float metallic, float roughness, uint shading,
    float ndf_alpha,
    float3 lightCol, float shadowVis,
    float source_radius, float light_dist, Lobes layers
) {
    float rawNdotL = dot(N, L_diff);
    if (shading == SHADING_TOON) {
        // Soft painterly Ghibli / Cel BRDF: broad readable lit planes, soft terminator wrap,
        // warm penumbra edge lift, clean roughness-driven highlights, and gentle sky grazing rim.
        float ndlBand = smoothstep(-0.08, 0.24, rawNdotL);
        float shdBand = smoothstep(0.10, 0.72, shadowVis);
        float lit = ndlBand * shdBand;
        float penumbraGlow = exp(-pow((rawNdotL - 0.06) / 0.18, 2.0)) * shdBand;
        float band = lerp(0.18, 0.96, lit) + penumbraGlow * 0.08;
        float3 hv = V + L_spec;
        float h2 = dot(hv, hv);
        float3 H = (h2 > 1e-8) ? (hv * rsqrt(h2)) : N;
        float specThreshold = lerp(0.84, 0.96, roughness);
        float spec = smoothstep(specThreshold - 0.05, specThreshold + 0.04, dot(N, H))
                   * pow(saturate(1.0 - roughness), 1.4) * 0.32 * shdBand;
        float rim = pow(saturate(1.0 - max(dot(N, V), 0.0)), 3.2) * (0.10 + 0.14 * lit);
        return response(albedo * (band * (1.0 / 3.14159265)) * lightCol, (spec + rim) * lightCol * 0.28);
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
        return response(albedo*lightCol*(shadowVis/3.14159265)*(1-metallic)*(1-layers.f0)*scattered,0);
    }
    float NdotV = max(dot(N, V), 0.001);
    float3 hv = V + L_spec;
    float h2 = dot(hv, hv);
    float3 H = (h2 > 1e-8) ? (hv * rsqrt(h2)) : N;
    float NdotH = max(dot(N, H), 0.0);
    float HdotV = max(dot(H, V), 0.0);

    // Karis 2013 Sphere/Tube Energy-Conserving Roughness Broadening (`a' = saturate(a + r / (2d))`).
    // Evaluating GGX / elliptical NDF directly at `a'` already applies the `(a / a')^2` peak reduction
    // while keeping total hemispherical energy normalized to 1.0 (no duplicate `* energy_norm`!).
    float a = max(roughness * roughness, 0.004);
    float a_prime = saturate(a + source_radius / max(2.0 * light_dist, 0.1));
    float eff_rough = sqrt(a_prime);

    float3 F0 = baseF0(layers,albedo,metallic);
    float D = (layers.aniso==0 ? distributionGGX(NdotH,eff_rough) :
        ellipticalD(N,H,layers,a_prime));
    float G = geometrySmith(NdotV, NdotL, roughness);
    float3 F = fresnelSchlick(HdotV, F0);

    float3 kD = (1.0 - F) * (1.0 - metallic);
    float3 spec = (D * G * F) / max(4.0 * NdotV * NdotL, 1e-4);
    float3 diffuse=kD*(1-layers.transmission)*albedo*(diffuseCos/3.14159265);
    spec*=NdotL;
    if (layers.coat>0) {
        float ca=saturate(layers.coatRough*layers.coatRough+source_radius/max(2.0*light_dist,0.1));
        float coat=distributionGGX(NdotH,sqrt(ca))*geometrySmith(NdotV,NdotL,layers.coatRough)
                  * schlick(HdotV,0.04)/max(4*NdotV,1e-4);
        float trans=coatTransmission(layers,NdotV)*coatTransmission(layers,NdotL);
        diffuse*=trans;
        spec=spec*trans+layers.coat*coat;
    }
    return response(diffuse*lightCol*shadowVis,spec*lightCol*shadowVis);
}

LightResponse evalLocalLight(
    GpuLight l, float3 P, float3 N, float3 V, float3 R,
    float3 albedo, float metallic, float roughness, uint shading,
    float ndf_alpha, Lobes layers
) {
    uint ltype = (uint)(l.dir_and_type.w + 0.5);
    float3 col = l.color_and_power.rgb * l.color_and_power.w;

    if (ltype == 3u || ltype == 4u) {
        // Heitz 64×64 LTC Analytic Area Light (RectArea / DiskArea)
        return evalLtcAreaLight(l, P, N, V, albedo, metallic, roughness,layers);
    }

    float3 toL = localLightVector(l, ltype, P);
    float dist2 = dot(toL, toL);
    float range = max(l.pos_and_range.w, 0.1);
    if (dist2 < 1e-8 || dist2 > range * range) return (LightResponse)0;
    float dist = sqrt(max(dist2, 1e-4));
    float3 L_diff = toL / dist;
    float3 L_spec = L_diff;
    float src_radius = max(l.shape_params.x, 0.05);
    float atten = localAttenuation(l,ltype,dist2);
    atten *= lightAngularWeight(l, ltype, L_diff);

    if (ltype == 1u || ltype == 2u) {
        // Karis Sphere Representative Point for crisp area specular highlights
        float3 center_to_ray = dot(toL, R) * R - toL;
        float3 closest_pt = toL + center_to_ray * saturate(src_radius / max(length(center_to_ray), 1e-4));
        if (dot(closest_pt,closest_pt)>1e-8) L_spec = normalize(closest_pt);

    } else if (ltype == 5u) {
        // Karis `ClosestPointLineToRay` Analytic TubeArea Light
        float3 axis = normalize(l.dir_and_type.xyz);
        float halfLen = 0.5 * max(l.shape_params.y, 0.0);
        float3 p0 = l.pos_and_range.xyz - axis * halfLen;
        float3 p1 = l.pos_and_range.xyz + axis * halfLen;
        float3 L0 = p0 - P;
        float3 L1 = p1 - P;
        float3 Ld = L1 - L0;

        // Closest point on segment to reflection ray R for exact elongated specular tube highlight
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
