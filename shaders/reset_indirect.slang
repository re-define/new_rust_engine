// Zero up to four 16-byte indirect dispatch queue headers directly in Compute,
// avoiding Graphics-queue `vkCmdFillBuffer` (COMPUTE -> TRANSFER -> COMPUTE) pipeline flushes.
struct ResetIndirectPush {
    uint64_t addr0;
    uint64_t addr1;
    uint64_t addr2;
    uint64_t addr3;
};
[[vk::push_constant]] ConstantBuffer<ResetIndirectPush> pc;

[shader("compute")]
[numthreads(4, 1, 1)]
void cs_main(uint3 tid : SV_DispatchThreadID) {
    uint64_t dst = tid.x == 0u ? pc.addr0
                 : (tid.x == 1u ? pc.addr1
                 : (tid.x == 2u ? pc.addr2 : pc.addr3));
    if (dst != 0ull) {
        ((uint4*)dst)[0] = uint4(0u, 0u, 0u, 0u);
    }
}
