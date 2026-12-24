#ifndef RAY_TRACE_ONLY
#include "ray_motion.slang"
#endif

// World, radiance and screen probe queries share the same material footprint.
static const float PROBE_CONE=0.07;
struct RayHit {
    float t,diameter;
    uint instance, cluster, primitive;
    bool front;
    float3 weights;
    float3x3 objectToWorld, normalToWorld;
};

// Exact inverse-transpose of a 3x3 linear transform for wavefront hit shading
// without carrying both objectToWorld and worldToObject across queue stages.
float3x3 inverseTranspose3x3(float3x3 m) {
    float3 c0 = cross(m[1], m[2]);
    float3 c1 = cross(m[2], m[0]);
    float3 c2 = cross(m[0], m[1]);
    float det = dot(m[0], c0);
    float invDet = abs(det) > 1e-20 ? rcp(det) : 1.0;
    return float3x3(c0 * invDet, c1 * invDet, c2 * invDet);
}

// Depth alone is ambiguous where two materials meet or a thin layer
// lies close to a wall. Verify the raster material before reusing lighting.
bool matchesRayMaterial(uint64_t table,RayHit hit,uint rasterSlot) {
    if(hit.instance>=*(uint*)table)return false;
    return ((RayBinding*)table)[hit.instance+1].material==rasterSlot;
}

#ifndef RAY_NO_CLOSEST_HIT
bool closestSurfaceFrom(GpuCamera cam,uint64_t table,uint64_t tlas, float3 origin, float3 dir, float minimum, float extent,float coneAngle,out RayHit hit) {
    hit = (RayHit)0;
    // TLAS instances live in persistent 1024m `scene_origin` space; translate ray origin once.
    RayDesc ray = {origin + cam.scene_origin_delta.xyz,minimum,dir,extent};
#ifdef FIXED_OPAQUE_SURFACES
    RayQuery<RAY_FLAG_FORCE_OPAQUE | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SURFACE,ray);
    while(q.Proceed()) {}
#else
    RayQuery<RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SURFACE,ray);
    while(q.Proceed()){
        if(coveredHit(cam,table,q.CandidateInstanceID(),uint(q.CandidateClusterID()),
            q.CandidatePrimitiveIndex(),q.CandidateTriangleBarycentrics(),
            q.CandidateObjectToWorld3x4(),dir,max(0.002,q.CandidateTriangleRayT()*coneAngle))) q.CommitNonOpaqueTriangleHit();
    }
#endif
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    hit.t = q.CommittedRayT();
    hit.diameter=max(0.002,hit.t*coneAngle);
    hit.front = q.CommittedTriangleFrontFace();
    hit.instance = q.CommittedInstanceID();
    hit.cluster = uint(q.CommittedClusterID());
    hit.primitive = q.CommittedPrimitiveIndex();
    float2 uv = q.CommittedTriangleBarycentrics();
    hit.weights = float3(1.0-uv.x-uv.y,uv);
    hit.objectToWorld = (float3x3)q.CommittedObjectToWorld3x4();
    hit.normalToWorld = transpose((float3x3)q.CommittedWorldToObject3x4());
    return true;
}

bool closestSurface(GpuCamera cam,uint64_t table,uint64_t tlas, float3 origin, float3 dir, float extent,float coneAngle,out RayHit hit) {
    return closestSurfaceFrom(cam,table,tlas,origin,dir,0.008,extent,coneAngle,hit);
}
#endif

#ifndef RAY_TRACE_ONLY

bool hitSurfaceMotion(GpuCamera cam, uint64_t table, RayHit hit, float3 p, float3 dir,
    out SurfaceData s,out float speed,out bool dynamic) {
    speed=0;
    dynamic=false;
    s = (SurfaceData)0;
    RayBinding row;
    RayGeometry g;
    uint3 vertices;
    if (!triangleData(table,hit.instance,hit.cluster,hit.primitive,row,g,vertices)) return false;
    RayAttribute* attr = (RayAttribute*)(g.topology + uint64_t(g.clusters)*16);
    float3 pos[3];
    float2 uv[3];
    float3 normal = 0;
    [unroll] for (uint i=0; i<3; i++) {
        uint v=vertices[i];
        pos[i] = ((float3*)g.positions)[v];
        uv[i] = attr[v].uv;
        uint oct = attr[v].normal;
        if (g.dynamicNormals != 0) oct = ((uint*)g.dynamicNormals)[v];
        normal += unpackVertexNormal(oct)*hit.weights[i];
    }
    uint64_t rows=rayMotionRows(table,hit.instance);
    dynamic=rows!=0 || g.dynamicNormals!=0;
    if(dynamic) {
        float3 local=pos[0]*hit.weights.x+pos[1]*hit.weights.y+pos[2]*hit.weights.z;
        float3 deformation=0;
        if(g.dynamicNormals!=0) {
            float3* steps=(float3*)(g.dynamicNormals+uint64_t(g.vertices)*4);
            [unroll]for(uint j=0;j<3;++j)deformation+=steps[vertices[j]]*hit.weights[j];
        }
        speed=length(rayDisplacement(rows,hit.objectToWorld,local,deformation));
    }
    float3 e1 = mul(hit.objectToWorld,pos[1]-pos[0]);
    float3 e2 = mul(hit.objectToWorld,pos[2]-pos[0]);
    float2 du = uv[1]-uv[0], dv = uv[2]-uv[0];
    GpuMaterial m = ((GpuMaterial*)cam.cull_materials_bda)[row.material];
#ifdef FIXED_OPAQUE_SURFACES
    m.program = 0;
#endif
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
    float3 dx,dy;
    float2 tx,ty;
    rayFootprint(e1,e2,du,dv,dir,hit.diameter,dx,dy,tx,ty);
    evaluateSurface<MATERIAL_BIN_COUNT>(cam,vf,m,s.shading,-dir,dx,dy,tx,ty,0,false,1,0.5,pal,rm,s);
    if ((m.extra_slots.w&MAT_FLAG_COVERAGE_PAIR)!=0)
        filterCoverage(m,transpose(hit.normalToWorld),-dir,hit.diameter,s);
    return true;
}

bool hitSurface(GpuCamera cam,uint64_t table,RayHit hit,float3 p,float3 dir,out SurfaceData s) {
    float speed;
    bool dynamic;
    return hitSurfaceMotion(cam,table,hit,p,dir,s,speed,dynamic);
}
#endif
