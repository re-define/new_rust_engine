// Real Unified Compressed Streaming Virtual Texture (SVT) & Direct Bindless Subsystem.
// Matches `GpuVtDescriptor` & `SvtPhysicalPool` in `crates/engine-render-core/src/virtual_texture.rs`.
//
// - Small textures (`<= 128×128`) & discrete LUTs use direct bindless `GpuImage` (`gSamplers[0]`).
// - Large textures (`> 128px`) sample format-separated compressed `BC7_SRGB` / `BC5_UNORM` / `BC7_UNORM`
//   2D Physical Tile Atlases (`136×136` = `128² + 4px` seamless wrap border) via a collision-free
//   mip-pyramid Page Table (`cam.svt_page_table_bda`, guaranteed 1-load ancestor fallback to locked Root Tile)
//   with a continuous mip transition, border-clamped 8× hardware anisotropy (`gSamplers[2]`),
//   and bounded, nonzero page requests for each texture slot.
import common;
import material_ops;

static const uint VT_FLAG_SRGB       = 1u << 0;
static const uint VT_FLAG_NORMAL_MAP = 1u << 1;
static const uint VT_FLAG_UV_LUT     = 1u << 2;
static const uint VT_FLAG_RESIDENT   = 1u << 3;
static const uint VT_FLAG_HW_SRGB    = 1u << 4;
static const uint VT_FLAG_BC5        = 1u << 5;
static const uint VT_FLAG_TILED_SVT  = 1u << 6;

static const float SVT_TILE_INNER_F  = 128.0;
static const float SVT_TILE_BORDER_F = 4.0;
static const float SVT_TILE_STRIDE_F = 136.0;

struct GpuVtDescriptor {
    uint physical_slot;
    uint width;
    uint height;
    uint mip_levels;
    uint vt_page_base;
    uint cutoff;
    uint pad;
    uint flags; // bits 0..7: VT_FLAG_*, bits 8..15: atlas_tiles_per_row, bits 16..27: vt_id
    uint4 response0, response1; // 16 per-mip UNORM16 variances or calibrated mask centers
};

uint vtTilesDim(uint dim, uint m) {
    uint md = max(dim >> m, 1u);
    return max((md + 127u) >> 7u, 1u);
}

uint vtMipTableOffset(uint w, uint h, uint target_mip) {
    uint off = 0u;
    for (uint m = 0u; m < target_mip; ++m) {
        off += vtTilesDim(w, m) * vtTilesDim(h, m);
    }
    return off;
}

float3 vtDecodeColor(GpuVtDescriptor d, float3 c) {
    // Hardware `BC7_SRGB_BLOCK` already decodes sRGB -> linear during texture filtering!
    return ((d.flags & VT_FLAG_HW_SRGB) != 0u) ? c : srgbToLinear(c);
}

float3 vtDecodeNormal(GpuVtDescriptor d, float4 s) {
    float2 xy = s.xy * 2.0 - 1.0;
    if ((d.flags & VT_FLAG_BC5) != 0u) {
        float z = sqrt(saturate(1.0 - dot(xy, xy)));
        return float3(xy, z);
    }
    return s.xyz * 2.0 - 1.0;
}

void emitSvtFeedbackKey(
    uint vt_id,
    uint req_mip,
    uint tx,
    uint ty,
    uint64_t feedback_bda,
    uint mask,
    uint2 px,
    uint frame_idx,
    uint slot_salt
) {
    if (feedback_bda == 0) return;
    // Temporal-jittered 8×8 subsampling with slot salt visits every pixel & texture slot smoothly!
    uint seed = frame_idx + slot_salt * 17u;
    uint2 jitter = uint2((seed * 3u) & 7u, ((seed * 5u) >> 3u) & 7u);
    if ((((px.x + jitter.x) | (px.y + jitter.y)) & 7u) != 0u) return;

    uint tile_key = svtTileKey(vt_id,req_mip,tx,ty);
    if (tile_key == 0u) return;
    requestPage(feedback_bda, mask, tile_key, 1u, true);
}

uint vtResponse(GpuVtDescriptor d,uint mip) {
    uint lane=(mip>>1u)&3u;
    uint value=mip<8u ? d.response0[lane] : d.response1[lane];
    return (value>>((mip&1u)*16u))&65535u;
}

float vtLod(GpuVtDescriptor d,float2 dx,float2 dy) {
    float2 size=float2(d.width,d.height);
    float2 sx=dx*size, sy=dy*size;
    float a2=dot(sx,sx), b2=dot(sy,sy);
    return 0.5*log2(max(1.0,max(min(a2,b2),max(a2,b2)*0.015625)));
}

// Stable in material space and identical in camera, shadow and ray queries.
// Break ties only in the narrow band calibrated by the mip histogram.
// A rank does not depend on frame number, screen position or physical slot.
float vtRank(float2 uv) {
    uint2 cell=uint2(frac(uv)*256.0);
    uint v=cell.x|(cell.y<<8u);
    v^=v>>8;
    v*=0x7feb352du;
    v^=v>>15;
    return (float(v&65535u)+0.5)/65536.0;
}

