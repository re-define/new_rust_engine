// Only alpha-tested instances request candidate intersections. Opaque
// triangles still commit directly in hardware.
import virtual_texture;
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

uint rayIndex(uint64_t base, uint index) {
    return (((uint*)base)[index >> 2] >> ((index & 3u)*8)) & 255u;
}


bool triangleData(uint64_t table, uint instance, uint cluster, uint primitive,
                  out RayBinding row, out RayGeometry g, out uint3 vertices) {
    row=(RayBinding)0;
    g=(RayGeometry)0;
    vertices=0;
    if (table==0 || instance>=*(uint*)table) return false;
    row=((RayBinding*)table)[instance+1];
    g=*(RayGeometry*)row.batch;
    if (cluster>=g.clusters) return false;
    uint4 range=((uint4*)(row.batch+32))[cluster];
    if (primitive>=range.z) return false;
    [unroll] for(uint i=0;i<3;i++) {
        uint v=rayIndex(g.indices,range.x+primitive*3+i);
        if (v>=range.w || v+range.y>=g.vertices) return false;
        vertices[i]=v+range.y;
    }
    return true;
}

bool coveredHit(GpuCamera cam,uint64_t table,uint instance,uint cluster,uint primitive,float2 bary) {
    RayBinding row;
    RayGeometry g;
    uint3 v;
    if(!triangleData(table,instance,cluster,primitive,row,g,v))return false;
    GpuMaterial mat=((GpuMaterial*)cam.cull_materials_bda)[row.material];
    RayAttribute* attr=(RayAttribute*)(row.batch+32+g.clusters*16);
    float2 uv=attr[v.x].uv*(1-bary.x-bary.y)+attr[v.y].uv*bary.x+attr[v.z].uv*bary.y;
    GpuVisFrameDesc vf=*(GpuVisFrameDesc*)cam.vis_frame_bda;
    return coverage(cam,vf.vt_table_bda,mat,uv)>=mat.pbr_params.z;
}
bool shadowRay(GpuCamera cam,uint64_t tlas,uint64_t table,float3 origin,float3 dir,float distance,float tMin=0.003) {
    if(table==0) return occluded(tlas,origin,dir,distance,tMin);
    RayDesc ray={origin,tMin,dir,max(tMin,distance)};
    RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH> q;
    q.TraceRayInline(rayScene(tlas),0,RAY_SHADOW,ray);
    while(q.Proceed()){
        if(coveredHit(cam,table,q.CandidateInstanceID(),uint(q.CandidateClusterID()),
            q.CandidatePrimitiveIndex(),q.CandidateTriangleBarycentrics())) q.CommitNonOpaqueTriangleHit();
    }
    return q.CommittedStatus()==COMMITTED_TRIANGLE_HIT;
}
