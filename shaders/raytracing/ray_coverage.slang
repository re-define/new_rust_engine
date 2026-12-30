// Only alpha-tested instances request candidate intersections. Opaque
// triangles still commit directly in hardware.
//
// Triple-Mode Ray Triangle Fetch (`fetchRayTriangle`):
//   1) `row.batch == 0`: Zero-copy `.ndag` v13 Per-Page CLAS fast path — treats hardware
//      `CandidateClusterID`/`CommittedClusterID` as packed `(is_root<<31)|(phys_slot<<9)|local_c`,
//      decodes `GpuVertex` directly from the resident 64/128 KiB geometry page, and marks the
//      page hot in `geom_page_used_bits_bda` (zero `RayGeometry`/`RayAttribute` VRAM duplicate!).
//   2) `row.batch != 0 && g.clusters == 0`: Standard KHR triangle BLAS (`uint32` indices + `RayAttribute`).
//   3) `row.batch != 0 && g.clusters > 0`: Unified `.ndag` Deformed MegaGeometry (skinned actors &
//      wind foliage): `g.indices` -> `DeformedClusterMeta*`, `g.positions` -> 32 B `DeformedVertex*`,
//      reading triangles & UVs directly from resident `.ndag` pages with zero attribute duplication!
import core.virtual_texture;