float vtCalibratedAlpha(GpuVtDescriptor d,uint mip,float2 uv,float a) {
    uint code=vtResponse(d,mip);
    if(code==0u)return a;
    float center=float(code)/128.0-5.0;
    float threshold=float(d.cutoff)-0.5;
    float v=a*255.0-center+(0.5-vtRank(uv))*8.0;
    // Keep the endpoints, move only the alpha test's crossing.
    float gain=v<0 ? threshold/max(center,1.0) : (255.0-threshold)/max(255.0-center,1.0);
    float remapped=threshold+v*gain;
    // A family can span the entire gap between neighboring alpha codes.
    // Keep both sides unambiguous even for a cutoff of one.
    remapped=v>=0?max(remapped,float(d.cutoff)):min(remapped,float(d.cutoff)-1.0);
    return saturate(remapped/255.0);
}

float4 vtFilterMip(GpuVtDescriptor d,uint mip,float2 uv,float4 s) {
    if((d.flags&VT_FLAG_NORMAL_MAP)!=0)
        s.a=float(vtResponse(d,mip))/65535.0;
    else if(d.cutoff!=0u)
        s.a=vtCalibratedAlpha(d,mip,uv,s.a);
    return s;
}

float4 vtReadTile<let MASK:bool>(GpuVtDescriptor out_desc, uint entry, uint req_mip, uint2 tile, float2 uv_wrap,
                  float2 ddx_uv, float2 ddy_uv, float inv_atlas) {
    uint phys_tx = entry & 0xFFu;
    uint phys_ty = (entry >> 8u) & 0xFFu;
    uint res_mip = (entry >> 16u) & 0xFu;

    // 5. Exact physical tile UV from looked-up resident tile + 4px border-clamped 8× aniso (`gSamplers[2]`)!
    float res_mw = float(max(out_desc.width >> res_mip, 1u));
    float res_mh = float(max(out_desc.height >> res_mip, 1u));
    uint res_gx = vtTilesDim(out_desc.width, res_mip);
    uint res_gy = vtTilesDim(out_desc.height, res_mip);
    uint mip_shift = (res_mip >= req_mip) ? (res_mip - req_mip) : 0u;
    uint res_tx = min(tile.x >> mip_shift, res_gx - 1u);
    uint res_ty = min(tile.y >> mip_shift, res_gy - 1u);
    float2 res_texel = uv_wrap * float2(res_mw, res_mh);
    float2 in_tile = clamp(
        res_texel - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
        float2(-SVT_TILE_BORDER_F + 0.5),
        float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
    );
    float2 phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                    + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
    float2 phys_ddx = ddx_uv * float2(res_mw, res_mh) * inv_atlas;
    float2 phys_ddy = ddy_uv * float2(res_mw, res_mh) * inv_atlas;
    float max_grad = 3.5 * inv_atlas;
    float lx = length(phys_ddx);
    if (lx > max_grad) phys_ddx *= (max_grad / lx);
    float ly = length(phys_ddy);
    if (ly > max_grad) phys_ddy *= (max_grad / ly);

    float4 value=gTextures[NonUniformResourceIndex(out_desc.physical_slot)].SampleGrad(
        gSamplers[2], phys_uv, phys_ddx, phys_ddy
    );
    if (MASK) return vtFilterMip(out_desc,res_mip,uv_wrap,value);
    if ((out_desc.flags&VT_FLAG_NORMAL_MAP)!=0)
        value.a=float(vtResponse(out_desc,res_mip))/65535.0;
    return value;
}

// The CPU encodes the pre-upload fallback mip in bits 21..24 and the
// remaining eighths in bits 25..27. Consult the current ancestor, never an
// atlas coordinate cached before an eviction. Missing children inherit the
// same fade, including alpha cutouts sampled by the visibility passes.
float4 vtReadPage<let MASK:bool>(uint64_t table, GpuVtDescriptor d, uint entry, uint mip, uint2 tile,
                  float2 uv, float2 dx, float2 dy, float invAtlas) {
    float4 current = vtReadTile<MASK>(d, entry, mip, tile, uv, dx, dy, invAtlas);
    uint steps = entry >> 25u;
    if (steps == 0u) return current;
    uint oldMip = (entry >> 21u) & 15u;
    uint2 dim = uint2(vtTilesDim(d.width,oldMip),vtTilesDim(d.height,oldMip));
    uint2 parent = min(tile >> (oldMip - mip), dim-1u);
    uint idx = d.vt_page_base + vtMipTableOffset(d.width,d.height,oldMip)
             + parent.y*dim.x + parent.x;
    uint ancestor = ((uint*)table)[idx];
    if ((ancestor & (1u<<20u)) == 0u) return current;
    float4 prior = vtReadTile<MASK>(d, ancestor, oldMip, parent, uv, dx, dy, invAtlas);
    return lerp(current,prior,smoothstep(0.0,1.0,float(steps)*0.125));
}

