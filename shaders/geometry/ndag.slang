// Shared geometry traversal. Camera and light views have different projections,
// but must agree on the resident cut, material envelope and deformed geometry.
import core.common;

static const uint DAG_SIMPLE = 1u;
static const uint DAG_RETEST_INSTANCE = 2u;
static const uint DAG_RANGE_ROOT = 1u << 8u;
static const uint DAG_PART_SIMPLE = 1u << 10u;

struct DagPart {
    GpuClusterAsset asset;
    float4x4 model;      // render transform, including any assembly attachment
    float4x4 lod;        // shared by both sides of the same cut
    float scale;
    float lodScale;
    float cameraDetail;
    float inflate;
    uint material;
    uint meshFlags;
    bool simple;
};

bool simpleInstance(GpuDrawInstance inst, uint part) {
    return part == ASSEMBLY_PART_NONE && inst.skin_offset == 0xffffffffu &&
           !instHasPrevModel(inst);
}

// For a scaled rotation this is just the largest column length. Off-diagonal
// terms also bound shear in hierarchical transforms (row sums of the Gram matrix).
float extentScale(float4x4 m) {
    float3 a = float3(m[0][0],m[1][0],m[2][0]);
    float3 b = float3(m[0][1],m[1][1],m[2][1]);
    float3 c = float3(m[0][2],m[1][2],m[2][2]);
    float ab = abs(dot(a,b)), bc = abs(dot(b,c)), ac = abs(dot(a,c));
    return sqrt(max(1e-12,max(dot(a,a)+ab+ac,max(dot(b,b)+ab+bc,dot(c,c)+ac+bc))));
}

float materialEnvelope(GpuCamera cam, uint material, float scale) {
    float2 offset = ((GpuMaterial*)cam.cull_materials_bda)[material].displacement.xy;
    return offset.x + scale * offset.y;
}

// Dense, disconnected foliage has a high projected cost. Use a single
// continuous error factor for all nodes, groups and clusters of the instance.
// Distance to the local stem keeps the crown detailed when viewed from above.
float canopyDetail(GpuCamera cam, GpuDrawInstance inst, float4x4 model) {
    uint height = (inst.flags_and_skin >> INST_CANOPY_HEIGHT_SHIFT) & 255u;
    if (height == 0u) return 1.0;
    float3 root = float3(model[0][3],model[1][3],model[2][3]);
    float3 up = float3(model[0][1],model[1][1],model[2][1]);
    float invScale2 = rcp(max(dot(up,up),1e-12));
    float t = clamp(-dot(root,up)*invScale2,0.0,float(height));
    float distance = length(root + up*t)*sqrt(invScale2);
    // At long focal lengths a small set of trees fills the image. Retain
    // detail as the vertical footprint narrows below one metre per metre.
    float h = float(cam.screen_and_counts.y);
    float footprint = saturate(h / max(cameraFocalPixels(cam),1.0));
    float coarse = max(1.0, footprint * max(11.0, 12.5*h/1080.0));
    return rcp(lerp(1.0, coarse, smoothstep(10.0,60.0,distance)));
}

bool openPart(GpuCamera cam, GpuDrawInstance inst, uint64_t skins, uint part,
              bool simple, out DagPart d) {
    GpuMeshTableEntry mesh;
    d.simple = simple;
    if (simple) {
        d.model = instModelRel(inst,cam);
        d.lod = d.model;
        d.material = instMaterialIdx(inst);
        mesh = instMesh(inst,cam);
    } else {
        resolveAssemblyEffective(cam,inst,skins,part,mesh,d.material,d.model,d.lod);
    }
    if (mesh.cluster_asset_bda == 0) return false;
    d.meshFlags = mesh.mesh_flags;
    d.asset = *(GpuClusterAsset*)mesh.cluster_asset_bda;
    d.scale = extentScale(d.model);
    d.lodScale = part == ASSEMBLY_PART_NONE ? d.scale : extentScale(d.lod);
    d.cameraDetail = canopyDetail(cam,inst,d.lod);
    d.inflate = materialEnvelope(cam,d.material,d.scale);
    return d.asset.bvh_node_count > 0u;
}

