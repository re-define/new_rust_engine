void pageScoreContracts(uint* r) {
    float score = visiblePageScore(0.25, 1.0, 64.0);
    r[0] = score == 32.0 && visiblePageScore(1.0, 1.0, 64.0) > score;
    // Same projected error, different depths. Prefer the closer fallback.
    r[1] = visiblePageScore(1.0, 1.0, 16.0) < score;
    // An inflated parent error cannot outrank its own projected diameter.
    r[2] = visiblePageScore(1e30, 0.125, 64.0) == score &&
           visiblePageScore(1e30, 0.0, 64.0) == 0.0 &&
           visiblePageScore(0.0, 1.0, 64.0) == 0.0;
}

// Reuse the depth fixture after its final read. Cross the old 19-bit limit,
// both occupancy words, a nonzero batch base and the last cell of a dense pair.
void brickVisibilityContracts(uint* r, uint64_t scratch) {
    GpuVoxelBrick* bricks = (GpuVoxelBrick*)scratch;
    GpuMeshlet m = (GpuMeshlet)0;
    m.vertex_off_and_cnt = 16u << 16u;
    m.tri_off_and_cnt = 128u << 16u;
    for (uint i = 0; i < 16; ++i) {
        bricks[i].cell_offset = 23u + i*8u;
        bricks[i].rev_occ_hi = 0xf0000000u;
        bricks[i].rev_occ_lo = 0x0000000fu;
    }
    uint b = 8u;
    uint hw = packVisBrick(1u, 0u, 1u << 19u, 63u);
    uint cell = locateBrickCell(bricks, m, hw, b);
    uint sw = packVisBrick(1u, 1u, (1u << 22u)-1u, 63u);
    uint sb = 15u;
    r[0] = hardwareBrickSpan(m) == 8u && brickJobSlot(hw) == (1u << 19u) &&
        brickJobSlot(sw) == (1u << 22u)-1u && (hw >> 28u) == 6u && (sw >> 28u) == 7u &&
        b == 15u && cell == 150u && locateBrickCell(bricks, m, sw, sb) == cell && sb == b;
    m.tri_off_and_cnt = 192u << 16u;
    bricks[0].cell_offset = 23u;
    bricks[1].cell_offset = 87u;
    uint last = packVisBrick(0u, 0u, DAG_BRICK_LIMIT-1u, 127u);
    b = 0u;
    cell = locateBrickCell(bricks, m, last, b);
    r[1] = hardwareBrickSpan(m) == 2u && last == 0x4fffffffu &&
        brickJobSlot(last) == DAG_BRICK_LIMIT-1u && b == 1u && cell == 150u &&
        occupiedRank(0xffffffffu, 0xffffffffu, 63u) == 63u;
}

