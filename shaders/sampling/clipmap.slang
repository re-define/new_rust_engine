#ifndef PROBE_CLIPMAP_INCLUDED
#define PROBE_CLIPMAP_INCLUDED

// Integer world addresses, camera-relative float samples. Both volumes
// have an integral number of base cells in 25 m (24 or 16). This split
// keeps the float part within a few anchors even in a very large world.
struct ProbeClipmap {
    uint side,levels,cellsPer25m;
    float step(uint level) { return 25.0*float(1u<<level)/float(cellsPer25m); }
    int3 anchor(GpuCamera cam) { return (cam.cacheAnchor/25)*int(cellsPer25m*4u); }
    float3 relativeEye(GpuCamera cam) {
        int3 local=cam.cacheAnchor-(cam.cacheAnchor/25)*25;
        return float3(local)*4.0+cam.cacheFraction;
    }
    int3 origin(GpuCamera cam,uint level) {
        int3 center=anchor(cam)+int3(floor(relativeEye(cam)*(float(cellsPer25m)/25.0)));
        return (center>>level)-int(side/2);
    }
    float3 location(GpuCamera cam,int3 cell,uint level) {
        int3 relative=(cell<<level)-anchor(cam);
        return float3(relative)*step(0)+0.5*step(level)-relativeEye(cam);
    }
    uint3 wrap(int3 v) {
        // Avoid abs(INT_MIN) and signed negative-remainder differences.
        uint3 m=(asuint(v)^asuint(v>>31))%side;
        return select(v<0,side-1u-m,m);
    }
    uint index(int3 cell,uint level) {
        uint3 v=wrap(cell);
        return v.x+side*(v.y+side*(v.z+side*level));
    }
    int3 coord(GpuCamera cam,uint slot) {
        int3 lower=origin(cam,slot/(side*side*side));
        uint3 ring=uint3(slot,slot/side,slot/(side*side))%side;
        return lower+int3((ring+side-wrap(lower))%side);
    }
};
struct RcRegion {
    int3 cell;
    uint level;
    float3 fraction;
};
int3 rcCorner(uint i) {return int3(i,i>>1,i>>2)&1;}
float probeTrilinear(float3 fraction,int3 corner) {
    float3 w=1-abs(float3(corner)-fraction);
    return w.x*w.y*w.z;
}
bool probeRegion(ProbeClipmap volume,GpuCamera cam,float3 p,float dither,out RcRegion region) {
    region=(RcRegion)0;
    [loop]for(uint level=0;level<volume.levels;level++) {
        int3 first=volume.origin(cam,level);
        float3 local=(p-volume.location(cam,first,level))/volume.step(level);
        // Half a cell at both ends belongs to the interpolation footprint.
        float3 edge=min(local,float(volume.side-1)-local);
        if(min(edge.x,min(edge.y,edge.z))>dither) {
            region.cell=first+int3(floor(local));
            region.level=level;
            region.fraction=frac(local);
            return true;
        }
    }
    return false;
}
#endif
