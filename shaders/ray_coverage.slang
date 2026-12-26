// Only alpha-tested instances request candidate intersections. Opaque
// triangles still commit directly in hardware.
//
// Triple-Mode Ray Triangle Fetch (`fetchRayTriangle`):
//   1) `row.batch == 0`: Zero-copy `.ndag` v13 Per-Page CLAS fast path — treats hardware
//      `CandidateClusterID`/`CommittedClusterID` as packed `(is_root<<31)|(phys_slot<<9)|local_c`,
//      decodes `GpuVertex` directly from the resident 64/128 KiB geometry page, and marks the
//      page hot in `geom_page_used_bits_bda` (zero `RayGeometry`/`RayAttribute` VRAM duplicate!).
//   2) `row.batch != 0 && g.clusters == 0`: Standard KHR triangle BLAS (`uint32` indices + `RayAttribute`).
//   3) `row.batch != 0 && g.clusters > 0`: Dynamic deformed CLAS (`uint8` indices + optional `dynamicNormals`).
import virtual_texture;

struct RayGeometry {
    uint64_t indices, positions, dynamicNormals, topology;
    uint clusters, vertices;
    uint _pad0, _pad1;
};
struct RayBinding {
    uint64_t batch;
    uint material, tint;
};
struct RayAttribute {
    uint normal;
    float2 uv;
};

uint rayIndex(uint64_t base, uint index) {
    return (((uint*)base)[index >> 2] >> ((index & 3u)*8)) & 255u;
}

bool fetchRayTriangle(
    GpuCamera cam,
    uint64_t table,
    uint instance,
    uint cluster,
    uint primitive,
    out RayBinding row,
    out float3 pos[3],
    out float2 uv[3],
    out uint normalOct[3],
    out bool hasDeformation,
    out float3 deformation[3]
) {
    row = (RayBinding)0;
    [unroll] for (uint k = 0; k < 3; ++k) {
        pos[k] = 0;
        uv[k] = 0;
        normalOct[k] = 0;
        deformation[k] = 0;
    }
    hasDeformation = false;
    if (table == 0 || instance >= *(uint*)table) return false;
    row = ((RayBinding*)table)[instance + 1];

    // Mode 1: Zero-copy `.ndag` Per-Page CLAS hit (`row.batch == 0`).
    if (row.batch == 0ull) {
        if (cluster == PHYS_PAGE_INVALID) return false;
        uint64_t page_bda;
        GpuGeomPageHeader hdr;
        GpuMeshlet m;
        fetchPagedCluster(cam, cluster, page_bda, hdr, m);
        if (page_bda == 0ull || primitive >= meshletTriangleCount(m)) return false;
        markGeomPageUsed(cam, cluster);
        uint packed_tri = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + primitive];
        uint vc = meshletVertexCount(m);
        uint vbase = meshletVertexOffset(m);
        VertexData* verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
        uint idx[3] = {
            packed_tri & 0xFFu,
            (packed_tri >> 8u) & 0xFFu,
            (packed_tri >> 16u) & 0xFFu
        };
        [unroll] for (uint i = 0; i < 3; ++i) {
            if (idx[i] >= vc) return false;
            VertexData gv = verts[vbase + idx[i]];
            pos[i] = gv.pos;
            normalOct[i] = gv.oct_normal;
            uv[i] = gv.uv;
        }
        return true;
    }

    RayGeometry g = *(RayGeometry*)row.batch;
    uint3 vertices = 0;
    if (g.clusters == 0u) {
        // Mode 2: Standard KHR triangle BLAS (`uint32` indices, `RayAttribute*` at `g.topology`).
        uint* idx32 = (uint*)g.indices;
        [unroll] for (uint i = 0; i < 3; ++i) {
            uint v = idx32[primitive * 3u + i];
            if (v >= g.vertices) return false;
            vertices[i] = v;
        }
    } else {
        // Mode 3: Dynamic deformed CLAS (`uint8` indices + `[ClusterRange; clusters]`).
        if (cluster >= g.clusters) return false;
        uint4 range = ((uint4*)g.topology)[cluster];
        if (primitive >= range.z) return false;
        [unroll] for (uint i = 0; i < 3; ++i) {
            uint v = rayIndex(g.indices, range.x + primitive * 3u + i);
            if (v >= range.w || v + range.y >= g.vertices) return false;
            vertices[i] = v + range.y;
        }
    }

    RayAttribute* attr = (RayAttribute*)(g.topology + uint64_t(g.clusters) * 16ull);
    hasDeformation = g.dynamicNormals != 0ull;
    [unroll] for (uint i = 0; i < 3; ++i) {
        uint v = vertices[i];
        pos[i] = ((float3*)g.positions)[v];
        uv[i] = attr[v].uv;
        normalOct[i] = hasDeformation ? ((uint*)g.dynamicNormals)[v] : attr[v].normal;
    }
    if (hasDeformation) {
        float3* steps = (float3*)(g.dynamicNormals + uint64_t(g.vertices) * 4ull);
        [unroll] for (uint i = 0; i < 3; ++i) {
            deformation[i] = steps[vertices[i]];
        }
    }
    return true;
}

