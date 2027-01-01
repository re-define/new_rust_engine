// One lane per cluster within a compact candidate range. Streaming requests
// are emitted only after this view accepts the resident replacement.
import core.common;
import geometry.ndag;

struct ClusterOccPush {
    uint64_t camera_bda;            // 0
    uint64_t instances_bda;         // 8
    uint64_t skin_mats_bda;         // 16
    uint64_t in_candidates_bda;     // 24
    uint64_t out_deferred_bda;      // 32
    uint64_t out_vis_tri_bda;       // 40 (HW mesh-shader triangle clusters)
    uint64_t out_soft_tri_bda;      // 48 (compute raster jobs)
    uint64_t out_vis_brick_bda;     // 56 (unsorted HW brick jobs, tagged with depth_bucket << 24)
    uint64_t out_soft_brick_bda;    // 64 (unsorted SW brick jobs, tagged with depth_bucket << 24)
    uint64_t hiz_bda;               // 72
    uint64_t cluster_args_bda;
    uint64_t depth_buckets_bda;     // 88 (uint[256]: 4 blocks × 64 buckets!)
    uint64_t materials_bda;         // 96 (check alpha_cutoff before SW micro-tri routing!)
    uint hiz_width;                 // 104
    uint hiz_height;                // 108
    uint hiz_footer_offset;         // 112
    uint max_ranges;               // 116
    uint max_vis_brick;             // 120
    uint pass_and_soft_cap;         // 124 (bit 0: pass_mode, bits 1..31: max_soft_brick) -> exact 128B!
};

[[vk::push_constant]] ConstantBuffer<ClusterOccPush> pc;

// Every lane in the wave must use the same indirect record. Its fourth word
// retains uncapped demand for diagnostics. Publish and count accepted jobs only.
uint reserveTriangles(uint* args, uint word, bool active, bool main, bool software, uint limit) {
    uint count = WaveActiveCountBits(active);
    uint offset = WavePrefixCountBits(active);
    uint base = 0u;
    if (WaveIsFirstLane() && count != 0u) {
        InterlockedAdd(args[word+3u], count, base);
        uint accepted = min(count, limit - min(base, limit));
        if (accepted != 0u) {
            growGridIndirect(args + word, base, base + accepted);
            if (main) InterlockedAdd(args[CARGS_STAT_TRI_CLUSTERS_P1], accepted);
            if (software) InterlockedAdd(args[CARGS_STAT_SW_TRI_CLUSTERS], accepted);
        }
        if (accepted != count) InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], count - accepted);
    }
    return WaveReadLaneFirst(base) + offset;
}

// Upper half `[DAG_TRI_LIMIT/2 .. DAG_TRI_LIMIT)` is shared by two-sided opaque (growing up)
// and alpha-masked/HLOD clusters (growing down). Grant at most `DAG_TRI_LIMIT/2` tickets total.
bool admitUpperHalf(uint* args, bool active, bool main) {
    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint count = WaveActiveCountBits(active);
    uint offset = WavePrefixCountBits(active);
    uint base = 0u;
    if (WaveIsFirstLane() && count != 0u) {
        InterlockedAdd(args[main ? CARGS_STAT_HW_DEMAND_P1 : CARGS_STAT_HW_DEMAND_P2], count, base);
        uint accepted = min(count, half_limit - min(base, half_limit));
        if (count != accepted) InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], count - accepted);
    }
    uint first = WaveReadLaneFirst(base);
    return active && first + offset < half_limit;
}

// Dispatch-uniform Hi-Z footer and NPOT mip table hoisted once per 64-thread workgroup.
groupshared HiZUniformHeader sHiZ;
groupshared uint2            sHiZMip[16];

bool occludedByHiZFast(GpuCamera cam, float4 sphere) {
    if (sHiZ.valid == 0u || sphere.w > 92.0 || length(sphere.xyz) < (sphere.w + 4.5)) return false;
    uint2 a, b;
    float nearest_z;
    if (!projectHiZSphereRect(
        sHiZ.vp, sphere.xyz + sHiZ.rebase_delta, sphere.w,
        uint2(pc.hiz_width, pc.hiz_height),
        0.5 * float2(cam.screen_and_counts.xy),
        a, b, nearest_z
    )) {
        return false;
    }
    uint mip = hizMipForRect(a, b, sHiZ.max_mip);
    a >>= mip;
    b >>= mip;
    uint2 mi = sHiZMip[mip];
    float farthest = hizFetch4Tap((float*)pc.hiz_bda, mi.x, mi.y, a, b);
    return (nearest_z + 0.000012) < farthest;
}

