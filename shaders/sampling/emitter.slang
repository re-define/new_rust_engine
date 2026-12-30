#ifndef SAMPLING_EMITTER_INCLUDED
#define SAMPLING_EMITTER_INCLUDED
#include "sampling/sequence.slang"

// Expand one blue-noise rank into a 2x2 emitter sample block. The first
// pair is antithetic. The second pair occupies the other two quadrants.
// Every 1/2/4 sample prefix still has a uniform marginal distribution.
float2 emitterStratum(uint2 rank,uint slot) {
    if((slot&2u)!=0)rank^=uint2(128,64);
    if((slot&1u)!=0)rank^=255u;
    return (float2(rank)+0.5)/256.0;
}

// Return the vector to a point on the emitter in receiver space. The
// length is the end of the visibility interval, including for a near sphere.
float3 sampleSphereVector(float3 center,float radius,float2 u) {
    float d2=dot(center,center);
    if(radius<=0)return center;
    if(d2<=radius*radius) {
        float z=1-2*u.y;
        float r=sqrt(saturate(1-z*z));
        float phi=u.x*6.283185307;
        return center+radius*float3(r*cos(phi),r*sin(phi),z);
    }
    float d=sqrt(d2);
    float3 axis=center/d;
    float2 disk=concentricDisk(u);
    float2 lateral=disk*(radius/d);
    float cosine=sqrt(saturate(1-dot(lateral,lateral)));
    float3 dir=mul(float3(lateral,cosine),buildTangentBasis(axis));
    float near=d*cosine-radius*sqrt(saturate(1-dot(disk,disk)));
    return dir*max(0,near);
}

// Solid-angle integral of a rectangle projected onto the unit sphere.
// A near-degenerate solid angle uses the corresponding planar measure.
struct SphericalRectangle {
    float2 lower,upper;
    float height,start,area;
    float2 edge;
};
SphericalRectangle angularBounds(float2 center,float2 halfExtent,float height) {
    SphericalRectangle b;
    b.lower=center-halfExtent;
    b.upper=center+halfExtent;
    b.height=max(abs(height),1.e-6);
    float4 v=float4(b.lower,b.upper);
    v*=rsqrt(v*v+b.height*b.height);
    b.edge=float2(-v.y,v.w);
    float2 start=asin(clamp(v.x*b.edge,-1.,1.));
    float2 end=asin(clamp(v.z*b.edge,-1.,1.));
    b.start=start.x+start.y;
    b.area=max(0.,end.x+end.y-b.start);
    return b;
}
float2 sampleRectangle(SphericalRectangle b,float2 u) {
    if(b.area<1.e-3)return lerp(b.lower,b.upper,u);
    float angle=b.start+u.x*b.area;
    float a=sin(angle);
    float c=b.edge.x*cos(angle)+b.edge.y;
    // Algebraically invert the marginal CDF without dividing by sin(angle).
    // `c = edge.x * cos(angle) + edge.y` is analytically positive everywhere; omit `sign(c)`
    // so fp32 cancellation near `angle = +-pi` never collapses `t` to `0`.
    float t=a*rsqrt(max(c*c+b.edge.x*b.edge.x*a*a,1.e-20));
    float x=clamp(b.height*t*rsqrt(max(1.e-12,1-t*t)),b.lower.x,b.upper.x);
    float d2=x*x+b.height*b.height;
    float2 ends=float2(b.lower.y,b.upper.y);
    float2 bounds=ends*rsqrt(ends*ends+d2);
    float h=lerp(bounds.x,bounds.y,u.y);
    float y=h*sqrt(d2/max(1.-h*h,1.e-12));
    return float2(x,clamp(y,b.lower.y,b.upper.y));
}

