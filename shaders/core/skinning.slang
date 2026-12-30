import core.common;

// The visibility and shadow passes use the same four influences as material
// resolve. Keep the decoded weights for both poses when computing velocity.
bool loadSkinWeights(GpuDrawInstance inst, uint64_t matrices, uint64_t vertices,
                     uint index, out uint4 joints, out float4 weights) {
    joints = uint4(0u);
    weights = float4(0.0);
    if (!hasSkinPalette(inst, matrices) || vertices == 0) return false;

    unpackSkinVertex(vertices, index, joints, weights);
    float sum = weights.x + weights.y + weights.z + weights.w;
    if (sum <= 1e-4) return false;
    weights /= sum;
    joints = min(joints, uint4(instSkinCount(inst) - 1u));
    return true;
}

float4x4 blendedSkinMatrix(uint64_t matrices, uint offset, uint4 j, float4 w) {
    float4x4* skins = (float4x4*)matrices;
    float4x4 m = skins[offset + j.x] * w.x;
    if (w.y > 0.0) m += skins[offset + j.y] * w.y;
    if (w.z > 0.0) m += skins[offset + j.z] * w.z;
    if (w.w > 0.0) m += skins[offset + j.w] * w.w;
    return m;
}

float3 skinnedPosition(GpuDrawInstance inst, uint64_t matrices, uint64_t vertices,
                       uint index, float3 position) {
    uint4 j;
    float4 w;
    if (!loadSkinWeights(inst, matrices, vertices, index, j, w)) return position;
    float4x4 sm = blendedSkinMatrix(matrices, inst.skin_offset, j, w);
    return preciseMul4(sm, float4(position, 1.0)).xyz;
}

void skinPositionNormal(GpuDrawInstance inst, uint64_t matrices, uint64_t vertices,
                        uint index, inout float3 position, inout float3 normal) {
    uint4 j;
    float4 w;
    if (!loadSkinWeights(inst, matrices, vertices, index, j, w)) return;
    float4x4 sm = blendedSkinMatrix(matrices, inst.skin_offset, j, w);
    position = preciseMul4(sm, float4(position, 1.0)).xyz;
    normal = normalize(mul((float3x3)sm, normal));
}

// Each voxel brick is rigidly attached to a single joint within its assembly.
float4x4 brickModel(GpuDrawInstance inst, uint64_t matrices, uint offset,
                    uint joint, float4x4 model) {
    if (!hasSkinPalette(inst, matrices)) return model;
    uint j = min(joint, instSkinCount(inst) - 1u);
    return mul(model, ((float4x4*)matrices)[offset + j]);
}

float4x4 brickGridToWorld(GpuCamera cam, GpuDrawInstance inst, uint64_t matrices,
                          uint part, GpuVoxelBrick br, out float4x4 model) {
    GpuMeshTableEntry mesh;
    uint material;
    float4x4 lodModel;
    resolveAssemblyEffective(cam, inst, matrices, part, mesh, material, model, lodModel);
    // Rigid Nanite Assembly parts already carry their parent bone transform from `resolveAssemblyEffective`;
    // only non-assembly skinned instances apply per-brick joint skinning here.
    if (part == ASSEMBLY_PART_NONE) {
        model = brickModel(inst, matrices, inst.skin_offset, brickJointIdx(br), model);
    }

    float s = br.origin_size.w;
    float4x4 grid = float4x4(
        s, 0.0, 0.0, br.origin_size.x,
        0.0, s, 0.0, br.origin_size.y,
        0.0, 0.0, s, br.origin_size.z,
        0.0, 0.0, 0.0, 1.0
    );
    return mul(model, grid);
}

// Map perspective screen pixel rays `(px.x, px.y)` into local 4x4x4 voxel-brick grid coordinates.
void buildBrickScreenRays(
    float4x4 model,
    float4 origin_size,
    float3 inv0,
    float3 inv1,
    float3 inv3,
    float2 step_ndc,
    out float3 out_grid_eye,
    out float3 out_ray_x,
    out float3 out_ray_y,
    out float3 out_ray_center
) {
    float3x3 m3 = float3x3(
        model[0][0], model[0][1], model[0][2],
        model[1][0], model[1][1], model[1][2],
        model[2][0], model[2][1], model[2][2]
    );
    float3x3 to_local = invert3x3(m3);
    float3 m_trans = float3(model[0][3], model[1][3], model[2][3]);
    float s = origin_size.w;
    float3 rx = mul(to_local, inv0) / s;
    float3 ry = mul(to_local, inv1) / s;
    float3 rc = mul(to_local, inv3) / s;
    out_grid_eye = (mul(to_local, -m_trans) - origin_size.xyz) / s;
    out_ray_x = rx * step_ndc.x;
    out_ray_y = ry * step_ndc.y;
    out_ray_center = rc + rx * (0.5 * step_ndc.x - 1.0) + ry * (0.5 * step_ndc.y - 1.0);
}
