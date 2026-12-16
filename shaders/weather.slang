// GPU atmosphere frame and all ray positions are camera-relative in metres.
// The sky marcher converts its kilometre coordinates at this boundary.
GpuAtmosphereParams weather(GpuCamera cam) {
    return *(GpuAtmosphereParams*)cam.atmosphere;
}

float3 celestialSource(GpuCamera cam) {
    uint key=weather(cam).key_light;
    if(key>=cam.screen_and_counts.z) return 0;
    GpuLight l=((GpuLight*)cam.primaryLights)[key];
    return max(0.0,l.color_and_power.rgb*l.color_and_power.w);
}

// Clip a segment against the horizontal layer. A horizontal ray inside
// the slab is finite. A ray starting above the layer can look down at it.
float2 cloudInterval(float height,float slope,float limit,float2 slab) {
    if(slab.y<=0 || limit<=0) return 0;
    if(abs(slope)<1e-6)
        return float2(0,(height>=slab.x && height<slab.x+slab.y)?limit:0);
    float a=(slab.x-height)/slope;
    float b=(slab.x+slab.y-height)/slope;
    return clamp(float2(min(a,b),max(a,b)),0,limit);
}

// Integrate four vertical slices of one periodic field. Use the same
// quadrature on eye, emitter and receiver rays, including partial paths.
float cloudDepth(GpuCamera cam,float3 start,float3 dir,float limit,out float center) {
    GpuAtmosphereParams a=weather(cam);
    float4 layer=a.cloud_layer;
    center=0;
    if(layer.z<=0 || layer.w<=0) return 0;
    float h=cam.camera_world_pos.y+start.y;
    float2 range=cloudInterval(h,dir.y,min(limit,40000.),layer.xy);
    float lengthM=range.y-range.x;
    if(lengthM<=0) return 0;
    center=(range.x+range.y)*0.5;
    float stepM=lengthM*0.25;
    float sum=0;
    [unroll] for(int i=0;i<4;i++) {
        float t=range.x+(float(i)+0.5)*stepM;
        float2 uv=a.cloud_origin+(start.xz+dir.xz*t)/a.cloud_wind.z;
        float4 column=gTextures[a.cloud_slot].SampleLevel(gSamplers[0],uv,0);
        float height=clamp(((h-layer.x)+t*dir.y)/layer.y*4-0.5,0,3);
        float4 weights=saturate(1-abs(float4(0,1,2,3)-height));
        sum+=dot(column,weights);
    }
    // Suppress unstable sub-texel distant bands at the horizon.
    float fade=1-smoothstep(13000.0,38000.0,center);
    return min(40.0,sum*layer.w*stepM/layer.y)*fade;
}

float cloudVisibility(GpuCamera cam,float3 start,float3 dir) {
    float unused;
    return exp(-cloudDepth(cam,start,dir,40000.,unused));
}

float heightExtinction(GpuAtmosphereParams a,float h) {
    return max(0.0,a.fog_height_params.x)*exp(-max(h-a.fog_extent.x,0.0)*a.fog_extent.y)
         + max(0.0,a.fog_height_params.y)*exp(-max(h-a.fog_height_params.z,0.0)*max(a.fog_height_params.w,0.0));
}

// Analytic integral through the flat and exponential parts of a layer.
float verticalDepth(float base,float decay,float density,float height,float slope,float extent) {
    float up=max(slope,0.00001);
    float scale=max(0.0,decay)*up;
    float flat=min(extent,max(base-height,0.0)/up);
    float d=extent-flat;
    float path=flat+(scale*d<0.0001 ? d : (1-exp(-scale*d))/scale);
    return max(density,0.0)*exp(-max(height-base,0.0)*max(0.0,decay))*path;
}
float keyFogVisibility(GpuAtmosphereParams a,float altitude,float slope) {
    if(a.mist_density_and_globals.z<=0.5) return 1;
    float4 fog=a.fog_height_params;
    float4 ext=a.fog_extent;
    float d=min(VF_Z_FAR,ext.z);
    float tau=verticalDepth(ext.x,ext.y,fog.x,altitude,slope,d)
        +verticalDepth(fog.z,fog.w,fog.y,altitude,slope,d);
    return exp(-tau);
}

float3 keyIlluminance(GpuCamera cam,float3 p) {
    float3 dir=cam.shadow_direction_radius.xyz;
    float3 incident=((float4*)cam.skySh)[9].rgb;
    if(!any(incident>0)) return 0;
    return incident*cloudVisibility(cam,p,dir)*keyFogVisibility(weather(cam),cam.camera_world_pos.y+p.y,dir.y);
}

float localBeamVisibility(GpuCamera cam,float3 p,float3 toLight) {
    GpuAtmosphereParams a=weather(cam);
    if(a.mist_density_and_globals.z<=0.5) return 1;
    float h=cam.camera_world_pos.y+p.y+0.5*toLight.y;
    return exp(-min(a.fog_extent.z,length(toLight))*heightExtinction(a,h));
}

// Helper: sample SkyView LUT for any world direction
float2 skyCoords(float3 dir) {
    float3 d = normalize(dir);
    float az = atan2(d.z, d.x);
    if (az < 0.0) az += 6.283185307;
    float u = az / 6.283185307;
    float elev = asin(clamp(d.y, -1.0, 1.0));
    float e_norm = elev / 1.5707963;
    float v = (e_norm < 0.0)
        ? 0.5 - 0.5 * sqrt(saturate(-e_norm))
        : 0.5 + 0.5 * sqrt(saturate(e_norm));
    return float2(u,clamp(v,0.005,0.995));
}

float3 sampleSkyViewDir(uint slot,float3 dir) {
    // Azimuth wraps, elevation is clamped to the last texel centre.
    return gTextures[slot].SampleLevel(gSamplers[0],skyCoords(dir),0).rgb;
}

// Normalize the projected emitter area after widening a subpixel disk.
float diskResponse(float distanceFromAxis,float tangentRadius,float pixelAngle) {
    if(tangentRadius<=0) return 0;
    float filter=max(0.00001,0.5*pixelAngle);
    float sinRadius=tangentRadius*rsqrt(1+tangentRadius*tangentRadius);
    float radius=max(sinRadius,filter);
    float mask=1-smoothstep(radius-filter,radius+filter,distanceFromAxis);
    return mask/(3.14159265*(radius*radius+0.2*filter*filter));
}
