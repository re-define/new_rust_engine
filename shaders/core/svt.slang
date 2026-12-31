// Real Unified Compressed Streaming Virtual Texture (SVT) & Direct Bindless Subsystem.
// Matches `GpuVtDescriptor` (`crates/engine-assets/src/vt.rs`) & `SvtPhysicalPool` (`crates/engine-render-core/src/virtual_texture/`).

static const uint VT_FLAG_NORMAL_MAP = 1u << 1;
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
    // O(1) geometric-series closed form for square power-of-2 SVT/RVT textures >= 128px!
    if (w == h && w >= 128u && (w & (w - 1u)) == 0u) {
        uint k = uint(firstbitlow(w >> 7u));
        uint n = min(target_mip, k);
        uint geom = ((1u << ((k + 1u) * 2u)) - (1u << ((k + 1u - n) * 2u))) / 3u;
        return geom + (target_mip - n);
    }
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
#ifdef RVT_BAKE_PASS
    return;
#else
    if (feedback_bda == 0) return;
    // Temporal-jittered 8×8 subsampling with slot salt visits every pixel & texture slot smoothly!
    uint seed = frame_idx + slot_salt * 17u;
    uint2 jitter = uint2((seed * 3u) & 7u, ((seed * 5u) >> 3u) & 7u);
    if ((((px.x + jitter.x) | (px.y + jitter.y)) & 7u) != 0u) return;

    uint tile_key = svtTileKey(vt_id,req_mip,tx,ty);
    if (tile_key == 0u) return;
    requestPageConst<true>(feedback_bda, mask, tile_key, 1u);
#endif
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
    float gain=v<0 ? threshold/max(center,1.0) : (255.0-threshold)/max(255.0-center,1.0);
    float remapped=threshold+v*gain;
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

    float res_mw = float(max(out_desc.width >> res_mip, 1u));
    float res_mh = float(max(out_desc.height >> res_mip, 1u));
    uint res_tx = tile.x;
    uint res_ty = tile.y;
    if (res_mip != req_mip) {
        uint res_gx = vtTilesDim(out_desc.width, res_mip);
        uint res_gy = vtTilesDim(out_desc.height, res_mip);
        uint mip_shift = (res_mip > req_mip) ? (res_mip - req_mip) : 0u;
        res_tx = min(tile.x >> mip_shift, res_gx - 1u);
        res_ty = min(tile.y >> mip_shift, res_gy - 1u);
    }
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
    float max_grad2 = max_grad * max_grad;
    float lx2 = dot(phys_ddx, phys_ddx);
    if (lx2 > max_grad2) phys_ddx *= (max_grad * rsqrt(lx2));
    float ly2 = dot(phys_ddy, phys_ddy);
    if (ly2 > max_grad2) phys_ddy *= (max_grad * rsqrt(ly2));

    float4 value=gTextures[NonUniformResourceIndex(out_desc.physical_slot)].SampleGrad(
        gSamplers[SAMPLER_ANISO_CLAMP], phys_uv, phys_ddx, phys_ddy
    );
    if (MASK) return vtFilterMip(out_desc,res_mip,uv_wrap,value);
    if ((out_desc.flags&VT_FLAG_NORMAL_MAP)!=0)
        value.a=float(vtResponse(out_desc,res_mip))/65535.0;
    return value;
}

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

float4 vtSampleGradEx<let MASK:bool,let SINGLE_MIP:bool=false,let EMIT_FEEDBACK:bool=true>(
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

        float lod = max(vtLod(out_desc,ddx_uv,ddy_uv) + max(mip_bias, 0.0) - 0.75, 0.0);
        uint max_vt_mip = max(out_desc.mip_levels, 1u) - 1u;
        uint req_mip = min(SINGLE_MIP ? uint(round(lod)) : uint(floor(lod)), max_vt_mip);
        float blend = (!SINGLE_MIP && req_mip < max_vt_mip) ? saturate(frac(lod)*2.0) : 0.0;
        if (!SINGLE_MIP && blend >= 1.0) {
            ++req_mip;
            blend = 0.0;
        }

        uint gx = vtTilesDim(out_desc.width, req_mip);
        uint gy = vtTilesDim(out_desc.height, req_mip);
        uint mip_w = max(out_desc.width >> req_mip, 1u);
        uint mip_h = max(out_desc.height >> req_mip, 1u);
        float2 uv_wrap = saturate(uv - floor(uv));
        uint tx = min(uint(floor(uv_wrap.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);

        if (EMIT_FEEDBACK) {
            emitSvtFeedbackKey(
                desc_vt_id, req_mip, tx, ty,
                vf.svt_feedback_bda, cam.feedback_mask,
                px, frame_idx, slot_salt
            );
        }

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
            if (EMIT_FEEDBACK) {
                emitSvtFeedbackKey(desc_vt_id, parent, par.x, par.y,
                    vf.svt_feedback_bda, cam.feedback_mask, px, frame_idx, slot_salt);
            }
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
        float4 fine=gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[SAMPLER_ANISO_REPEAT],uv,float(lo));
        fine=vtFilterMip(out_desc,lo,uv,fine);
        if (frac(lod)==0) return fine;
        float4 coarse=gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[SAMPLER_ANISO_REPEAT],uv,float(hi));
        return lerp(fine,vtFilterMip(out_desc,hi,uv,coarse),frac(lod));
    }
    float4 value=gTextures[NonUniformResourceIndex(slot)].SampleGrad(gSamplers[SAMPLER_ANISO_REPEAT],uv,ddx_uv,ddy_uv);
    if ((out_desc.flags&VT_FLAG_NORMAL_MAP)!=0)
        value.a=lerp(float(vtResponse(out_desc,lo)),float(vtResponse(out_desc,hi)),frac(lod))/65535.0;
    return value;
}