/// Core Virtual Texture sampler:
/// - `VT_FLAG_TILED_SVT`: real compressed 2D Physical Tile Atlas sampling + 1-load Page Table + Feedback.
/// - Direct (`<= 128×128`): standard hardware bindless `SampleGrad`.
float4 vtSampleGradEx<let MASK:bool,let SINGLE_MIP:bool=false>(
    GpuVisFrameDesc vf,
    GpuCamera cam,
    uint vt_id,
    float2 uv,
    float2 ddx_uv,
    float2 ddy_uv,
    uint2 px,
    uint frame_idx,
    float mip_bias,
    uint slot_salt,
    out GpuVtDescriptor out_desc
) {
    out_desc=(GpuVtDescriptor)0;
    out_desc.physical_slot = 0xFFFFFFFFu;
    if (vt_id == 0xFFFFFFFFu || vf.vt_table_bda == 0) return float4(1.0, 1.0, 1.0, 1.0);
    out_desc = ((GpuVtDescriptor*)vf.vt_table_bda)[vt_id];
    if (out_desc.physical_slot == 0xFFFFFFFFu) return float4(1.0, 1.0, 1.0, 1.0);

    if ((out_desc.flags & VT_FLAG_TILED_SVT) != 0u && cam.svt_page_table_bda != 0) {
        uint atlas_tpr = (out_desc.flags >> 8u) & 0xFFu;
        uint desc_vt_id = (out_desc.flags >> 16u) & 0xFFFu;
        float atlas_dim = float(max(atlas_tpr, 1u)) * SVT_TILE_STRIDE_F;
        float inv_atlas = 1.0 / atlas_dim;

        // 1. Choose an anisotropic footprint and apply the shared residency bias.
        float lod = max(vtLod(out_desc,ddx_uv,ddy_uv) + max(mip_bias, 0.0) - 0.75, 0.0);
        uint max_vt_mip = max(out_desc.mip_levels, 1u) - 1u;
        uint req_mip = min(SINGLE_MIP ? uint(round(lod)) : uint(floor(lod)), max_vt_mip);
        float blend = (!SINGLE_MIP && req_mip < max_vt_mip) ? saturate(frac(lod)*2.0) : 0.0;
        if (!SINGLE_MIP && blend >= 1.0) {
            ++req_mip;
            blend = 0.0;
        }

        // 2. Virtual tile coordinate at `req_mip` (up to 128×128 tiles)
        uint gx = vtTilesDim(out_desc.width, req_mip);
        uint gy = vtTilesDim(out_desc.height, req_mip);
        uint mip_w = max(out_desc.width >> req_mip, 1u);
        uint mip_h = max(out_desc.height >> req_mip, 1u);
        float2 uv_wrap = saturate(uv - floor(uv));
        uint tx = min(uint(floor(uv_wrap.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);

        // 3. Emit GPU hash-table feedback for ALL texture slots (Albedo, Normal, ORM, Triplanar)
        emitSvtFeedbackKey(
            desc_vt_id, req_mip, tx, ty,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, frame_idx, slot_salt
        );

        // 4. Single O(1) Page Table lookup (guaranteed valid ancestor fallback to locked 1×1 Root Tile!)
        uint pt_idx = out_desc.vt_page_base + vtMipTableOffset(out_desc.width, out_desc.height, req_mip) + ty * gx + tx;
        uint entry = ((uint*)cam.svt_page_table_bda)[pt_idx];
        if ((entry & (1u << 20u)) == 0u) {
            return ((out_desc.flags & VT_FLAG_NORMAL_MAP) != 0u)
                ? float4(0.5, 0.5, 1.0, 0.0)
                : float4(0.5, 0.5, 0.5, 1.0);
        }
        float4 result = vtReadPage<MASK>(cam.svt_page_table_bda, out_desc, entry, req_mip, uint2(tx,ty), uv_wrap,
                                   ddx_uv, ddy_uv, inv_atlas);
        if (!SINGLE_MIP && blend > 0.0) {
            uint parent = req_mip+1u;
            uint2 dims = uint2(vtTilesDim(out_desc.width,parent), vtTilesDim(out_desc.height,parent));
            uint2 par = min(uint2(tx,ty)>>1u,dims-1u);
            emitSvtFeedbackKey(desc_vt_id, parent, par.x, par.y,
                vf.svt_feedback_bda, cam.feedback_mask, px, frame_idx, slot_salt);
            // The CPU resolves all missing children to this exact entry.
            if (((entry >> 16u) & 15u) == req_mip) {
                uint next = pt_idx - ty*gx - tx + gx*gy + par.y*dims.x + par.x;
                uint coarse = ((uint*)cam.svt_page_table_bda)[next];
                if ((coarse & (1u << 20u)) != 0u) {
                    float4 color = vtReadPage<MASK>(cam.svt_page_table_bda, out_desc, coarse, parent, par, uv_wrap,
                                              ddx_uv, ddy_uv, inv_atlas);
                    result = lerp(result,color,blend);
                }
            }
        }
        return result;
    }

    uint slot=out_desc.physical_slot;
    float lod=min(vtLod(out_desc,ddx_uv,ddy_uv),float(out_desc.mip_levels-1u));
    uint lo=uint(lod);
    uint hi=min(lo+1u,out_desc.mip_levels-1u);
    if (MASK && out_desc.cutoff!=0 && (out_desc.flags&VT_FLAG_RESIDENT)!=0) {
        float4 fine=gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[0],uv,float(lo));
        fine=vtFilterMip(out_desc,lo,uv,fine);
        if (frac(lod)==0) return fine;
        float4 coarse=gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[0],uv,float(hi));
        return lerp(fine,vtFilterMip(out_desc,hi,uv,coarse),frac(lod));
    }
    float4 value=gTextures[NonUniformResourceIndex(slot)].SampleGrad(gSamplers[0],uv,ddx_uv,ddy_uv);
    if ((out_desc.flags&VT_FLAG_NORMAL_MAP)!=0)
        value.a=lerp(float(vtResponse(out_desc,lo)),float(vtResponse(out_desc,hi)),frac(lod))/65535.0;
    return value;
}