[shader("compute")]
[numthreads(64,1,1)]
void cs_main(uint3 groupID : SV_GroupID, uint ordinal : SV_GroupIndex) {
    uint pass_mode = pc.pass_and_soft_cap & 1u;
    uint max_soft_brick = pc.pass_and_soft_cap >> 1u;
    bool main = pass_mode == 0u;
    GpuCamera cam = *(GpuCamera*)pc.camera_bda;
    if (ordinal == 0u) {
        sHiZ = loadHiZUniformHeader(
            cam, pc.hiz_bda, pc.hiz_width, pc.hiz_height, pc.hiz_footer_offset, main
        );
        if (sHiZ.valid != 0u) {
            uint2 sz = uint2(pc.hiz_width, pc.hiz_height);
            uint off = 0u;
            for (uint m = 0u; m < 16u; ++m) {
                sHiZMip[m] = uint2(off, sz.x);
                off += sz.x * sz.y;
                if (sz.x == 1u && sz.y == 1u) break;
                sz = (sz + 1u) >> 1u;
            }
        }
    }
    GroupMemoryBarrierWithGroupSync();

    uint* args = (uint*)pc.cluster_args_bda;
    uint count = min(args[(main ? CARGS_CAND_PASS1 : CARGS_CAND_PASS2)+3u],pc.max_ranges);
    uint4 record;
    if (!openRange(groupID,ordinal,pc.in_candidates_bda,count,record)) return;
    uint inst_idx = record.x;
    uint meshlet_idx = record.y;
    uint part_slot = record.w;
    GpuDrawInstance inst = ((GpuDrawInstance*)pc.instances_bda)[inst_idx];
    DagPart d;
    uint eff_mesh_idx;
    openClusterPart(cam,inst,pc.skin_mats_bda,part_slot,(record.z & DAG_PART_SIMPLE)!=0u,d,eff_mesh_idx);
    uint64_t page_bda;
    GpuGeomPageHeader hdr;
    GpuMeshlet m;
    fetchPagedCluster(cam,meshlet_idx,page_bda,hdr,m);
    float error = (record.z & DAG_RANGE_ROOT)!=0u ? 0.0 :
        cameraError(cam,d,m.lod_sphere,m.cluster_error);
    bool finer = error>cam.cull_limits.x;
    if (!selectCluster(m,finer)) return;
    float brickDiameter;
    float4 bounds = clusterBounds(d,inst,pc.skin_mats_bda,page_bda,hdr,m,brickDiameter);
    if (!sphereInView(cam,bounds)) return;

    // Early pixel-center subpixel rejection BEFORE Hi-Z reads when residency feedback is not needed!
    ClusterProjection projection = projectCluster(cam,bounds,d.simple && d.inflate==0,
                                                  (float3x3)d.model,m.box_extent);
    if (!finer && (cam.culling_flags & DAG_CULL_CLUSTER_SAMPLES)!=0u && !projection.touchesSample) return;

    if ((cam.culling_flags & DAG_CULL_CLUSTER_HIZ)!=0u && (!main || historyValid(cam,inst))) {
        float4 tested = bounds;
        if (main && !d.simple && (instHasPrevModel(inst) || inst.skin_offset != 0xffffffffu)) {
            DagPart old = d;
            GpuDrawInstance prior = inst;
            previousPart(cam,prior,pc.skin_mats_bda,part_slot,old);
            tested = clusterBounds(old,prior,pc.skin_mats_bda,page_bda,hdr,m);
        }
        if (occludedByHiZFast(cam, tested)) {
            if (main) {
                uint slot = reserveDag(args,CARGS_CAND_PASS2,1u,pc.max_ranges,0u,false);
                if (slot < pc.max_ranges) {
                    ((uint4*)pc.out_deferred_bda)[slot] =
                       uint4(inst_idx,meshlet_idx,(record.z & ~255u) | 1u,part_slot);
                }
                uint n = WaveActiveCountBits(true);
                if (WaveIsFirstLane()) {
                    InterlockedAdd(args[CARGS_STAT_CLUSTERS_HIZ_CULLED],n);
                    InterlockedAdd(args[CARGS_STAT_RANGE_CLUSTERS],n);
                }
            }
            return;
        }
    }
    if (!main) {
        uint n = WaveActiveCountBits(true);
        if (WaveIsFirstLane()) InterlockedAdd(args[CARGS_STAT_CLUSTERS_RECOVERED],n);
    }
    float centerDepth = -mul(cam.view,float4(bounds.xyz,1.0)).z;
    float priority = 0.0;
    if (finer) {
        float scale = cameraFocalPixels(cam) / max(centerDepth,cam.cull_limits.w);
        priority = visiblePageScore(m.cluster_error*d.lodScale,bounds.w,scale);
    }
    visibleClusterPage(cam,hdr.runtime_asset_id,meshlet_idx,m,finer,priority,false);
    uint requested = WaveActiveCountBits(finer);
    if (WaveIsFirstLane() && requested > 0u) InterlockedAdd(args[CARGS_STAT_STREAM_REQUESTS],requested);
    uint eff_mat_idx = d.material;
    bool is_brick = (m.flags & MESHLET_FLAG_VOXEL_BRICKS)!=0u;
    bool is_tri = !is_brick;

    if ((cam.culling_flags & DAG_CULL_CLUSTER_SAMPLES)!=0u && !projection.touchesSample) return;
    float cluster_max_px=projection.extentPx;
    float pixelsPerUnit=projection.pixelsPerUnit;
    bool all_in_front=projection.inFront;

    // Near-plane intersections and masked materials always use hardware.
    // UE Nanite 3-bin split:
    //  1) Opaque single-sided -> `cluster_opaque` (`[earlydepthstencil]` + `CullMode::Back`, slots [0 .. half))
    //  2) Opaque two-sided    -> `cluster_opaque_twosided` (`[earlydepthstencil]` + `CullMode::None`, slots [half .. up))
    //  3) Masked / HLOD fade  -> `cluster_mesh` (Late-Z `coverage()` + `hlodCovers()`, slots [limit-1 .. down))
    bool has_alpha_cutout = false;
    bool wants_tess = false;
    bool two_sided = false;
    if (is_tri) {
        uint mesh_flags = ((GpuMeshTableEntry*)cam.mesh_table_bda)[eff_mesh_idx].mesh_flags;
        two_sided = (mesh_flags & MESH_FLAG_BACKFACE_CULLABLE) == 0u;
        if (pc.materials_bda != 0) {
            GpuMaterial* mat = &((GpuMaterial*)pc.materials_bda)[eff_mat_idx];
            has_alpha_cutout = (mat->pbr_params.z > 0.0);
            uint tflags = mat->extra_slots.w;
            two_sided = two_sided || (tflags & MAT_FLAG_DOUBLE_SIDED) != 0u;
            if ((tflags & (MAT_FLAG_TESSELLATE_DISPLACE | MAT_FLAG_TESSELLATE_PN)) != 0u
                && !has_alpha_cutout
                && pc.out_soft_tri_bda != 0
                && cam.tess_offsets_bda != 0)
            {
                wants_tess = true;
                // Pure displacement without PN smoothing fades smoothly to zero beyond 2*LowTessDistance.
                float fade_px = mat->tess_params.z;
                if ((tflags & MAT_FLAG_TESSELLATE_PN) == 0u && fade_px > 0.0 && all_in_front) {
                    float max_disp = max(d.inflate, 0.02);
                    float low_tess_dist = (max_disp * cameraFocalPixels(cam)) / fade_px;
                    if ((centerDepth - bounds.w) > low_tess_dist * 2.0) {
                        wants_tess = false;
                    }
                }
            }
        }
    }
    bool is_soft_tri = is_tri && !wants_tess && all_in_front && (pc.out_soft_tri_bda != 0)
        && fitsMicroTriangleBudget(m.flags, cluster_max_px, cam.cull_limits.y, has_alpha_cutout,
                                   !d.simple && hasSkinPalette(inst,pc.skin_mats_bda));
    bool hw_tri = is_tri && !is_soft_tri && !wants_tess;
    bool masked = has_alpha_cutout || hlodMask(inst)!=0u;
    bool hw_single = hw_tri && !masked && !two_sided;
    bool hw_upper = admitUpperHalf(args, hw_tri && (masked || two_sided), main);
    bool hw_twosided = hw_upper && !masked;
    bool hw_masked = hw_upper && masked;

    uint half_limit = DAG_TRI_LIMIT >> 1u;
    uint single_slot = reserveTriangles(args, main ? CARGS_HW_TRI_PASS1 : CARGS_HW_TRI_PASS2,
                                        hw_single, main, false, half_limit);
    uint two_slot = reserveTriangles(args, main ? CARGS_HW_TWOSIDED_PASS1 : CARGS_HW_TWOSIDED_PASS2,
                                     hw_twosided, main, false, half_limit);
    uint mask_slot = reserveTriangles(args, main ? CARGS_HW_COVERAGE_PASS1 : CARGS_HW_COVERAGE_PASS2,
                                      hw_masked, main, false, half_limit);
    uint sw_slot = reserveTriangles(args, main ? CARGS_SW_TRI_PASS1 : CARGS_SW_TRI_PASS2,
                                    is_soft_tri, main, true, half_limit);
    uint tess_slot = reserveTriangles(args, main ? CARGS_TESS_CLUSTER_PASS1 : CARGS_TESS_CLUSTER_PASS2,
                                      wants_tess, main, false, half_limit);
    uint tess_wave = WaveActiveCountBits(wants_tess && tess_slot < half_limit);
    if (WaveIsFirstLane() && tess_wave > 0u) {
        InterlockedAdd(args[CARGS_STAT_TESS_CLUSTERS], tess_wave);
    }

    uint slot = wants_tess ? (DAG_TRI_LIMIT - 1u - tess_slot)
              : (is_soft_tri ? sw_slot
              : (hw_masked ? (DAG_TRI_LIMIT - 1u - mask_slot)
              : (hw_twosided ? (half_limit + two_slot) : single_slot)));
    bool emitted_tri = wants_tess ? (tess_slot < half_limit)
                     : (is_soft_tri ? (sw_slot < half_limit)
                     : (hw_single ? (single_slot < half_limit)
                     : (hw_twosided || hw_masked)));
    if (emitted_tri) {
        uint64_t dst = (is_soft_tri || wants_tess) ? pc.out_soft_tri_bda : pc.out_vis_tri_bda;
        ((uint2*)dst)[slot] = packTriangleJob(inst_idx, meshlet_idx, 0u, part_slot);
    }
    uint submitted = WaveActiveSum(emitted_tri ? meshletTriangleCount(m) : 0u);
    if (WaveIsFirstLane() && submitted != 0u) InterlockedAdd(args[CARGS_STAT_MAIN_TRIS], submitted);

    // Bucket voxel jobs by depth before front-to-back rasterization (wave-coalesced queue & stats atomics).
    uint vc_cnt = WaveActiveCountBits(is_brick);
    if (WaveIsFirstLane() && vc_cnt > 0u) {
        uint dummy;
        InterlockedAdd(args[CARGS_STAT_VOXEL_CLUSTERS], vc_cnt, dummy);
    }

    uint brick_count = is_brick ? meshletVertexCount(m) : 0u;
    float max_brick_px = is_brick ? min(cluster_max_px, brickDiameter * pixelsPerUnit) : 0.0;
    uint depth_bucket = is_brick ? depthToBucket(max(centerDepth, 0.5)) : 0u;
    uint* depth_buckets = (uint*)pc.depth_buckets_bda;
    uint sw_block = (pass_mode == 0u) ? 0u : (2u * DEPTH_BUCKET_COUNT);
    uint hw_block = (pass_mode == 0u) ? DEPTH_BUCKET_COUNT : (3u * DEPTH_BUCKET_COUNT);

    // Conservative bound: `max_brick_px <= 14.0` guarantees EVERY brick fits strictly inside
    // `brick_soft_rast.slang`'s 31×31 approximate-divide window with ZERO pixel clipping!
    bool sw_brick = is_brick && all_in_front && cam.cull_limits.z > 0.0
        && max_brick_px <= cam.cull_limits.z && pc.out_soft_brick_bda != 0;
    bool hw_brick = is_brick && !sw_brick;

    uint sw_cnt = sw_brick ? brick_count : 0u;
    uint sw_total = WaveActiveSum(sw_cnt);
    if (sw_total > 0u) {
        uint sw_args_base = (pass_mode == 0u) ? CARGS_SW_BRICK_PASS1 : CARGS_SW_BRICK_PASS2;
        uint sw_pref = WavePrefixSum(sw_cnt);
        uint sw_base = 0u;
        if (WaveIsFirstLane()) {
            InterlockedAdd(args[sw_args_base + 3u], sw_total, sw_base);
            uint accepted = min(sw_total, max_soft_brick - min(sw_base, max_soft_brick));
            if (accepted < sw_total) InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], sw_total - accepted);
            if (accepted > 0u) {
                growBrickIndirect(args + sw_args_base, sw_base, sw_base + accepted);
                uint dummy;
                InterlockedAdd(args[CARGS_STAT_SW_BRICKS], accepted, dummy);
            }
        }
        sw_base = WaveReadLaneFirst(sw_base);
        if (sw_brick) {
            uint sbase = sw_base + sw_pref;
            uint4* sw_out = (uint4*)pc.out_soft_brick_bda;
            uint emitted = min(brick_count, max_soft_brick - min(sbase, max_soft_brick));
            for (uint bi = 0u; bi < emitted; ++bi) {
                sw_out[sbase + bi] = uint4(inst_idx, meshlet_idx, bi | (depth_bucket << 24u), part_slot);
            }
            if (emitted > 0u) {
                for (;;) {
                    uint b = WaveReadLaneFirst(depth_bucket);
                    if (depth_bucket == b) {
                        uint bsum = WaveActiveSum(emitted);
                        if (WaveIsFirstLane()) {
                            uint dummy;
                            InterlockedAdd(depth_buckets[sw_block + b], bsum, dummy);
                        }
                        break;
                    }
                }
            }
        }
    }

    uint span = hardwareBrickSpan(m);
    uint hw_wg = hw_brick ? ((brick_count + span - 1u) / span) : 0u;
    uint hw_wg_total = WaveActiveSum(hw_wg);
    if (hw_wg_total > 0u) {
        uint brick_args_base = (pass_mode == 0u) ? CARGS_HW_BRICK_PASS1 : CARGS_HW_BRICK_PASS2;
        uint hw_scat_args = (pass_mode == 0u) ? CARGS_HW_BRICK_SCATTER_P1 : CARGS_HW_BRICK_SCATTER_P2;
        uint hw_pref = WavePrefixSum(hw_wg);
        uint hw_bricks_total = WaveActiveSum(hw_brick ? brick_count : 0u);
        uint hw_base = 0u;
        if (WaveIsFirstLane()) {
            InterlockedAdd(args[brick_args_base + 3u], hw_wg_total, hw_base);
            uint accepted = min(hw_wg_total, pc.max_vis_brick - min(hw_base, pc.max_vis_brick));
            if (accepted < hw_wg_total) InterlockedAdd(args[CARGS_STAT_QUEUE_OVERFLOW], hw_wg_total - accepted);
            if (accepted > 0u) {
                uint end = hw_base + accepted;
                growGridIndirect(args + brick_args_base, hw_base, end);
                uint dummy;
                InterlockedAdd(args[hw_scat_args + 3u], accepted, dummy);
                growBrickIndirect(args + hw_scat_args, hw_base, end);
                InterlockedAdd(args[CARGS_STAT_HW_BRICKS], hw_bricks_total, dummy);
            }
        }
        hw_base = WaveReadLaneFirst(hw_base);
        if (hw_brick) {
            uint bslot = hw_base + hw_pref;
            uint4* brick_out = (uint4*)pc.out_vis_brick_bda;
            uint emitted_wg = min(hw_wg, pc.max_vis_brick - min(bslot, pc.max_vis_brick));
            for (uint g = 0u; g < emitted_wg; ++g) {
                brick_out[bslot + g] = uint4(inst_idx, meshlet_idx, (g * span) | (depth_bucket << 24u), part_slot);
            }
            if (emitted_wg > 0u) {
                for (;;) {
                    uint b = WaveReadLaneFirst(depth_bucket);
                    if (depth_bucket == b) {
                        uint bsum = WaveActiveSum(emitted_wg);
                        if (WaveIsFirstLane()) {
                            uint dummy;
                            InterlockedAdd(depth_buckets[hw_block + b], bsum, dummy);
                        }
                        break;
                    }
                }
            }
        }
    }
}