// Exact interval-bound trilinear alpha sampler: skips coarse mip page-table & texture fetch
// whenever fine alpha alone proves the result lies strictly above or below `alpha_thresh`.
float vtSampleAlphaBound(
    uint64_t svt_page_table_bda,
    uint64_t vt_table_bda,
    uint id,
    float2 uv,
    float2 dx,
    float2 dy,
    float alpha_thresh
) {
    if (id == 0xFFFFFFFFu || vt_table_bda == 0) return 1.0;
    GpuVtDescriptor d = ((GpuVtDescriptor*)vt_table_bda)[id];
    if (d.physical_slot == 0xFFFFFFFFu) return 1.0;

    if ((d.flags & VT_FLAG_TILED_SVT) != 0u && svt_page_table_bda != 0) {
        uint atlas_tpr = (d.flags >> 8u) & 0xFFu;
        float inv_atlas = 1.0 / (float(max(atlas_tpr, 1u)) * SVT_TILE_STRIDE_F);

        float lod = max(vtLod(d, dx, dy) - 0.75, 0.0);
        uint max_vt_mip = max(d.mip_levels, 1u) - 1u;
        uint req_mip = min(uint(floor(lod)), max_vt_mip);
        float blend = (req_mip < max_vt_mip) ? saturate(frac(lod) * 2.0) : 0.0;
        if (blend >= 1.0) {
            ++req_mip;
            blend = 0.0;
        }

        uint gx = vtTilesDim(d.width, req_mip);
        uint gy = vtTilesDim(d.height, req_mip);
        uint mip_w = max(d.width >> req_mip, 1u);
        uint mip_h = max(d.height >> req_mip, 1u);
        float2 uv_wrap = saturate(uv - floor(uv));
        uint tx = min(uint(floor(uv_wrap.x * float(mip_w) * (1.0 / SVT_TILE_INNER_F))), gx - 1u);
        uint ty = min(uint(floor(uv_wrap.y * float(mip_h) * (1.0 / SVT_TILE_INNER_F))), gy - 1u);

        uint pt_idx = d.vt_page_base + vtMipTableOffset(d.width, d.height, req_mip) + ty * gx + tx;
        uint entry = ((uint*)svt_page_table_bda)[pt_idx];
        if ((entry & (1u << 20u)) == 0u) {
            return ((d.flags & VT_FLAG_NORMAL_MAP) != 0u) ? 0.0 : 1.0;
        }
        float fine_a = vtReadPage<true>(
            svt_page_table_bda, d, entry, req_mip, uint2(tx, ty), uv_wrap, dx, dy, inv_atlas
        ).a;
        if (blend > 0.0 && ((entry >> 16u) & 15u) == req_mip) {
            if (alpha_thresh >= 0.0) {
                float lo_a = fine_a * (1.0 - blend);
                if (lo_a >= alpha_thresh + 1e-6) return lo_a;
                float hi_a = lo_a + blend;
                if (hi_a < alpha_thresh - 1e-6) return hi_a;
            }
            uint parent = req_mip + 1u;
            uint2 dims = uint2(vtTilesDim(d.width, parent), vtTilesDim(d.height, parent));
            uint2 par = min(uint2(tx, ty) >> 1u, dims - 1u);
            uint next = pt_idx - ty * gx - tx + gx * gy + par.y * dims.x + par.x;
            uint coarse = ((uint*)svt_page_table_bda)[next];
            if ((coarse & (1u << 20u)) != 0u) {
                float coarse_a = vtReadPage<true>(
                    svt_page_table_bda, d, coarse, parent, par, uv_wrap, dx, dy, inv_atlas
                ).a;
                return lerp(fine_a, coarse_a, blend);
            }
        }
        return fine_a;
    }

    uint slot = d.physical_slot;
    float lod = min(vtLod(d, dx, dy), float(d.mip_levels - 1u));
    uint lo = uint(lod);
    uint hi = min(lo + 1u, d.mip_levels - 1u);
    if (d.cutoff != 0 && (d.flags & VT_FLAG_RESIDENT) != 0) {
        float fine_a = vtFilterMip(d, lo, uv, gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[SAMPLER_ANISO_REPEAT], uv, float(lo))).a;
        float f = frac(lod);
        if (f == 0.0) return fine_a;
        if (alpha_thresh >= 0.0) {
            float lo_a = fine_a * (1.0 - f);
            if (lo_a >= alpha_thresh + 1e-6) return lo_a;
            float hi_a = lo_a + f;
            if (hi_a < alpha_thresh - 1e-6) return hi_a;
        }
        float coarse_a = vtFilterMip(d, hi, uv, gTextures[NonUniformResourceIndex(slot)].SampleLevel(gSamplers[SAMPLER_ANISO_REPEAT], uv, float(hi))).a;
        return lerp(fine_a, coarse_a, f);
    }
    float4 value = gTextures[NonUniformResourceIndex(slot)].SampleGrad(gSamplers[SAMPLER_ANISO_REPEAT], uv, dx, dy);
    if ((d.flags & VT_FLAG_NORMAL_MAP) != 0)
        value.a = lerp(float(vtResponse(d, lo)), float(vtResponse(d, hi)), frac(lod)) / 65535.0;
    return value.a;
}