// Lightweight cluster-part opener for `cluster_occlusion.slang`:
// skips the dead 64 B `GpuClusterAsset` pointer chase and defers the 40 B `GpuMeshTableEntry`
// load (`mesh_flags`) past frustum/sample/Hi-Z culling (all candidates already passed `openPart`).
void openClusterPart(GpuCamera cam, GpuDrawInstance inst, uint64_t skins, uint part,
                     bool simple, out DagPart d, out uint out_mesh_idx) {
    d = (DagPart)0;
    d.simple = simple;
    float4x4 base_model = instModelRel(inst, cam);
    if (simple || part == ASSEMBLY_PART_NONE || cam.assembly_transforms_bda == 0) {
        d.model = base_model;
        d.lod = base_model;
        d.material = instMaterialIdx(inst);
        out_mesh_idx = instMeshIdx(inst);
        d.scale = extentScale(d.model);
        d.lodScale = d.scale;
    } else {
        GpuAssemblyPart ap = ((GpuAssemblyPart*)cam.assembly_transforms_bda)[part];
        out_mesh_idx = ap.part_mesh_idx;
        d.material = ap.part_material_idx;
        float4x4 part_local = assemblyPartMat4(ap);
        d.lod = preciseMul4x4(base_model, part_local);
        uint skin_cnt = instSkinCount(inst);
        if (ap.parent_bone_idx != 0xFFFFFFFFu && hasSkinPalette(inst, skins)) {
            uint b = min(ap.parent_bone_idx, skin_cnt - 1u);
            float4x4 cur_bone = ((float4x4*)skins)[inst.skin_offset + b];
            d.model = preciseMul4x4(base_model, orthogonalizeMat4(preciseMul4x4(cur_bone, part_local)));
        } else {
            d.model = d.lod;
        }
        d.scale = extentScale(d.model);
        d.lodScale = extentScale(d.lod);
    }
    d.cameraDetail = canopyDetail(cam,inst,d.lod);
    d.inflate = materialEnvelope(cam,d.material,d.scale);
}

void previousPart(GpuCamera cam, inout GpuDrawInstance inst, uint64_t skins,
                  uint part, inout DagPart d) {
    if (d.simple) return;
    if (part == ASSEMBLY_PART_NONE) d.model = instPrevModelRel(inst,cam);
    else {
        uint material;
        float4x4 unused;
        float4 tint;
        resolveAssemblyEffectiveDual(cam,inst,skins,part,material,unused,d.model,tint);
    }
    inst.skin_offset = previousSkinOffset(inst);
    d.scale = extentScale(d.model);
    d.inflate = materialEnvelope(cam,d.material,d.scale);
}

bool historyValid(GpuCamera cam, GpuDrawInstance inst) {
    return (cam.camera_flags & CAMERA_FLAG_RESET_HISTORY) == 0u && !instMotionInvalid(inst);
}

// Min/max effective distance of the projected footprint. In the radial
// section of the view cone, the silhouette rays are tangent to the sphere.
// Clamp each ray to the section at the near plane if its contact is behind it.
float2 projectedEdgeScales(GpuCamera cam, float3 center, float radius) {
    if (cam.proj[3][3] >= 1.0) return 1.0.xx;
    float nearZ = cam.cull_limits.w;
    float z = -mul(cam.view,float4(center,1.0)).z;
    float r2 = radius*radius;
    float d2 = dot(center,center);
    float lateral = sqrt(max(0.0,d2-z*z));
    if (z + radius <= nearZ) return 0.0.xx;
    float tangent = sqrt(max(d2-r2,0.0));
    float2 cosines = (z*tangent + lateral*radius*float2(-1.0,1.0)) / max(d2,1e-12);
    float dz = nearZ - z;
    if (cosines.x*tangent < nearZ) {
        float width = sqrt(max(0.0,r2-dz*dz));
        float2 u = max(lateral + float2(width,-width),0.0);
        float2 clipped = nearZ*rsqrt(u*u + nearZ*nearZ);
        cosines.x = clipped.x;
        if (cosines.y*tangent < nearZ) cosines.y = clipped.y;
    }
    if (lateral*lateral + max(dz,0.0)*max(dz,0.0) <= r2) cosines.y = 1.0;
    return saturate(cosines)*max(float2(z-radius,z+radius),nearZ);
}

// Projected pixels per local unit at the nearest and farthest extent. Both
// adjacent cuts use the very same LOD transform, including attached parts.
float2 cameraScale(GpuCamera cam, DagPart d, float4 sphere) {
    float3 center = mul(d.lod,float4(sphere.xyz,1.0)).xyz;
    float2 distances = projectedEdgeScales(cam,center,sphere.w*d.lodScale);
    return d.cameraDetail*d.lodScale*cameraFocalPixels(cam) / max(distances,1e-6);
}

