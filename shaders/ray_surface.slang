// Template-local offsets, not raster primitive IDs. See ray_scene/surfaces.rs.
struct RayGeometry {
    uint64_t indices, positions, dynamicNormals;
    uint clusters, vertices;
};
struct RayBinding {
    uint64_t batch;
    uint material, tint;
};
struct RayAttribute {
    uint normal;
    float2 uv;
};

struct RayHit {
    float t;
    uint instance, cluster, primitive;
    float3 weights;
    float3x3 objectToWorld, normalToWorld;
};

bool closestSurface(uint64_t tlas, float3 origin, float3 dir, float extent, out RayHit hit) {
    hit = (RayHit)0;
    RayDesc ray = {origin,0.008,dir,extent};
    RayQuery<RAY_FLAG_FORCE_OPAQUE> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SURFACE,ray);
    while (q.Proceed()) {}
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    hit.t = q.CommittedRayT();
    hit.instance = q.CommittedInstanceID();
    hit.cluster = uint(q.CommittedClusterID());
    hit.primitive = q.CommittedPrimitiveIndex();
    float2 uv = q.CommittedTriangleBarycentrics();
    hit.weights = float3(1.0-uv.x-uv.y,uv);
    hit.objectToWorld = (float3x3)q.CommittedObjectToWorld3x4();
    hit.normalToWorld = transpose((float3x3)q.CommittedWorldToObject3x4());
    return true;
}

uint rayIndex(uint64_t base, uint index) {
    return (((uint*)base)[index >> 2] >> ((index & 3u)*8)) & 255u;
}

bool hitSurface(GpuCamera cam, uint64_t table, RayHit hit, float3 p, float3 dir, float coneAngle, out SurfaceData s) {
    s = (SurfaceData)0;
    if (table == 0 || hit.instance >= *(uint*)table) return false;
    RayBinding row = ((RayBinding*)table)[hit.instance+1];
    RayGeometry g = *(RayGeometry*)row.batch;
    if (hit.cluster >= g.clusters) return false;
    uint4 range = ((uint4*)(row.batch + 32))[hit.cluster];
    if (hit.primitive >= range.z) return false;
    RayAttribute* attr = (RayAttribute*)(row.batch + 32 + g.clusters*16);
    float3 pos[3];
    float2 uv[3];
    float3 normal = 0;
    [unroll] for (uint i=0; i<3; i++) {
        uint local = rayIndex(g.indices,range.x + hit.primitive*3 + i);
        uint v = local + range.y;
        if (local >= range.w || v >= g.vertices) return false;
        pos[i] = ((float3*)g.positions)[v];
        uv[i] = attr[v].uv;
        uint oct = attr[v].normal;
        if (g.dynamicNormals != 0) oct = ((uint*)g.dynamicNormals)[v];
        normal += unpackVertexNormal(oct)*hit.weights[i];
    }
    float3 e1 = mul(hit.objectToWorld,pos[1]-pos[0]);
    float3 e2 = mul(hit.objectToWorld,pos[2]-pos[0]);
    float2 du = uv[1]-uv[0], dv = uv[2]-uv[0];
    GpuMaterial m = ((GpuMaterial*)cam.cull_materials_bda)[row.material];
    s = baseSurface(m,row.material,unpackColorU8x4(row.tint));
    s.p = p;
    s.ng = unitOr(cross(e1,e2),-dir);
    if (dot(s.ng,dir)>0) s.ng = -s.ng;
    s.n = unitOr(mul(hit.normalToWorld,normal),s.ng);
    if (dot(s.n,s.ng)<0) s.n = -s.n;
    s.uv = uv[0]*hit.weights.x + uv[1]*hit.weights.y + uv[2]*hit.weights.z;
    GpuVisFrameDesc vf = *(GpuVisFrameDesc*)cam.vis_frame_bda;
    // A secondary hit reads the best already resident ancestor. Do not let
    // indirect bounces displace the primary screen's texture working set.
    vf.svt_feedback_bda = 0;
    float3 pal = 1;
    float2 rm = m.pbr_params.yx;
    if ((m.extra_slots.w&MAT_FLAG_UV_LUT)!=0 && m.tex_slots.y!=0xffffffffu) {
        pal = 0;
        rm = 0;
        [unroll] for (uint i=0; i<3; i++) {
            float3 a;
            float2 b;
            vtLoadPalette(vf.vt_table_bda,m.tex_slots.y,int(round(uv[i].x)),a,b);
            pal += a*hit.weights[i];
            rm += b*hit.weights[i];
        }
    }
    float width = max(0.002,hit.t*coneAngle)/max(0.2,abs(dot(s.ng,dir)));
    float sx = width/max(length(e1),1e-6), sy = width/max(length(e2),1e-6);
    evaluateSurface<MATERIAL_BIN_COUNT>(cam,vf,m,s.shading,-dir,e1*sx,e2*sy,du*sx,dv*sy,0,false,1,0.5,pal,rm,s);
    return true;
}

float3 secondaryLight(GpuCamera cam, uint64_t lights, uint64_t tlas, SurfaceData s) {
    float3 direct = s.emission;
    float3 diffuse = diffuseResponse(s);
    if (cam.primary_shadow_light_idx < cam.screen_and_counts.z && any(diffuse>0)) {
        GpuLight l = ((GpuLight*)lights)[cam.primary_shadow_light_idx];
        float3 sun = -normalize(l.dir_and_type.xyz);
        float cosine = saturate(dot(s.n,sun));
        if (cosine>0 && !occluded(tlas,offsetSurface(s.p,s.ng,sun),sun,10000.0))
            direct += diffuse*(cosine/3.14159265)*l.color_and_power.rgb*l.color_and_power.w;
    }
    return direct;
}