// Visibility is read-only. The visible material issues residency requests.
float vtSampleAlpha(GpuCamera cam,uint64_t table,uint id,float2 uv,float2 dx,float2 dy) {
    GpuVisFrameDesc vf=(GpuVisFrameDesc)0;
    vf.vt_table_bda=table;
    GpuVtDescriptor d;
    return vtSampleGradEx<true>(vf,cam,id,uv,dx,dy,0,0,0,0,d).a;
}

/// Width-dynamic 1D UV lookup table sampler (row 0 = albedo, row 1 = [_, roughness, metallic, _]).
void vtLoadPalette(uint64_t vt_table_bda, uint vt_id, int swatch, out float3 out_albedo, out float2 out_rm) {
    out_albedo = float3(1.0, 1.0, 1.0);
    out_rm = float2(0.7, 0.0);
    if (vt_id == 0xFFFFFFFFu || vt_table_bda == 0) return;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[vt_id];
    if (d.physical_slot == 0xFFFFFFFFu || d.width == 0u) return;
    int s = clamp(swatch, 0, int(d.width) - 1);
    float4 p_col = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 0, 0));
    float4 p_rm  = gTextures[NonUniformResourceIndex(d.physical_slot)].Load(int3(s, 1, 0));
    out_albedo = vtDecodeColor(d, p_col.rgb);
    out_rm = float2(clamp(p_rm.g, 0.06, 0.98), saturate(p_rm.b));
}

// Collect the fixed shading model and material program's UV requests
// before sampling. The same authored texture feeds both consumers.
struct SurfaceMaps {
    float4 albedo, orm, detail;
    float3 normal;
    float variance;
};
static const uint MAP_ALBEDO=1, MAP_ORM=2, MAP_DETAIL=4, MAP_NORMAL=8;
SurfaceMaps sampleSurfaceMaps<let SINGLE_MIP:bool=false>(GpuVisFrameDesc vf, GpuCamera cam, GpuMaterial m,
                              float2 uv, float2 dx, float2 dy, uint2 px,
                              float mipBias, uint requests) {
    SurfaceMaps result;
    result.albedo=1;
    result.orm=1;
    result.detail=1;
    result.normal=float3(0,0,1);
    result.variance=0;
    uint4 ids=uint4(m.tex_slots.x, m.tex_slots.w, m.extra_slots.x, m.tex_slots.z);
    [loop]while(requests!=0) {
        uint i=uint(firstbitlow(requests));
        requests&=requests-1u;
        if(ids[i]==0xffffffffu)continue;
        uint salt=i==3?1u:(i==1?2u:0u);
        GpuVtDescriptor d;
        float4 s=vtSampleGradEx<false,SINGLE_MIP>(vf,cam,ids[i],uv,dx,dy,px,cam.screen_and_counts.w,mipBias,salt,d);
        if(i==3){result.normal=vtDecodeNormal(d,s);result.variance=s.a;}
        else if(i==1)result.orm=s;
        else {
            s.rgb=vtDecodeColor(d,s.rgb);
            if(i==0)result.albedo=s;
            else result.detail=s;
        }
    }
    return result;
}

struct TerrainMaps {
    float3 base, coat, strata, ground;
    float3 normal, orm;
    float variance;
};
float2 planarUV(float3 v,uint axis) {
    return axis==0?v.zy:(axis==1?v.xz:v.xy);
}
float3 planarNormal(float3 wn,float3 n,uint axis,float strength) {
    n.xy*=strength;
    if(axis==0)return float3(n.z*sign(wn.x),n.y+wn.y,n.x+wn.z);
    if(axis==1)return float3(n.x+wn.x,n.z*sign(wn.y),n.y+wn.z);
    return float3(n.x+wn.x,n.y+wn.y,n.z*sign(wn.z));
}