float vtSampleAlpha(GpuCamera cam,uint64_t table,uint id,float2 uv,float2 dx,float2 dy) {
    GpuVisFrameDesc vf=(GpuVisFrameDesc)0;
    vf.vt_table_bda=table;
    GpuVtDescriptor d;
    return vtSampleGradEx<true,false,false>(vf,cam,id,uv,dx,dy,0,0,0,0,d).a;
}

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
        float4 s=vtSampleGradEx<false,SINGLE_MIP,!SINGLE_MIP>(vf,cam,ids[i],uv,dx,dy,px,cam.screen_and_counts.w,mipBias,salt,d);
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
// Ben Golus Whiteout triplanar normal blend: identity when tangent normal is (0,0,1) on any slope.
float3 planarNormal(float3 wn,float3 n,uint axis,float strength) {
    n.xy*=strength;
    float nz=abs(n.z);
    if(axis==0)return float3(nz*wn.x,n.y+wn.y,n.x+wn.z);
    if(axis==1)return float3(n.x+wn.x,nz*wn.y,n.y+wn.z);
    return float3(n.x+wn.x,n.y+wn.y,nz*wn.z);
}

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
                float4 s=vtSampleGradEx<false,PROBE_FAST,!PROBE_FAST>(vf,cam,id,planarUV(p,axis)*scale,planarUV(dx,axis)*scale,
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

float coverage(GpuCamera cam, uint64_t textures, GpuMaterial m, float2 uv,float2 dx,float2 dy) {
    float a = m.tex_slots.x == 0xffffffffu ? 1.0 : vtSampleAlpha(cam,textures,m.tex_slots.x,uv,dx,dy);
#if defined(FIXED_OPAQUE_SURFACES) || defined(NO_INTERPRETED_MATERIALS)
    return saturate(m.base_color.w * a);
#else
    MaterialValues inputs = (MaterialValues)0;
    inputs.coverage = m.base_color.w*a;
    inputs.uv = uv;
    if (m.visibility_offset!=0) runMaterial(m.program+16*m.visibility_offset,m.parameter,inputs);
    return saturate(inputs.coverage);
#endif
}

float coveragePtr(uint64_t svt_page_table_bda, uint64_t textures, GpuMaterial* m, float2 uv, float2 dx, float2 dy) {
    uint albedo_id = m->tex_slots.x;
    float base_a = m->base_color.w;
#if defined(FIXED_OPAQUE_SURFACES) || defined(NO_INTERPRETED_MATERIALS)
    float cutoff = m->pbr_params.z;
    float thresh = -1.0;
    if (cutoff > 0.0) {
        if (base_a <= 0.0) return 0.0;
        thresh = cutoff / base_a;
        if (thresh > 1.0) return saturate(base_a);
    }
    float a = (albedo_id == 0xffffffffu) ? 1.0
        : vtSampleAlphaBound(svt_page_table_bda, textures, albedo_id, uv, dx, dy, thresh);
    return saturate(base_a * a);
#else
    uint vis_off = m->visibility_offset;
    float cutoff = m->pbr_params.z;
    float thresh = -1.0;
    if (vis_off == 0u && cutoff > 0.0) {
        if (base_a <= 0.0) return 0.0;
        thresh = cutoff / base_a;
        if (thresh > 1.0) return saturate(base_a);
    }
    float a = (albedo_id == 0xffffffffu) ? 1.0
        : vtSampleAlphaBound(svt_page_table_bda, textures, albedo_id, uv, dx, dy, thresh);
    if (vis_off == 0u) return saturate(base_a * a);
    MaterialValues inputs = (MaterialValues)0;
    inputs.coverage = base_a * a;
    inputs.uv = uv;
    runMaterial(m->program + 16 * vis_off, m->parameter, inputs);
    return saturate(inputs.coverage);
#endif
}