float cameraError(GpuCamera cam, DagPart d, float4 sphere, float error) {
    if (error >= 1e30) return 1e30;
    if (error <= 0.0) return 0.0;
    return error*cameraScale(cam,d,sphere).x;
}

GpuBvhNode dagNode(DagPart d, uint index) {
    return ((GpuBvhNode*)d.asset.bvh_bda)[index];
}
uint dagChild(GpuBvhNode parent, uint index, uint lane) {
    return bvhChildCount(parent) == 0u ? index : parent.first_child_or_group + lane;
}
uint dagNodeSlot(uint count, uint expansion, uint3 groupID, uint ordinal, out bool deep) {
    // A fused group consumes one root instead of eight. Spending seven spare
    // slots on each upgrade keeps the indirect group count monotonic.
    uint budget = min(count,expansion);
    uint capacity = budget*BVH_NODES_PER_WG;
    uint fused = (capacity-min(count,capacity))/(BVH_NODES_PER_WG-1u);
    uint group = groupID.x+MESH_ROW_GROUPS*groupID.y;
    deep = group < fused;
    return  deep ? group : fused+(group-fused)*BVH_NODES_PER_WG+ordinal/BVH_FANOUT;
}

// A leaf encountered at either level is consumed exactly once. Fanout is
// bounded by BVH_FANOUT, including unbalanced trees and one-node assets.
bool dagFrontier(DagPart d, uint parentIndex, GpuBvhNode parent, bool deep, bool adaptive,
                 uint ordinal, out uint index, out GpuBvhNode node) {
    index = parentIndex;
    node = parent;
    uint sub = ordinal % BVH_FANOUT;
    uint lane = deep ? ordinal / BVH_FANOUT : sub;
    // Dense queues still have eight lanes per input. Fill spare lanes with
    // disjoint small subtrees, using the map baked into the 80-byte node.
    uint map = parent.frontier;
    if (deep && map != 0u) {
        bool internal = (map & (1u << (24u+lane))) != 0u;
        if (!internal && sub != 0u) return false;
    } else if (adaptive && (map & 0x00ff0000u) != 0u) {
        if ((map & (1u << (8u+sub))) == 0u) return false;
        uint starts = map & ((2u << sub)-1u);
        lane = countbits(starts)-1u;
        sub -= firstbithigh(starts);
        deep = (map & (1u << (16u+lane))) != 0u;
    }
    if (lane>=max(bvhChildCount(parent),1u)) return false;
    index = dagChild(parent,parentIndex,lane);
    node = dagNode(d,index);
    if (deep) {
        uint nc = bvhChildCount(node);
        if (sub>=max(nc,1u)) return false;
        if (nc!=0u) {
            index = dagChild(node,index,sub);
            node = dagNode(d,index);
        }
    }
    return true;
}

bool openRange(uint3 groupID, uint ordinal, uint64_t buffer, uint count, out uint4 record) {
    uint index = (groupID.x+MESH_ROW_GROUPS*groupID.y)*(64u/DAG_RANGE_WIDTH)+ordinal/DAG_RANGE_WIDTH;
    record = 0u;
    if (index >= count) return false;
    record = ((uint4*)buffer)[index];
    uint lane = ordinal % DAG_RANGE_WIDTH;
    record.y += lane;
    return lane < (record.z & 255u);
}

bool residentGroup(DagPart d, uint index, out GpuClusterGroup group) {
    if (index >= d.asset.group_count) { group = (GpuClusterGroup)0; return false; }
    group = ((GpuClusterGroup*)d.asset.groups_bda)[index];
    return group.resident_page_cluster != PHYS_PAGE_INVALID;
}
// A whole leaf may be too coarse even at its far end. Reject it only if
// every replacement is resident. The flag is patched on both install and
// eviction, so reading it here also handles a partially resident group.
bool hasStreamingFallback(GpuCamera cam, GpuClusterGroup group) {
    uint packed = group.resident_page_cluster;
    uint64_t address = geomPageBda(cam,packed);
    GpuGeomPageHeader h = *(GpuGeomPageHeader*)address;
    GpuMeshlet* clusters = (GpuMeshlet*)(address + uint64_t(h.meshlets_off));
    uint start = geomPageLocalCluster(packed);
    for (uint i=0u; i<(group.count_and_page & 0xffffu); ++i)
        if ((clusters[start+i].flags & MESHLET_FLAG_STREAMING_LEAF)!=0u) return true;
    return false;
}
bool selectCluster(GpuMeshlet m, bool finer) {
    return !finer || (m.flags & MESHLET_FLAG_STREAMING_LEAF) != 0u;
}
void visibleClusterPage(GpuCamera cam, uint asset, uint packed, GpuMeshlet m,
                        bool finer, float priority, bool shadow) {
    markGeomPageUsed(cam,packed);
    if (finer) emitGeomPageRequest(cam,asset,m.flags>>16u,priority,shadow);
}