float3 capsuleVector(float3 center,float3 axis,float radius,float halfLength,float2 u) {
    radius=max(radius,1.e-4);
    float h=dot(axis,center);
    float3 perpendicular=center-axis*h;
    float d2=dot(perpendicular,perpendicular);
    if(d2<=radius*radius) {
        return sampleSphereVector(center-axis*clamp(h,-halfLength,halfLength),radius,u);
    }
    // Bound the cylinder by its tangents and extend both ends to include
    // the spherical caps. A nearly axial view can use a tighter cone.
    float d=sqrt(d2);
    float2 ends=h+float2(-halfLength,halfLength);
    float2 lengthSq=ends*ends+d2;
    float2 extension=radius*lengthSq/max(1.e-9,d*sqrt(max(0,lengthSq-radius*radius))
                                          +float2(1,-1)*ends*radius);
    ends+=extension*float2(-1,1);
    float width=radius*rsqrt(max(1.e-12,1.-radius*radius/d2));
    SphericalRectangle bounds=angularBounds(float2(0,(ends.y+ends.x)*0.5),
                                           float2(width,(ends.y-ends.x)*0.5),d);
    float3 lower=normalize(perpendicular+axis*ends.x);
    float3 upper=normalize(perpendicular+axis*ends.y);
    float sin2=saturate(0.5-0.5*dot(lower,upper));
    float coneArea=6.283185307*sin2/(1+sqrt(1-sin2));
    float3 dir;
    if(coneArea<bounds.area) {
        float3 pole=normalize(lower+upper);
        float cosine=1-u.x*coneArea/6.283185307;
        float phi=6.283185307*u.y;
        float2 xy=float2(cos(phi),sin(phi))*sqrt(saturate(1-cosine*cosine));
        dir=mul(float3(xy,cosine),buildTangentBasis(pole));
    } else {
        float2 xy=sampleRectangle(bounds,u);
        float3 tangent=cross(perpendicular/d,axis);
        dir=normalize(perpendicular+xy.x*tangent+xy.y*axis);
    }
    float b=dot(dir,axis);
    float t=clamp((dot(center,dir)*b-h)/max(1.e-8,1-b*b),-halfLength,halfLength);
    float3 closest=center+axis*t;
    float along=max(dot(closest,dir),0.0);
    float3 off=cross(closest,dir);
    float off2=dot(off,off);
    if(off2<=radius*radius) {
        // Exact near-surface intersection distance along `dir` (matches `sampleSphereVector`).
        float hit_t=max(0.0,along-sqrt(max(0.0,radius*radius-off2)));
        return dir*hit_t;
    }
    // Project bounding-corner misses onto the capsule silhouette so shadow rays never
    // receive `float3(0)` (which downstream visibility treats as unoccluded!).
    float3 radial=dir*along-closest;
    return closest+radial*(radius*rsqrt(max(off2,1e-12)));
}

float3 sampleNonTubeEmitter(GpuLight light,float3 p,float2 u,out float radius) {
    uint kind=uint(light.dir_and_type.w+0.5);
    float3 center=light.pos_and_range.xyz-p;
    float3 axis=light.dir_and_type.xyz;
    radius=max(light.shape_params.x,0);
    if(kind==3u || kind==4u) {
        float3x3 basis=buildTangentBasis(axis);
        if(kind==4u) {
            float2 disk=radius*concentricDisk(u);
            return center+disk.x*basis[0]+disk.y*basis[1];
        }
        float3 local=mul(basis,center);
        float2 halfSize=0.5*max(0,light.shape_params.xy);
        radius=length(halfSize);
        float2 xy=sampleRectangle(angularBounds(local.xy,halfSize,local.z),u);
        return mul(float3(xy,local.z),basis);
    }
    return sampleSphereVector(center,radius,u);
}

float3 sampleEmitter(GpuLight light,float3 p,float2 u,out float radius) {
    uint kind=uint(light.dir_and_type.w+0.5);
    if(kind==5u && light.shape_params.y>0) {
        float3 center=light.pos_and_range.xyz-p;
        float3 axis=light.dir_and_type.xyz;
        radius=max(light.shape_params.x,0);
        return capsuleVector(center,axis,radius,0.5*light.shape_params.y,u);
    }
    return sampleNonTubeEmitter(light,p,u,radius);
}
#endif