// Keep a single VT lookup in the compiled loop for all six layers and
// three projections, including when reached from a secondary ray.
TerrainMaps sampleTerrainMaps<let PROBE_FAST:bool=false>(GpuVisFrameDesc vf,GpuCamera cam,GpuMaterial m,
                              float3 p,float3 dx,float3 dy,float3 wn,
                              float4 scales,float strength,uint2 px,float mipBias,
                              uint layerMask = 0x3Fu) {
    TerrainMaps result;
    result.base=float3(0.26,0.27,0.30);
    result.coat=float3(0.86,0.89,0.94);
    result.normal=wn;
    result.variance=0;
    result.orm=float3(1,1,0);
    result.strata=result.ground=result.base;
    uint4 colors=uint4(m.tex_slots.x,m.extra_slots.xyz);
    float3 w=pow(abs(wn),4.0);
    w/=max(w.x+w.y+w.z,1e-4);
    if(PROBE_FAST) {
        float3 active=select(w>0.18,w,float3(0.0));
        float sum=active.x+active.y+active.z;
        if(sum>1e-4)w=active/sum;
    }
    [loop]for(uint layer=0;layer<6;layer++) {
        if((layerMask&(1u<<layer))==0u)continue;
        uint id=layer<4?colors[layer&3u]:(layer==4?m.tex_slots.z:m.tex_slots.w);
        if(id==0xffffffffu)continue;
        float scale=layer<4?scales.xzwy[layer&3u]:scales.x;
        float3 value=0;
        if(vf.vt_table_bda==0) {
            if(layer>=4)continue;
            value=0.5;
        } else {
            [loop]for(uint axis=0;axis<3;axis++) {
                if(w[axis]<=0.01) {
                    if(layer==4)value+=wn*w[axis];
                    continue;
                }
                GpuVtDescriptor d;
                float4 s=vtSampleGradEx<false,PROBE_FAST>(vf,cam,id,planarUV(p,axis)*scale,planarUV(dx,axis)*scale,
                    planarUV(dy,axis)*scale,px,cam.screen_and_counts.w,mipBias,3u+layer,d);
                float3 v=s.rgb;
                if(layer<4)v=vtDecodeColor(d,v);
                else if(layer==4){v=planarNormal(wn,vtDecodeNormal(d,s),axis,strength);
                    result.variance+=s.a*w[axis]*strength*strength;}
                value+=v*w[axis];
            }
        }
        if(layer==0)result.base=result.strata=result.ground=value;
        if(layer==1)result.coat=value;
        if(layer==2)result.strata=value;
        if(layer==3)result.ground=value;
        if(layer==4)result.normal=normalize(value);
        if(layer==5)result.orm=value;
    }
    return result;
}

// The visibility slice can only read alpha, UV, constants and instance parameters.
float coverage(GpuCamera cam, uint64_t textures, GpuMaterial m, float2 uv,float2 dx,float2 dy) {
    float a = m.tex_slots.x == 0xffffffffu ? 1.0 : vtSampleAlpha(cam,textures,m.tex_slots.x,uv,dx,dy);
    MaterialValues inputs = (MaterialValues)0;
    inputs.coverage = m.base_color.w*a;
    inputs.uv = uv;
    if (m.visibility_offset!=0) runMaterial(m.program+16*m.visibility_offset,m.parameter,inputs);
    return saturate(inputs.coverage);
}

// =============================================================================
// Systematic UE6-Modeled Runtime Virtual Texture (RVT) Sampling & Unified Feedback
// =============================================================================

struct RvtSurfaceSample {
    float3 albedo;
    float3 normal;
    float  roughness;
    float  metallic;
    bool   valid;
};

struct RvtHeightSample {
    float world_height;
    float disp_delta;
    float cavity_ao;
    bool  valid;
};

float3 rvtDecodeOctNormal01(float2 enc) {
    float2 f = enc * 2.0 - 1.0;
    float3 n = float3(f.x, f.y, 1.0 - abs(f.x) - abs(f.y));
    float t = saturate(-n.z);
    n.xy += select(n.xy >= 0.0, float2(-t), float2(t));
    return normalize(n);
}

