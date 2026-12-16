#include "world_lights.slang"
#include "light_visibility.slang"

struct RayHit {
    float t;
    uint instance, cluster, primitive;
    bool front;
    float3 weights;
    float3x3 objectToWorld, normalToWorld;
};

// Depth alone is ambiguous where two materials meet or a thin layer
// lies close to a wall. Verify the raster material before reusing lighting.
bool matchesRayMaterial(uint64_t table,RayHit hit,uint rasterSlot) {
    if(hit.instance>=*(uint*)table)return false;
    return ((RayBinding*)table)[hit.instance+1].material==rasterSlot;
}

bool closestSurfaceFrom(GpuCamera cam,uint64_t table,uint64_t tlas, float3 origin, float3 dir, float minimum, float extent, out RayHit hit) {
    hit = (RayHit)0;
    RayDesc ray = {origin,minimum,dir,extent};
    RayQuery<RAY_FLAG_NONE> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SURFACE,ray);
    while(q.Proceed()){
        if(coveredHit(cam,table,q.CandidateInstanceID(),uint(q.CandidateClusterID()),
            q.CandidatePrimitiveIndex(),q.CandidateTriangleBarycentrics())) q.CommitNonOpaqueTriangleHit();
    }
    if (q.CommittedStatus() != COMMITTED_TRIANGLE_HIT) return false;
    hit.t = q.CommittedRayT();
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

bool closestSurface(GpuCamera cam,uint64_t table,uint64_t tlas, float3 origin, float3 dir, float extent, out RayHit hit) {
    return closestSurfaceFrom(cam,table,tlas,origin,dir,0.008,extent,hit);
}

bool hitSurface(GpuCamera cam, uint64_t table, RayHit hit, float3 p, float3 dir, float coneAngle, out SurfaceData s) {
    s = (SurfaceData)0;
    RayBinding row;
    RayGeometry g;
    uint3 vertices;
    if (!triangleData(table,hit.instance,hit.cluster,hit.primitive,row,g,vertices)) return false;
    RayAttribute* attr = (RayAttribute*)(row.batch + 32 + g.clusters*16);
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

float3 diffuseHitLighting(GpuCamera cam,uint64_t tlas,uint64_t table,float3 p,float3 ng,float3 n,
                          float3 diffuse,float3 emission) {
    float3 direct=emission;
    uint key=weather(cam).key_light;
    if (key<cam.screen_and_counts.z && any(diffuse>0)) {
        float3 sun=cam.shadow_direction_radius.xyz;
        float cosine=saturate(dot(n,sun));
        bool cast=key==cam.primary_shadow_light_idx && (cam.camera_flags&CAMERA_FLAG_SUN_SHADOW)!=0;
        if(cosine>0 && (!cast || !shadowRay(cam,tlas,table,offsetSurface(p,ng,sun),sun,10000.0)))
            direct+=diffuse*(cosine/3.14159265)*keyIlluminance(cam,p);
    }
    int3 cell=int3(floor((p-gridOrigin(cam))/float(WORLD_LIGHT_CELL)));
    if (any(diffuse>0) && all(cell>=0) && all(cell<WORLD_GRID)) {
        uint offset=worldCellIndex(cell);
        uint* grid=(uint*)cam.world_light_grid;
        uint tail=grid[offset+WORLD_LIGHT_STRIDE-1u];
        uint count=WORLD_LIGHT_ANCHORS+min(tail,WORLD_LIGHT_TAIL);
        [loop] for(uint i=0;i<count;i++) {
            uint id=grid[offset+i]&4095u;
            if(id==0) break;
            GpuLight l=((GpuLight*)cam.world_lights)[id-1];
            uint kind=uint(l.dir_and_type.w+0.5);
            float3 d=localLightVector(l,kind,p);
            float d2=dot(d,d);
            if (d2<1e-6 || d2>=l.pos_and_range.w*l.pos_and_range.w) continue;
            float3 toward=d*rsqrt(d2);
            float k=saturate(dot(n,toward))*localAttenuation(l,kind,d2)*lightAngularWeight(l,kind,toward);
            if (k<=0) continue;
            if(i>=WORLD_LIGHT_ANCHORS) k*=tailWeight(tail);
            k*=localBeamVisibility(cam,p,d);
            k*=localVisibility(cam,tlas,table,0,(cam.camera_flags&CAMERA_FLAG_LOCAL_SHADOW)!=0,
                l,p,ng,cam.screen_and_counts.w^mixBits(offset));
            direct+=diffuse*l.color_and_power.rgb*(l.color_and_power.w*k/3.14159265);
        }
    }
    return direct;
}

float3 secondaryLight(GpuCamera cam,uint64_t tlas,uint64_t table,SurfaceData s) {
    return diffuseHitLighting(cam,tlas,table,s.p,s.ng,s.n,diffuseResponse(s),s.emission);
}