void unionBone(float4x4 skin, float3 center, float3 extent,
               inout float3 lo, inout float3 hi) {
    float3 c = mul(skin,float4(center,1.0)).xyz;
    float3 e = transformAabbExtent(skin,extent);
    lo = min(lo,c-e);
    hi = max(hi,c+e);
}
float4 transformBounds(DagPart d, float3 lo, float3 hi) {
    return float4(mul(d.model,float4((lo+hi)*0.5,1.0)).xyz,
                  length((hi-lo)*0.5)*d.scale + d.inflate);
}
float4 rigidBounds(DagPart d, float4 sphere) {
    return float4(mul(d.model,float4(sphere.xyz,1.0)).xyz,sphere.w*d.scale + d.inflate);
}

float4 nodeBounds(DagPart d, GpuDrawInstance inst, uint64_t matrices, GpuBvhNode n) {
    if (d.simple || !hasSkinPalette(inst,matrices)) return rigidBounds(d,bvhBoundsSphere(n));
    float4x4* bones = ((float4x4*)matrices) + inst.skin_offset;
    uint count = instSkinCount(inst);
    // Joint masks say which joints move vertices, not whether *all* vertices
    // have weights. Skinning leaves zero-weight vertices in their bind pose.
    float3 lo = n.box_center-n.box_extent, hi = n.box_center+n.box_extent;
    // A larger rig can have missing influences even with a non-zero mask.
    if (count > 12u || n.bone_mask == 0u) {
        for (uint i=0u; i<count; ++i)
            unionBone(bones[i],n.box_center,n.box_extent,lo,hi);
    } else {
        uint mask = n.bone_mask;
        while (mask != 0u) {
            uint index = min(firstbitlow(mask),count-1u);
            mask &= mask-1u;
            unionBone(bones[index],n.box_center,n.box_extent,lo,hi);
        }
    }
    return transformBounds(d,lo,hi);
}

float4 clusterBounds(DagPart d, GpuDrawInstance inst, uint64_t matrices,
                     uint64_t page, GpuGeomPageHeader hdr, GpuMeshlet m, out float brickDiameter) {
    bool voxel = (m.flags & MESHLET_FLAG_VOXEL_BRICKS) != 0u;
    uint mask = (m.flags & 0xffffu) >> DAG_BRICK_JOINT_SHIFT;
    GpuVoxelBrick* bricks = (GpuVoxelBrick*)(page + uint64_t(hdr.bricks_off));
    uint m_voff = meshletVertexOffset(m);
    uint m_vcnt = meshletVertexCount(m);
    uint m_bi_off = meshletBoneInfOffset(m);
    uint m_bi_cnt = meshletBoneInfCount(m);
    brickDiameter = 1e30;
    if (d.simple || !hasSkinPalette(inst,matrices)) {
        if (voxel && mask!=0u)
            brickDiameter = d.scale * (4.0 * 1.73205081) * bricks[m_voff].origin_size.w;
        return rigidBounds(d,meshletBoundsSphere(m));
    }
    float4x4* bones = ((float4x4*)matrices) + inst.skin_offset;
    uint count = instSkinCount(inst);
    float3 lo = 1e25, hi = -1e25;
    if (voxel) {
        // The runtime page carries all dominant joints, not the top four
        // aggregate weights. Bounding the complete occupied box for each
        // joint encloses every brick, even when different joints diverge.
        if (mask!=0u) {
            float diagonal2 = 0.0;
            while (mask!=0u) {
                float4x4 skin = bones[min(firstbitlow(mask),count-1u)];
                mask &= mask-1u;
                unionBone(skin,m.box_center,m.box_extent,lo,hi);
                float3 axes = transformAabbExtent(skin,1.0.xxx);
                diagonal2 = max(diagonal2,dot(axes,axes));
            }
            brickDiameter = d.scale * 4.0 * bricks[m_voff].origin_size.w * sqrt(diagonal2);
        } else {
            // Heterogeneous bricks or a wider rig: bound each brick. Only the
            // complete projected cluster can qualify this range for software.
            for (uint k=0u; k<m_vcnt; ++k) {
                GpuVoxelBrick b = bricks[m_voff+k];
                float3 radius = 2.0*b.origin_size.w;
                unionBone(bones[min(brickJointIdx(b),count-1u)],b.origin_size.xyz+radius,radius,lo,hi);
            }
        }
    } else if (hdr.skin_verts_off == 0u) {
        // A rigid assembly part already contains the parent joint in d.model.
        return rigidBounds(d,meshletBoundsSphere(m));
    } else {
        // The joint list omits the identity contribution of rigid vertices.
        lo = m.box_center-m.box_extent;
        hi = m.box_center+m.box_extent;
        if (hdr.bone_inf_off == 0u || m_bi_cnt == 0u ||
            (count > 12u && m_bi_cnt >= 12u)) {
            for (uint i=0u; i<count; ++i) unionBone(bones[i],m.box_center,m.box_extent,lo,hi);
        } else {
            uint* influences = (uint*)(page+uint64_t(hdr.bone_inf_off));
            for (uint i=0u; i<m_bi_cnt; ++i) {
                uint bone = influences[m_bi_off+i] >> 8u;
                unionBone(bones[min(bone,count-1u)],m.box_center,m.box_extent,lo,hi);
            }
        }
    }
    return transformBounds(d,lo,hi);
}