bool rvtResolvePhysicalUv(
    GpuRvtVolume vol,
    float2 uv,
    uint req_mip,
    out float2 out_phys_uv,
    out float  out_res_mip_dim,
    out float  out_inv_atlas,
    out uint2  out_tile
) {
    out_phys_uv = float2(0.0);
    out_res_mip_dim = 128.0;
    out_inv_atlas = 1.0;
    out_tile = uint2(0u);
    if (vol.page_table_bda == 0 || (vol.atlas_slots_flags.w & RVT_VOL_FLAG_ACTIVE) == 0u) return false;

    uint res = max(vol.dims_and_id.x, 128u);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    req_mip = min(req_mip, max_mip);
    uint gx = vtTilesDim(res, req_mip);
    uint mip_dim = max(res >> req_mip, 1u);
    uint tx = min(uint(floor(uv.x * float(mip_dim) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
    uint ty = min(uint(floor(uv.y * float(mip_dim) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
    out_tile = uint2(tx, ty);

    uint pt_idx = vtMipTableOffset(res, res, req_mip) + ty * gx + tx;
    uint entry = ((uint*)vol.page_table_bda)[pt_idx];
    if ((entry & (1u << 20u)) == 0u) return false;

    uint phys_tx = entry & 0xFFu;
    uint phys_ty = (entry >> 8u) & 0xFFu;
    uint res_mip = (entry >> 16u) & 0xFu;
    uint res_gx = vtTilesDim(res, res_mip);
    float res_dim = float(max(res >> res_mip, 1u));
    uint mip_shift = (res_mip >= req_mip) ? (res_mip - req_mip) : 0u;
    uint res_tx = min(tx >> mip_shift, res_gx - 1u);
    uint res_ty = min(ty >> mip_shift, res_gx - 1u);

    float2 res_texel = uv * res_dim;
    float2 in_tile = clamp(
        res_texel - float2(float(res_tx), float(res_ty)) * SVT_TILE_INNER_F,
        float2(-SVT_TILE_BORDER_F + 0.5),
        float2(SVT_TILE_INNER_F + SVT_TILE_BORDER_F - 0.5)
    );
    float atlas_dim = float(max(vol.dims_and_id.z, 1u)) * SVT_TILE_STRIDE_F;
    float inv_atlas = 1.0 / atlas_dim;
    out_phys_uv = (float2(float(phys_tx), float(phys_ty)) * SVT_TILE_STRIDE_F
                 + SVT_TILE_BORDER_F + in_tile) * inv_atlas;
    out_res_mip_dim = res_dim;
    out_inv_atlas = inv_atlas;
    return true;
}

RvtSurfaceSample rvtSampleSurface<let EMIT_FEEDBACK:bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px
) {
    RvtSurfaceSample o = (RvtSurfaceSample)0;
    if (cam.rvt_table_bda == 0) return o;
    GpuRvtVolumeTable tbl = *(GpuRvtVolumeTable*)cam.rvt_table_bda;
    if (tbl.active_surface_vol >= tbl.volume_count || tbl.active_surface_vol >= RVT_MAX_VOLUMES) return o;
    GpuRvtVolume vol = tbl.volumes[tbl.active_surface_vol];
    if ((vol.atlas_slots_flags.w & RVT_VOL_FLAG_HAS_SURFACE) == 0u) return o;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return o;

    float res_f = float(max(vol.dims_and_id.x, 128u));
    float2 ddx_uv = ddx_xz * vol.world_bounds.z;
    float2 ddy_uv = ddy_xz * vol.world_bounds.z;
    float2 sx = ddx_uv * res_f;
    float2 sy = ddy_uv * res_f;
    float a2 = dot(sx, sx);
    float b2 = dot(sy, sy);
    float lod = max(0.5 * log2(max(1.0, max(min(a2, b2), max(a2, b2) * 0.015625))) - 0.5, 0.0);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    uint req_mip = min(uint(floor(lod)), max_mip);

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, req_mip, phys_uv, res_dim, inv_atlas, tile)) return o;

    if (EMIT_FEEDBACK && vf.svt_feedback_bda != 0) {
        emitSvtFeedbackKey(
            vol.dims_and_id.w, req_mip, tile.x, tile.y,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, cam.screen_and_counts.w, 11u
        );
    }

    float2 phys_ddx = ddx_uv * res_dim * inv_atlas;
    float2 phys_ddy = ddy_uv * res_dim * inv_atlas;
    float max_grad = 3.5 * inv_atlas;
    float lx = length(phys_ddx);
    if (lx > max_grad) phys_ddx *= (max_grad / lx);
    float ly = length(phys_ddy);
    if (ly > max_grad) phys_ddy *= (max_grad / ly);

    float4 col_srgb = gTextures[NonUniformResourceIndex(vol.atlas_slots_flags.x)].SampleGrad(
        gSamplers[2], phys_uv, phys_ddx, phys_ddy
    );
    if (col_srgb.a < 0.25) return o;
    float4 nrm_rm = gTextures[NonUniformResourceIndex(vol.atlas_slots_flags.y)].SampleGrad(
        gSamplers[2], phys_uv, phys_ddx, phys_ddy
    );
    o.albedo = srgbToLinear(col_srgb.rgb);
    o.normal = rvtDecodeOctNormal01(nrm_rm.xy);
    o.roughness = clamp(nrm_rm.z, 0.06, 0.99);
    o.metallic = saturate(nrm_rm.w);
    o.valid = true;
    return o;
}

RvtHeightSample rvtSampleHeight<let EMIT_FEEDBACK:bool>(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px,
    out float out_blend_height_m
) {
    RvtHeightSample o = (RvtHeightSample)0;
    o.cavity_ao = 1.0;
    out_blend_height_m = 0.0;
    if (cam.rvt_table_bda == 0) return o;
    GpuRvtVolumeTable tbl = *(GpuRvtVolumeTable*)cam.rvt_table_bda;
    if (tbl.active_height_vol >= tbl.volume_count || tbl.active_height_vol >= RVT_MAX_VOLUMES) return o;
    GpuRvtVolume vol = tbl.volumes[tbl.active_height_vol];
    if ((vol.atlas_slots_flags.w & RVT_VOL_FLAG_HAS_HEIGHT) == 0u) return o;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return o;

    float res_f = float(max(vol.dims_and_id.x, 128u));
    float2 sx = ddx_xz * vol.world_bounds.z * res_f;
    float2 sy = ddy_xz * vol.world_bounds.z * res_f;
    float lod = max(0.5 * log2(max(1.0, max(dot(sx, sx), dot(sy, sy)))) - 0.5, 0.0);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    uint req_mip = min(uint(floor(lod)), max_mip);

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, req_mip, phys_uv, res_dim, inv_atlas, tile)) return o;

    if (EMIT_FEEDBACK && vf.svt_feedback_bda != 0) {
        emitSvtFeedbackKey(
            vol.dims_and_id.w, req_mip, tile.x, tile.y,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, cam.screen_and_counts.w, 13u
        );
    }

    float4 h = gTextures[NonUniformResourceIndex(vol.atlas_slots_flags.z)].SampleLevel(
        gSamplers[3], phys_uv, 0
    );
    if (h.w < 0.25) return o;
    o.world_height = h.x;
    o.disp_delta = h.y;
    o.cavity_ao = saturate(h.z);
    o.valid = true;
    out_blend_height_m = vol.height_and_blend.z;
    return o;
}

// Vertex-stage RVT dynamic displacement delta (`HeightDisp.g`, meters) with smooth volume-edge fade.
float rvtSampleDisplacementDelta(GpuCamera cam, float2 world_xz) {
    if (cam.rvt_table_bda == 0) return 0.0;
    GpuRvtVolumeTable tbl = *(GpuRvtVolumeTable*)cam.rvt_table_bda;
    if (tbl.active_height_vol >= tbl.volume_count || tbl.active_height_vol >= RVT_MAX_VOLUMES) return 0.0;
    GpuRvtVolume vol = tbl.volumes[tbl.active_height_vol];
    if ((vol.atlas_slots_flags.w & RVT_VOL_FLAG_HAS_HEIGHT) == 0u) return 0.0;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return 0.0;

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, 0u, phys_uv, res_dim, inv_atlas, tile)) return 0.0;

    float edge = smoothstep(0.002, 0.02, uv.x) * smoothstep(0.998, 0.98, uv.x)
               * smoothstep(0.002, 0.02, uv.y) * smoothstep(0.998, 0.98, uv.y);
    float4 h = gTextures[NonUniformResourceIndex(vol.atlas_slots_flags.z)].SampleLevel(
        gSamplers[3], phys_uv, 0
    );
    return (h.w > 0.25) ? (h.y * edge) : 0.0;
}

