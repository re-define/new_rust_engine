#ifndef RAY_MOTION_INCLUDED
#define RAY_MOTION_INCLUDED

// Both transforms share the current camera origin. The header and binding
// rows are 16 bytes each. Static pages beyond the sparse prefix cost no loads
// from the optional index or delta arrays.
uint64_t rayMotionRows(uint64_t table,uint instance) {
    uint2 counts=*(uint2*)table;
    if(instance>=counts.y || instance>=counts.x)return 0;
    uint64_t indices=table+uint64_t(counts.x+1)*16;
    uint slot=((uint*)indices)[instance];
    if(slot==0)return 0;
    return indices+uint64_t(counts.y)*4+uint64_t(slot-1)*48;
}

// Previous minus current at the same barycentric point. Transport the
// deformation by the current basis, then apply the transform difference
// at the PREVIOUS local position. This includes the rotation cross term.
float3 rayDisplacement(uint64_t rows,float3x3 basis,float3 local,float3 deformation) {
    float3 delta=mul(basis,deformation);
    if(rows!=0) {
        float4* m=(float4*)rows;
        float4 p=float4(local+deformation,1);
        delta+=float3(dot(m[0],p),dot(m[1],p),dot(m[2],p));
    }
    return delta;
}

#endif