// Historical and shadow bounds have no raster-routing decision.
float4 clusterBounds(DagPart d, GpuDrawInstance inst, uint64_t matrices,
                     uint64_t page, GpuGeomPageHeader hdr, GpuMeshlet m) {
    float unused;
    return clusterBounds(d,inst,matrices,page,hdr,m,unused);
}

uint dagGroupCount(uint n, uint expansion, bool nodes) {
    if (n == 0u) return 0u;
    if (nodes) {
        uint wide = (n + BVH_NODES_PER_WG - 1u) / BVH_NODES_PER_WG;
        return clamp(expansion, wide, n);
    }
    const uint records = 64u / DAG_RANGE_WIDTH;
    return (n + records - 1u) / records;
}

// Wave-coalesced queue publication with delta-gated indirect-arg updates (eliminates redundant
// per-wave `InterlockedMax` writes on `args[word+0..2]` whenever grid dimensions do not grow).
uint reserveDag(uint* args, uint word, uint count, uint limit, uint expansion, bool nodes) {
    uint total = WaveActiveSum(count);
    uint prefix = WavePrefixSum(count);
    uint base = 0u;
    if (WaveIsFirstLane() && total > 0u) {
        InterlockedAdd(args[word+3u],total,base);
        uint accepted = min(limit,base+total);
        if (base < accepted) {
            uint old_groups = dagGroupCount(base, expansion, nodes);
            uint new_groups = dagGroupCount(accepted, expansion, nodes);
            growGridIndirect(args + word, old_groups, new_groups);
        }
        if (base+total > limit) {
            uint stat = word >= CARGS_DAG_SHADOW_NODES ? CARGS_STAT_SHADOW_SPILL : CARGS_STAT_QUEUE_OVERFLOW;
            InterlockedAdd(args[stat],base+total-max(base,limit));
        }
    }
    return WaveReadLaneFirst(base)+prefix;
}

void queueNode(uint* args, uint word, uint64_t dst, uint4 job, uint limit, uint expansion) {
    uint slot = reserveDag(args,word,1u,limit,expansion,true);
    if (slot < limit) ((uint4*)dst)[slot] = job;
}

void queueRange(uint* args, uint word, uint64_t dst, uint limit,
                uint instance, uint part, uint packed, uint count, uint flags) {
    uint slots = (count+DAG_RANGE_WIDTH-1u)/DAG_RANGE_WIDTH;
    uint base = reserveDag(args,word,slots,limit,0u,false);
    for (uint i=0u; i<slots && base+i<limit; ++i) {
        uint start = i*DAG_RANGE_WIDTH;
        ((uint4*)dst)[base+i] = uint4(instance,packed+start,flags | min(count-start,DAG_RANGE_WIDTH),part);
    }
    if (word == CARGS_DAG_SHADOW_RANGES) return;
    uint clusters = WaveActiveSum(count);
    uint groups = WaveActiveCountBits(true);
    if (WaveIsFirstLane()) {
        InterlockedAdd(args[CARGS_STAT_RANGE_CLUSTERS],clusters);
        InterlockedAdd(args[CARGS_STAT_GROUPS_SELECTED],groups);
    }
}