// Vertex-stage RVT foliage trampling field (`1 - HeightDisp.z` cavity AO + 4-tap outward bend direction).
float rvtSampleFoliageTrample(GpuCamera cam, float2 world_xz, out float2 out_push_xz) {
    out_push_xz = float2(0.0, 0.0);
    if (cam.rvt_table_bda == 0) return 0.0;
    GpuRvtVolumeTable tbl = *(GpuRvtVolumeTable*)cam.rvt_table_bda;
    if (tbl.active_height_vol >= tbl.volume_count || tbl.active_height_vol >= RVT_MAX_VOLUMES) return 0.0;
    GpuRvtVolume vol = tbl.volumes[tbl.active_height_vol];
    if ((vol.atlas_slots_flags.w & RVT_VOL_FLAG_HAS_HEIGHT) == 0u) return 0.0;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return 0.0;

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, 0u, phys_uv, res_dim, inv_atlas, tile)) return 0.0;

    uint slot = vol.atlas_slots_flags.z;
    float4 c = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv, 0);
    if (c.w <= 0.25) return 0.0;
    float trample = saturate((1.0 - c.z) * 1.45);
    if (trample <= 0.01) return 0.0;

    float step_uv = 2.0 * inv_atlas;
    float aL = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv - float2(step_uv, 0.0), 0).z;
    float aR = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv + float2(step_uv, 0.0), 0).z;
    float aD = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv - float2(0.0, step_uv), 0).z;
    float aU = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv + float2(0.0, step_uv), 0).z;
    // Higher cavity_ao = less trampled -> push blades along +grad(cavity_ao) away from trail centerline.
    float2 g = float2(aR - aL, aU - aD);
    float glen = length(g);
    out_push_xz = (glen > 1e-4) ? (g / glen) : float2(1.0, 0.0);
    return trample;
}