// Invert the triangle's local two-dimensional basis. Reusing edge lengths
// independently underestimates the footprint of slanted thin triangles.
void rayFootprint(float3 e1,float3 e2,float2 du,float2 dv,float3 dir,float diameter,
                  out float3 dx,out float3 dy,out float2 tx,out float2 ty) {
    float3 n=cross(e1,e2);
    float inv=rsqrt(max(dot(n,n),1e-20));
    n*=inv;
    float width=diameter/max(abs(dot(n,dir)),0.2);
    float len1=max(length(e1),1e-7);
    float3 u=e1/len1;
    dx=u*width;
    dy=cross(n,u)*width;
    tx=du*(width/len1);
    ty=(dv-du*(dot(u,e2)/len1))*(width*len1*inv);
}

bool coveredHit(GpuCamera cam,uint64_t table,uint instance,uint cluster,uint primitive,
                float2 bary,float3x4 model,float3 dir,float diameter) {
    RayBinding row;
    float3 pos[3];
    float2 vuv[3];
    uint normalOct[3];
    bool hasDef;
    float3 def[3];
    if(!fetchRayTriangle(cam,table,instance,cluster,primitive,row,pos,vuv,normalOct,hasDef,def)) return false;
    GpuMaterial mat=((GpuMaterial*)cam.cull_materials_bda)[row.material];
    float2 a=vuv[0],du=vuv[1]-a,dv=vuv[2]-a;
    float2 uv=a+du*bary.x+dv*bary.y;
    float2 tx=0,ty=0;
    if(mat.tex_slots.x!=0xffffffffu) {
        float3 e1=mul((float3x3)model,pos[1]-pos[0]);
        float3 e2=mul((float3x3)model,pos[2]-pos[0]);
        float3 dx,dy;
        rayFootprint(e1,e2,du,dv,dir,diameter,dx,dy,tx,ty);
    }
    GpuVisFrameDesc vf=*(GpuVisFrameDesc*)cam.vis_frame_bda;
    return coverage(cam,vf.vt_table_bda,mat,uv,tx,ty)>=mat.pbr_params.z;
}

float pixelCone(GpuCamera cam) {
    return 2.0/max(abs(cam.proj[1][1])*float(cam.screen_and_counts.y),1e-5);
}
#ifndef RAY_NO_SHADOW_RAY
bool shadowRay(GpuCamera cam,uint64_t tlas,uint64_t table,float3 origin,float3 dir,float distance,float tMin=0.003) {
    // TLAS instances are anchored at the 1024m quantized persistent `scene_origin`
    // so static world geometry stays bit-identical across camera motion.
    float3 tlas_origin = origin + cam.scene_origin_delta.xyz;
#ifdef FIXED_OPAQUE_SURFACES
    return occluded(tlas,tlas_origin,dir,distance,tMin);
#else
    if(table==0) return occluded(tlas,tlas_origin,dir,distance,tMin);
    RayDesc ray={tlas_origin,tMin,dir,max(tMin,distance)};
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SHADOW,ray);
    while(q.Proceed()){
        if(coveredHit(cam,table,q.CandidateInstanceID(),uint(q.CandidateClusterID()),
            q.CandidatePrimitiveIndex(),q.CandidateTriangleBarycentrics(),
            q.CandidateObjectToWorld3x4(),dir,q.CandidateTriangleRayT()*pixelCone(cam))) q.CommitNonOpaqueTriangleHit();
    }
    return q.CommittedStatus()==COMMITTED_TRIANGLE_HIT;
#endif
}

// Secondary/indirect hit lighting shadow rays use hardware-only opaque traversal
// (matching UE 5.10 Lumen HitLighting) to avoid VT cutout evaluation inside nested rays.
bool indirectShadowRay(GpuCamera cam,uint64_t tlas,float3 origin,float3 dir,float distance,float tMin=0.003) {
    return occluded(tlas,origin+cam.scene_origin_delta.xyz,dir,distance,tMin);
}
#endif