void queueRoot(uint* args, uint word, uint64_t dst, uint limit,
               uint instance, uint part, DagPart d) {
    uint end = min(d.asset.root_group_start+d.asset.root_group_count,d.asset.group_count);
    uint flags = DAG_RANGE_ROOT | (d.simple ? DAG_PART_SIMPLE : 0u);
    uint packed_buf[4];
    uint count_buf[4];
    uint cached = 0u;
    uint batch_slots = 0u;
    uint batch_clusters = 0u;
    uint i = d.asset.root_group_start;
    for (; i < end && cached < 4u; ++i) {
        GpuClusterGroup group;
        if (!residentGroup(d, i, group)) continue;
        uint cnt = group.count_and_page & 0xffffu;
        packed_buf[cached] = group.resident_page_cluster;
        count_buf[cached] = cnt;
        batch_slots += (cnt + DAG_RANGE_WIDTH - 1u) / DAG_RANGE_WIDTH;
        batch_clusters += cnt;
        ++cached;
    }
    uint base = reserveDag(args, word, batch_slots, limit, 0u, false);
    uint cursor = base;
    for (uint k = 0u; k < cached; ++k) {
        uint cnt = count_buf[k];
        uint slots = (cnt + DAG_RANGE_WIDTH - 1u) / DAG_RANGE_WIDTH;
        uint p = packed_buf[k];
        for (uint s = 0u; s < slots && cursor < limit; ++s) {
            uint start = s * DAG_RANGE_WIDTH;
            ((uint4*)dst)[cursor++] = uint4(instance, p + start, flags | min(cnt - start, DAG_RANGE_WIDTH), part);
        }
    }
    if (word != CARGS_DAG_SHADOW_RANGES) {
        uint w_clusters = WaveActiveSum(batch_clusters);
        uint w_groups = WaveActiveSum(cached);
        if (WaveIsFirstLane()) {
            if (w_clusters > 0u) InterlockedAdd(args[CARGS_STAT_RANGE_CLUSTERS], w_clusters);
            if (w_groups > 0u) InterlockedAdd(args[CARGS_STAT_GROUPS_SELECTED], w_groups);
        }
    }
    uint total = batch_clusters;
    for (; i < end; ++i) {
        GpuClusterGroup group;
        if (!residentGroup(d, i, group)) continue;
        uint cnt = group.count_and_page & 0xffffu;
        queueRange(args, word, dst, limit, instance, part, group.resident_page_cluster, cnt, flags);
        total += cnt;
    }
    uint n = WaveActiveSum(total);
    if (WaveIsFirstLane() && n > 0u) InterlockedAdd(args[CARGS_STAT_ROOT_EARLY_TERM_CLUSTERS], n);
}

// Reduce actual deformed root bounds. Cells are rebuilt with the current slots
// and transforms, so neither a streamed replacement nor a rebase needs a refit.
float4 waveBounds(float4 sphere) {
    float3 lo = WaveActiveMin(sphere.xyz-sphere.w);
    float3 hi = WaveActiveMax(sphere.xyz+sphere.w);
    return float4((lo+hi)*0.5,length(hi-lo)*0.5);
}

bool rootCut(GpuCamera cam, DagPart d, GpuBvhNode root) {
    return d.asset.root_group_count > 0u &&
        cameraError(cam,d,root.lod_sphere,d.asset.root_max_error) <= cam.cull_limits.x;
}

bool sphereInView(GpuCamera cam, float4 sphere) {
    return sphereVisibleFrustum(cam,sphere.xyz,sphere.w);
}

struct DagHiZ {
    uint64_t address;
    uint width;
    uint height;
    uint footer;
};
bool dagOccluded(GpuCamera cam, DagHiZ hiz, float4 sphere, bool history) {
    return sphereOccludedByHiZ(cam,hiz.address,hiz.width,hiz.height,hiz.footer,
                               sphere.xyz,sphere.w,history);
}