// Unified Cluster DAG vertex-stage RVT foliage trample helper (matches `geometry_vis.slang` & `material_resolve.slang`).
void applyClusterRvtFoliageTrample(GpuCamera cam, uint mat_idx, float4x4 model_rel, float uv_y, inout float3 local_pos) {
    if (uv_y <= 0.05 || cam.rvt_table_bda == 0 || cam.cull_materials_bda == 0) return;
    GpuMaterial mat = ((GpuMaterial*)cam.cull_materials_bda)[mat_idx];
    uint mflags = mat.extra_slots.w;
    if ((mflags & (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE | MAT_FLAG_RVT_WRITER))
        != (MAT_FLAG_RVT_SAMPLE_HEIGHT | MAT_FLAG_VERTEX_PALETTE))
        return;
    float3 abs_wp = mul(model_rel, float4(local_pos, 1.0)).xyz + cam.camera_world_pos.xyz;
    float2 push_xz;
    float trample = rvtSampleFoliageTrample(cam, abs_wp.xz, push_xz);
    if (trample > 0.01) {
        float bend = trample * uv_y;
        local_pos.y *= (1.0 - 0.72 * bend);
        float3 push_local = mul(transpose((float3x3)model_rel), float3(push_xz.x, 0.0, push_xz.y));
        local_pos += push_local * (0.28 * bend);
    }
}

// Per-pixel 4-tap finite-difference normal perturbation & cavity AO from paged RVT HeightDisp layer!
// Uses the physical tile's 4px seamless border so all 4 neighbor taps never bleed across atlas pages.
void rvtApplyHeightDetail(
    GpuCamera cam,
    GpuVisFrameDesc vf,
    float2 world_xz,
    float2 ddx_xz,
    float2 ddy_xz,
    uint2 px,
    inout float3 wn,
    out float out_depth,
    out float out_ao
) {
    out_depth = 0.0;
    out_ao = 1.0;
    if (cam.rvt_table_bda == 0) return;
    GpuRvtVolumeTable tbl = *(GpuRvtVolumeTable*)cam.rvt_table_bda;
    if (tbl.active_height_vol >= tbl.volume_count || tbl.active_height_vol >= RVT_MAX_VOLUMES) return;
    GpuRvtVolume vol = tbl.volumes[tbl.active_height_vol];
    if ((vol.atlas_slots_flags.w & RVT_VOL_FLAG_HAS_HEIGHT) == 0u) return;

    float2 uv = (world_xz - vol.world_bounds.xy) * vol.world_bounds.z;
    if (any(uv <= 0.002) || any(uv >= 0.998)) return;

    float res_f = float(max(vol.dims_and_id.x, 128u));
    float2 sx = ddx_xz * vol.world_bounds.z * res_f;
    float2 sy = ddy_xz * vol.world_bounds.z * res_f;
    float lod = max(0.5 * log2(max(1.0, max(dot(sx, sx), dot(sy, sy)))) - 0.5, 0.0);
    uint max_mip = max(vol.dims_and_id.y, 1u) - 1u;
    uint req_mip = min(uint(floor(lod)), max_mip);

    float2 phys_uv;
    float res_dim;
    float inv_atlas;
    uint2 tile;
    if (!rvtResolvePhysicalUv(vol, uv, req_mip, phys_uv, res_dim, inv_atlas, tile)) return;

    if (vf.svt_feedback_bda != 0) {
        emitSvtFeedbackKey(
            vol.dims_and_id.w, req_mip, tile.x, tile.y,
            vf.svt_feedback_bda, cam.feedback_mask,
            px, cam.screen_and_counts.w, 13u
        );
    }

    uint slot = vol.atlas_slots_flags.z;
    float4 c = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv, 0);
    if (c.w < 0.25) return;

    // 1.5-texel step stays safely inside the 4px seamless border while yielding smooth crisp normals!
    float step_uv = 1.5 * inv_atlas;
    float hL = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv - float2(step_uv, 0.0), 0).y;
    float hR = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv + float2(step_uv, 0.0), 0).y;
    float hD = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv - float2(0.0, step_uv), 0).y;
    float hU = gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[3], phys_uv + float2(0.0, step_uv), 0).y;

    float world_step = max((vol.world_bounds.w / max(res_dim, 1.0)) * 3.0, 0.03);
    float dhdx = (hR - hL) / world_step;
    float dhdz = (hU - hD) / world_step;
    if (abs(dhdx) + abs(dhdz) > 1e-4) {
        wn = normalize(wn + float3(-dhdx * 1.45, 0.0, -dhdz * 1.45));
    }
    out_depth = c.y;
    out_ao = saturate(c.z);
}