// A reverse-Z camera aimed at a foreground edge on a 16 by 8 grid.
// The trace starts in pixel (1,4) at z=2 m, then moves right, 4 px/m.
void depthContracts(uint* r,uint64_t scratch) {
    uint64_t visibility=scratch+256;
    uint64_t nearest=scratch+1280;
    GpuCamera cam=(GpuCamera)0;
    cam.screen_and_counts.xy=uint2(16,8);
    cam.view_proj=float4x4(1,0,0,0, 0,1,0,0, 0,0,0,.1, 0,0,1,0);
    cam.vis_frame_bda=scratch;
    (*(GpuVisFrameDesc*)scratch).nearest_depth_bda=nearest;
    float3 p=float3(-1.625,.25,2),dir=float3(1,0,0);
    bool mask=true;
    [loop]for(uint i=0;i<64;i++)mask=mask && tileMorton(decodeMorton2D(i))==i;
    uint flags=(200u<<2)|0x12340002u;
    float3x3 basis=float3x3(1,0,0,0,1,0,0,0,1);
    float3 bladeExtent=float3(.01,.3,.01);
    bool center=projectCluster(cam,float4(p,.01),false,basis,bladeExtent).touchesSample;
    bool miss=projectCluster(cam,float4(-1.5,.25,2,.01),false,basis,bladeExtent).touchesSample;
    bool edge=projectCluster(cam,float4(0,0,2,.25),false,basis,bladeExtent).touchesSample;
    bool nearPlane=projectCluster(cam,float4(0,0,.105,.01),false,basis,bladeExtent).touchesSample;
    float4 blade=float4(-1.5,.25,2,.31);
    bool box=projectCluster(cam,blade,true,basis,bladeExtent).touchesSample;
    bool skinned=projectCluster(cam,blade,false,basis,bladeExtent).touchesSample;
    r[0]=mask && center && !miss && edge && nearPlane && !box && skinned &&
        sizeof(GpuVisFrameDesc)==200 &&
        fitsMicroTriangleBudget(flags,24.,28.,false,false) &&
        !fitsMicroTriangleBudget(flags,24.,28.,false,true) &&
        !fitsMicroTriangleBudget(flags,24.,28.,true,false) &&
        !fitsMicroTriangleBudget(flags,8.,0.,false,false) &&
        !fitsMicroTriangleBudget(flags,24.,16.,false,false);
    r[1]=shadingBin(shadingClass(5,true))==5 && shadowCaster(shadingClass(5,true)) &&
        shadingBin(shadingClass(MATERIAL_PBR_EXTENDED,true))==MATERIAL_PBR_EXTENDED &&
        shadowCaster(shadingClass(MATERIAL_PBR_EXTENDED,true)) && !shadowCaster(shadingClass(5,false)) && !shadowCaster(15);
    r[2]=abs(screenRayDistance(0.5,2.,4.,3.)-1.)<1.e-5 &&
         abs(screenRayDistance(0.5,4.,2.,3.)-2.)<1.e-5;
    r[3]=all(depthLevelSize(uint2(17,9),1)==uint2(9,5)) && all(depthLevelSize(uint2(17,9),4)==uint2(2,1));
    [loop]for(uint i=0;i<128;i++)((uint64_t*)visibility)[i]=uint64_t(asuint(i%16>=8?0.0501:0.))<<32;
    uint base=0;
    [loop]for(uint level=1;level<=4;level++) {
        uint2 size=depthLevelSize(uint2(16,8),level);
        [loop]for(uint j=0;j<size.x*size.y;j++)((float*)nearest)[base+j]=j%size.x>=(8u>>level)?0.0501:0.;
        base+=size.x*size.y;
    }
    ScreenSegment a=traceVisibleDepth<false,4>(cam,visibility,p,dir,3.125,.02);
    r[4]=a.hit && !a.complete && all(a.pixel==uint2(8,4)) && abs(a.distance-1.625)<0.003;
    ScreenSegment b=traceVisibleDepth<true,0>(cam,visibility,p,dir,1.,.005);
    r[5]=!b.hit && b.complete && b.freeDistance==1.;
    ScreenSegment c=traceVisibleDepth<true,0>(cam,visibility,p,-dir,2.,.005);
    bool leftExit=!c.hit && !c.complete && c.freeDistance<=0.3751;
    ScreenSegment d=traceVisibleDepth<false,4>(cam,visibility,p,dir,3.125,.001);
    r[7]=!d.hit && !d.complete;
    // Beyond pixel 9 the near layer opens up. A thickness probe should
    // now reject the edge and let hardware test the ray.
    [loop]for(uint k=0;k<32;k++)if(k%8>4)((float*)nearest)[k]=0;
    ScreenSegment thin=traceVisibleDepth<false,4>(cam,visibility,p,dir,3.125,.02);
    r[8]=!thin.hit && !thin.complete;
    ScreenSegment shortRay=traceVisibleDepth<true,0>(cam,visibility,p,dir,.05,.005);
    r[9]=!shortRay.hit && !shortRay.complete;
    ScreenSegment away=traceVisibleDepth<false,4>(cam,visibility,-p,dir,1.,.02);
    r[10]=!away.hit && !away.complete;
    ScreenSegment direct=traceVisibleDepth<true,0>(cam,visibility,p,dir,3.125,.005);
    r[11]=direct.hit && direct.pixel.x>=8 && direct.freeDistance<=direct.distance;

    // At z=2 the right frustum edge is x=2. The padded last cell is
    // wider than the 13-pixel viewport. No continuation may skip that edge.
    cam.screen_and_counts.x=13;
    [loop]for(uint i=0;i<104;i++)((uint64_t*)visibility)[i]=0;
    [loop]for(uint i=0;i<base;i++)((float*)nearest)[i]=0;
    ScreenSegment padded=traceVisibleDepth<true,0>(cam,visibility,p,dir,4.,.005);
    r[6]=leftExit && !padded.hit && !padded.complete && padded.freeDistance>0 && padded.freeDistance<=3.6251;
}