struct RayGeometry {
    uint64_t indices, positions, topology;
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
struct DeformedClusterMeta {
    uint64_t page_bda;
    uint packed_cluster;
    uint vert_base;
};
struct DeformedVertex {
    float3 pos;
    uint oct_normal;
    float3 prev_delta;
    uint _pad0;
};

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
        uint64_t page_bda = geomPageBda(cam, cluster);
        if (page_bda == 0ull) return false;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        uint local_c = geomPageLocalCluster(cluster);
        if (local_c >= hdr.cluster_count) return false;
        GpuMeshlet m = ((GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off)))[local_c];
        if (primitive >= meshletTriangleCount(m)) return false;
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
    if (g.clusters > 0u) {
        // Mode 3: Unified `.ndag` Deformed MegaGeometry (skinned characters & wind foliage).
        if (cluster >= g.clusters) return false;
        DeformedClusterMeta cm = ((DeformedClusterMeta*)g.indices)[cluster];
        if (cm.page_bda == 0ull) return false;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)cm.page_bda;
        uint local_c = geomPageLocalCluster(cm.packed_cluster);
        if (local_c >= hdr.cluster_count) return false;
        GpuMeshlet m = ((GpuMeshlet*)(cm.page_bda + uint64_t(hdr.meshlets_off)))[local_c];
        if (primitive >= meshletTriangleCount(m)) return false;
        markGeomPageUsed(cam, cm.packed_cluster);
        uint packed_tri = ((uint*)(cm.page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + primitive];
        uint vc = meshletVertexCount(m);
        uint vbase = meshletVertexOffset(m);
        VertexData* bind_verts = (VertexData*)(cm.page_bda + uint64_t(hdr.vertices_off));
        DeformedVertex* def_verts = (DeformedVertex*)g.positions;
        hasDeformation = true;
        [unroll] for (uint i = 0u; i < 3u; ++i) {
            uint li = (packed_tri >> (i * 8u)) & 0xFFu;
            if (li >= vc || cm.vert_base + li >= g.vertices) return false;
            DeformedVertex dv = def_verts[cm.vert_base + li];
            pos[i] = dv.pos;
            normalOct[i] = dv.oct_normal;
            uv[i] = bind_verts[vbase + li].uv;
            deformation[i] = dv.prev_delta;
        }
        return true;
    }

    // Mode 2: Standard KHR triangle BLAS (`uint32` indices, `RayAttribute*` at `g.topology`).
    uint3 vertices = 0;
    uint* idx32 = (uint*)g.indices;
    [unroll] for (uint i = 0; i < 3; ++i) {
        uint v = idx32[primitive * 3u + i];
        if (v >= g.vertices) return false;
        vertices[i] = v;
    }

    RayAttribute* attr = (RayAttribute*)g.topology;
    [unroll] for (uint i = 0; i < 3; ++i) {
        uint v = vertices[i];
        pos[i] = ((float3*)g.positions)[v];
        uv[i] = attr[v].uv;
        normalOct[i] = attr[v].normal;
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

// Lightweight position + UV only fetch for `coveredHit()` inside `while (q.Proceed())`:
// skips unused `oct_normal` and `prev_delta` loads across all 3 geometry modes.
bool fetchRayTrianglePosUv(
    GpuCamera cam,
    uint64_t table,
    uint instance,
    uint cluster,
    uint primitive,
    out RayBinding row,
    out float3 pos[3],
    out float2 uv[3]
) {
    row = (RayBinding)0;
    [unroll] for (uint k = 0; k < 3; ++k) {
        pos[k] = 0;
        uv[k] = 0;
    }
    if (table == 0 || instance >= *(uint*)table) return false;
    row = ((RayBinding*)table)[instance + 1];

    if (row.batch == 0ull) {
        if (cluster == PHYS_PAGE_INVALID) return false;
        uint64_t page_bda = geomPageBda(cam, cluster);
        if (page_bda == 0ull) return false;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)page_bda;
        uint local_c = geomPageLocalCluster(cluster);
        if (local_c >= hdr.cluster_count) return false;
        GpuMeshlet m = ((GpuMeshlet*)(page_bda + uint64_t(hdr.meshlets_off)))[local_c];
        if (primitive >= meshletTriangleCount(m)) return false;
        markGeomPageUsed(cam, cluster);
        uint packed_tri = ((uint*)(page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + primitive];
        uint vc = meshletVertexCount(m);
        uint vbase = meshletVertexOffset(m);
        VertexData* verts = (VertexData*)(page_bda + uint64_t(hdr.vertices_off));
        [unroll] for (uint i = 0; i < 3; ++i) {
            uint li = (packed_tri >> (i * 8u)) & 0xFFu;
            if (li >= vc) return false;
            VertexData* gv = &verts[vbase + li];
            pos[i] = gv->pos;
            uv[i] = gv->uv;
        }
        return true;
    }

    RayGeometry g = *(RayGeometry*)row.batch;
    if (g.clusters > 0u) {
        if (cluster >= g.clusters) return false;
        DeformedClusterMeta cm = ((DeformedClusterMeta*)g.indices)[cluster];
        if (cm.page_bda == 0ull) return false;
        GpuGeomPageHeader hdr = *(GpuGeomPageHeader*)cm.page_bda;
        uint local_c = geomPageLocalCluster(cm.packed_cluster);
        if (local_c >= hdr.cluster_count) return false;
        GpuMeshlet m = ((GpuMeshlet*)(cm.page_bda + uint64_t(hdr.meshlets_off)))[local_c];
        if (primitive >= meshletTriangleCount(m)) return false;
        markGeomPageUsed(cam, cm.packed_cluster);
        uint packed_tri = ((uint*)(cm.page_bda + uint64_t(hdr.triangles_off)))[meshletTriangleOffset(m) + primitive];
        uint vc = meshletVertexCount(m);
        uint vbase = meshletVertexOffset(m);
        VertexData* bind_verts = (VertexData*)(cm.page_bda + uint64_t(hdr.vertices_off));
        DeformedVertex* def_verts = (DeformedVertex*)g.positions;
        [unroll] for (uint i = 0u; i < 3u; ++i) {
            uint li = (packed_tri >> (i * 8u)) & 0xFFu;
            if (li >= vc || cm.vert_base + li >= g.vertices) return false;
            pos[i] = def_verts[cm.vert_base + li].pos;
            uv[i] = bind_verts[vbase + li].uv;
        }
        return true;
    }

    uint* idx32 = (uint*)g.indices;
    RayAttribute* attr = (RayAttribute*)g.topology;
    [unroll] for (uint i = 0; i < 3; ++i) {
        uint v = idx32[primitive * 3u + i];
        if (v >= g.vertices) return false;
        pos[i] = ((float3*)g.positions)[v];
        uv[i] = attr[v].uv;
    }
    return true;
}

bool coveredHit(GpuCamera cam,uint64_t table,uint instance,uint cluster,uint primitive,
                float2 bary,float3x4 model,float3 dir,float diameter) {
    RayBinding row;
    float3 pos[3];
    float2 vuv[3];
    if(!fetchRayTrianglePosUv(cam,table,instance,cluster,primitive,row,pos,vuv)) return false;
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
    uint64_t vt_table_bda = ((GpuVisFrameDesc*)cam.vis_frame_bda)->vt_table_bda;
    return coverage(cam,vt_table_bda,mat,uv,tx,ty)>=mat.pbr_params.z;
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
    float cone = pixelCone(cam);
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH | RAY_FLAG_SKIP_PROCEDURAL_PRIMITIVES> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SHADOW,ray);
    while(q.Proceed()){
        if(coveredHit(cam,table,q.CandidateInstanceID(),uint(q.CandidateClusterID()),
            q.CandidatePrimitiveIndex(),q.CandidateTriangleBarycentrics(),
            q.CandidateObjectToWorld3x4(),dir,q.CandidateTriangleRayT()*cone)) {
            q.CommitNonOpaqueTriangleHit();
            return true;
        }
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
