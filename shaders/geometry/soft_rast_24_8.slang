#ifndef SOFT_RAST_24_8_INCLUDED
#define SOFT_RAST_24_8_INCLUDED

// Shared UE6-modeled 24.8 fixed-point rebased FP32 software triangle rasterizer
// (`SetupTriangle<256>` + `RasterizeTri_Adaptive`: Rect for micro-triangles, analytic
// Scanline for wide/sliver triangles). Used by `cluster_soft_rast.slang`,
// `cluster_tess_rast.slang`, and `tess_patch_rasterize.slang`.
#include "geometry/raster_work.slang"

float edgeBias24_8(float2 e) {
    return (e.y < 0.0 || (e.y == 0.0 && e.x > 0.0)) ? 0.0 : (-1.0 / 65536.0);
}

void rasterizeTri24_8<let AUDIT : bool>(
    uint64_t* vis64,
    uint scr_w,
    uint scr_h,
    float2 v0,
    float2 v1,
    float2 v2,
    float z0,
    float z1,
    float z2,
    bool two_sided,
    bool flip_winding,
    uint hlod,
    uint vis_id,
    inout uint box,
    inout uint covered,
    inout uint lost
) {
    float2 a = v1 - v0;
    float2 b = v2 - v0;
    float area = a.x * b.y - a.y * b.x;
    if (area == 0.0) return;
    if (!two_sided && (flip_winding ? (area < 0.0) : (area > 0.0))) return;

    int min_x = max(int(ceil(min(v0.x, min(v1.x, v2.x)) - 0.5)), 0);
    int max_x = min(int(floor(max(v0.x, max(v1.x, v2.x)) - 0.5)), int(scr_w) - 1);
    int min_y = max(int(ceil(min(v0.y, min(v1.y, v2.y)) - 0.5)), 0);
    int max_y = min(int(floor(max(v0.y, max(v1.y, v2.y)) - 0.5)), int(scr_h) - 1);
    if (min_x > max_x || min_y > max_y) return;

    float winding = (area > 0.0) ? 1.0 : -1.0;
    float2 e0 = (v2 - v1) * winding;
    float2 e1 = -b * winding;
    float2 e2 = a * winding;

    // Rebase vertex coordinates to pixel center `(min_x + 0.5, min_y + 0.5)`.
    float2 origin = float2(float(min_x), float(min_y)) + 0.5;
    float2 r0 = origin - v0;
    float2 r1 = origin - v1;
    float2 r2 = origin - v2;
    if (AUDIT) box += uint((max_x - min_x + 1) * (max_y - min_y + 1));

    float3 bias = float3(edgeBias24_8(e0), edgeBias24_8(e1), edgeBias24_8(e2));
    float3 row = float3(
        e0.x * r1.y - e0.y * r1.x,
        e1.x * r2.y - e1.y * r2.x,
        e2.x * r0.y - e2.y * r0.x
    ) + bias;
    int span_x = max_x - min_x;
    int span_y = max_y - min_y;

    // 1x1 micro-triangle fast path (most common case in Nanite SW raster!):
    // Reject subpixel misses BEFORE `rcp(abs(area))`, `dz`, and loop setup!
    if (span_x == 0 && span_y == 0) {
        if (all(row >= 0.0)) {
            float inv_area = rcp(abs(area));
            float2 dz = (float2(z0, z1) - z2) * inv_area;
            float depth = z2 + fma(row.x, dz.x, row.y * dz.y);
            if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(min_x, min_y))) {
                bool rejected = submitVisibility<AUDIT>(vis64, uint(min_y) * scr_w + uint(min_x), packVis64(depth, vis_id));
                if (AUDIT) {
                    ++covered;
                    lost += uint(rejected);
                }
            }
        }
        return;
    }

    float3 dx = -float3(e0.y, e1.y, e2.y);
    float3 dy =  float3(e0.x, e1.x, e2.x);
    float inv_area = rcp(abs(area));
    float2 dz = (float2(z0, z1) - z2) * inv_area;

    if (span_x > 4 && span_y >= 2) {
        // UE `RasterizeTri_Scanline`: skip empty bounding-box pixels on wide/diagonal slivers!
        float3 inv_dx = float3(
            (dx.x != 0.0) ? rcp(dx.x) : 0.0,
            (dx.y != 0.0) ? rcp(dx.y) : 0.0,
            (dx.z != 0.0) ? rcp(dx.z) : 0.0
        );
        for (int py = min_y; py <= max_y; ++py) {
            int x_lo = 0;
            int x_hi = span_x;
            bool empty = false;
            [unroll]
            for (int j = 0; j < 3; ++j) {
                if (dx[j] > 0.0) {
                    float f = clamp(-row[j] * inv_dx[j], -2.0, float(span_x + 2));
                    x_lo = max(x_lo, int(ceil(f)) - 1);
                } else if (dx[j] < 0.0) {
                    float f = clamp(-row[j] * inv_dx[j], -2.0, float(span_x + 2));
                    x_hi = min(x_hi, int(floor(f)) + 1);
                } else if (row[j] < 0.0) {
                    empty = true;
                }
            }
            if (!empty && x_lo <= x_hi) {
                float3 c = row + dx * float(x_lo);
                uint offset = uint(py) * scr_w;
                for (int lx = x_lo; lx <= x_hi; ++lx) {
                    if (all(c >= 0.0)) {
                        float depth = z2 + fma(c.x, dz.x, c.y * dz.y);
                        int px = min_x + lx;
                        if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                            bool rejected = submitVisibility<AUDIT>(vis64, offset + uint(px), packVis64(depth, vis_id));
                            if (AUDIT) {
                                ++covered;
                                lost += uint(rejected);
                            }
                        }
                    }
                    c += dx;
                }
            }
            row += dy;
        }
    } else {
        // UE `RasterizeTri_Rect`: tight inner loop for micro-triangles (`span_x <= 4`)!
        for (int py = min_y; py <= max_y; ++py) {
            float3 c = row;
            uint offset = uint(py) * scr_w;
            for (int px = min_x; px <= max_x; ++px) {
                if (all(c >= 0.0)) {
                    float depth = z2 + fma(c.x, dz.x, c.y * dz.y);
                    if (depth > 0.0 && depth <= 1.0 && hlodCovers(hlod, uint2(px, py))) {
                        bool rejected = submitVisibility<AUDIT>(vis64, offset + uint(px), packVis64(depth, vis_id));
                        if (AUDIT) {
                            ++covered;
                            lost += uint(rejected);
                        }
                    }
                }
                c += dx;
            }
            row += dy;
        }
    }
}

void rasterizeTri24_8_fast(
    uint64_t* vis64,
    uint scr_w,
    uint scr_h,
    float2 v0,
    float2 v1,
    float2 v2,
    float z0,
    float z1,
    float z2,
    bool two_sided,
    bool flip_winding,
    uint hlod,
    uint vis_id
) {
    uint d0 = 0u, d1 = 0u, d2 = 0u;
    rasterizeTri24_8<false>(
        vis64, scr_w, scr_h, v0, v1, v2, z0, z1, z2,
        two_sided, flip_winding, hlod, vis_id, d0, d1, d2
    );
}

#endif
