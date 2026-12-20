# NDAG 多级裁剪与软/硬融合光栅化（NDAG Culling & Rasterization）

> **覆盖层级**：[`engine-render-core`](./modules/engine-render-core.md)（$8\times 8\times 8$ 空间哈希粗剔除）$\to$ [`render-geometry`](./modules/render-geometry.md)（两趟 Reverse-Z Hi-Z、3 级 DAG 裁剪、HW Mesh Shader + SW 24.8 定点光栅 + 64 桶深度排序 SGGX 体素砖光栅）  
> **关联专题**：[统一遍历状态机](./traversal.md) · [连续 LOD（CLOD）](./clod.md) · [几何 / 材质 / 纹理管线](./geometry-material-texture.md) · [渲染管线全景](./rendering.md)

面对 `scene-afterlight` 高达 **175,481 个场景实例（14.43 亿源三角形）** 的超大规模几何负载，`NewRustEngine` 构建了从 CPU/GPU 边界的 **$8\times 8\times 8$ 分层空间哈希多视图粗剔除**、到 GPU 端**两趟零漏画 Reverse-Z Hi-Z 遮挡剔除**、**莫顿波前 $\to$ 8-Way BVH $\to$ 亚像素簇三级裁剪**，再到**硬件 `VK_EXT_mesh_shader` 与 24.8 定点软件光栅 / 深度分桶 3D DDA 体素砖光栅**协同写入单一 64 位 `vis64_buf` 的完整 GPU-Driven 可见性流水线。

---

## 1. 全链路裁剪与光栅拓扑

```mermaid
flowchart TD
    Sync["InstanceSync (128B 脏补丁) -> SpatialHashSceneIndex (8x8x8 多尺度空间哈希多视图粗剔除)"] --> P1Seed

    subgraph Pass1["Phase::Main (消费上一帧 HiZFinal)"]
        P1Seed["1. ClusterSeed (32-lane 莫顿波前联合包围球视锥/上帧Hi-Z + 根切面提前终止)"]
        P1Bvh["2. ClusterTraversal (8-Way BVH 最多8层单/双层融合遍历 + 节点级上帧 Hi-Z)"]
        P1Occ["3. ClusterOcclusion (4-lane 簇精裁 + 上帧 Hi-Z + 流送反馈 + 雅可比覆盖剔除 + 路由分流)"]
        P1Sort["4. DepthPrefix (64桶 Blelloch) -> SortSoftBricks & SortHardwareBricks (波前标量化重排)"]
        P1HW["5a. HardwareRaster (传统间接 + Mesh 不透明 [earlydepthstencil] / 覆盖测试 + HW 8砖/WG)"]
        P1SW["5b. SoftTriangles (24.8 定点 .precise()) || SoftBricks (64砖/WG 重分配 + 64槽队列 DDA)"]
        HiZMid["6. HiZMid (由本帧 Pass 1 vis64 归约最小深度金字塔)"]

        P1Seed --> P1Bvh --> P1Occ
        P1Seed -. "根提前终止" .-> P1Occ
        P1Occ --> P1Sort
        P1Occ --> P1HW
        P1Occ --> P1SW
        P1Sort --> P1HW
        P1Sort --> P1SW
        P1HW --> HiZMid
        P1SW --> HiZMid
    end

    subgraph Pass2["Phase::Recovery (消费本帧 HiZMid — 零漏画精确恢复)"]
        P2Bvh["1. ClusterRecovery (重测 Pass 1 延迟实例/节点 + BVH 续遍)"]
        P2Occ["2. ClusterRetest (重测 Pass 1 延迟簇 + 新产候选簇 -> 路由分流)"]
        P2Sort["3. RecoveryDepthPrefix -> RecoverySortSoft/HardwareBricks"]
        P2Rast["4. RecoveryHardwareRaster (LoadOp::Load) || RecoverySoftTriangles || RecoverySoftBricks"]
        HiZFinal["5. HiZFinal (最终最小深度 + 可选 nearest 最大深度金字塔)"]

        P2Bvh --> P2Occ --> P2Sort --> P2Rast --> HiZFinal
        P2Occ --> P2Rast
    end

    P1Seed -. "上帧被遮挡实例 -> bvh_deferred" .-> P2Bvh
    P1Bvh -. "上帧被遮挡节点 -> bvh_deferred" .-> P2Bvh
    P1Occ -. "上帧被遮挡簇 -> cluster_deferred" .-> P2Occ
    HiZMid --> P2Bvh
    HiZFinal --> Down["下游: render-material (Per-Pixel Shading Bins)"]
```

---

## 2. 分层 $8\times 8\times 8$ 空间哈希多视图粗剔除（`SpatialHashSceneIndex`）

参考 UE 5.10 `FSceneCulling`，[`crates/engine-render-core/src/gpu_scene/spatial_culling.rs`](../crates/engine-render-core/src/gpu_scene/spatial_culling.rs) 随 `InstanceSync` 脏补丁增量维护多尺度空间哈希索引，无需全量重建即可支持最多 **32 个并发视锥**（主相机 + 阴影/反射视图，`u32 active_view_mask`）的 $O(\text{visible chunks})$ 粗剔除：

1. **防跨格膨胀的幂次尺度层级**：基础尺度 $S_0 = 8.0\text{ m}$，包围球 $(\mathbf{c}, R)$ 仅归入满足直径 $2R \le S_\ell$ 的单一尺度层 $\ell$ 与整数格 $\mathbf{g}$：

$$
\ell = \operatorname{clamp}\!\left(\left\lceil \log_2\!\left(\max\!\left(\frac{2R}{S_0},\; 1\right)\right) \right\rceil,\; 0,\; 15\right), \qquad
S_\ell = S_0 \cdot 2^\ell, \qquad
\mathbf{g} = \left\lfloor \frac{\mathbf{c}}{S_\ell} \right\rfloor \in \mathbb{Z}^3
$$

2. **$8\times 8\times 8$ 父块与 64-bit `coarse_cell_mask`**：用欧几里得商余安全处理负坐标并生成 $4\times 4\times 4$ 子格位图，每 `InstanceChunk` 打包至多 64 实例（对齐 64-lane Wave）并编码为 **20 B `PackedChunkAttributes`**（`instance_offset: u32`、`count | level<<8 | flags<<16`、`cell_xyz: [i16; 3]`、分米量化 `half_extent_dm: [u16; 3]`）：

$$
\mathbf{b} = \operatorname{div\_euclid}(\mathbf{g}, 8), \qquad
\mathbf{l} = \left\lfloor \frac{\operatorname{rem\_euclid}(\mathbf{g}, 8)}{2} \right\rfloor \in \{0, 1, 2, 3\}^3, \qquad
\text{bit}(\mathbf{g}) = 1 \ll \bigl(l_x \mid (l_y \ll 2) \mid (l_z \ll 4)\bigr)
$$

3. **Gribb-Hartmann 6 平面 P-vertex 多视图剪枝**：提取列主序 $VP$ 行向量的 6 个归一化内向平面 $\Pi$，对每个 $8\times 8\times 8$ 块用最正顶点（P-vertex）一次测试全部活跃视图得 `block_mask`；仅当 `block_mask != 0` 且 `(block.coarse_mask & chunk.coarse_cell_mask) != 0` 时对命中视图子集测试子 Chunk，大幅削减非可见区域的 CPU/GPU 提交规模。

---

## 3. 两趟 Reverse-Z Hi-Z 遮挡剔除

### 3.1 保守最小深度金字塔与 `nearest` 最大深度金字塔

[`shaders/hiz_build.slang`](../shaders/hiz_build.slang) 以 $8\times 8$ 工作组从 `vis64_buf` 高 32 位解包 Reverse-Z 深度并逐级保守降采样（Mip 0 为半分辨率，支持奇数视口边界夹紧）：

$$
z_{\text{far}}^{(l)}(x, y) = \min_{dx,dy \in \{0,1\}} z_{\text{far}}^{(l-1)}\!\bigl(\min(2x+dx, W_{l-1}-1),\; \min(2y+dy, H_{l-1}-1)\bigr)
$$

在 Reverse-Z 下最小值即**最远深度**，保证遮挡判定严格保守；顶层 $1\times 1$ 纹素同时写入 20-float Footer（`view_proj[16]` + `camera_world_pos[3]` + 有效标志 `1.0`）。在 Pass 2 `HiZFinal` 中，当启用屏幕空间预追踪（`screen_first`）时同步在 `nearest_offset` 构建最大值金字塔 $z_{\text{near}}^{(l)} = \max z_{\text{near}}^{(l-1)}$ 供 MegaLights 与 GI 层次步进使用。

### 3.2 跨帧重投影与两趟恢复判定核

[`shaders/common.slang`](../shaders/common.slang) 中的 `sphereOccludedByHiZ` 统一服务传统网格实例、莫顿单元波、BVH 节点与候选簇：
- **Pass 1（`use_prev_rebase = true`）**：消费上帧 `HiZFinal` 及 Footer 中的 $(\mathbf{VP}^{(t-1)}, \mathbf{p}_{\text{cam}}^{(t-1)})$；对动态/蒙皮物体先经 `previousPart` 计算上帧包围球 $(\mathbf{c}_{\text{rel}}, r)$ 并执行相机平移基点重映射 $\mathbf{c}' = \mathbf{c}_{\text{rel}} + (\mathbf{p}_{\text{cam}}^{(t)} - \mathbf{p}_{\text{cam}}^{(t-1)})$；
- **Pass 2（`use_prev_rebase = false`）**：消费本帧 Pass 1 光栅生成的 `HiZMid` 与当前 $\mathbf{VP}^{(t)}$ 重测延迟队列。

取包围球外接立方体 8 角点投影，若任一角点满足 $\tilde{q}_w \le 0.05$ 或 $\tilde{q}_z \ge \tilde{q}_w$、或半径 $r > 92\text{ m}$、距相机 $< r + 4.5\text{ m}$、或 NDC 超出 $[-0.99, 0.99]$ 则保守放行；否则取 8 角点最近（最大）深度 $z_{\text{obj}} = \max_k (\tilde{q}_{k,z} / \tilde{q}_{k,w})$，在覆盖不超过 $2\times 2$ 纹素的最高金字塔层级采样最远遮挡深度 $z_{\text{hiz}}$，满足下式即判遮挡：

$$
z_{\text{obj}} + 1.2 \times 10^{-5} < z_{\text{hiz}}
$$

Pass 1 被遮挡对象绝不丢弃，分别写入 `deferred_occ_buf`、`bvh_deferred_buf`（保留单一被测节点切片或 `DAG_RETEST_INSTANCE` 根标志）与 `cluster_deferred_buf`，由 Pass 2 对 `HiZMid` 精确恢复，实现 **100% 零画面缺漏**。

---

## 4. 三级 DAG 裁剪与雅可比覆盖剔除

1. **莫顿单元波前裁剪与根提前终止（[`shaders/cluster_instances.slang`](../shaders/cluster_instances.slang)）**：32 线程（`DAG_CELL_WIDTH = 32`）读入按莫顿序排列的 DAG 实例，利用 `WaveActiveMin/Max` 合成整波联合包围球 `waveBounds`，由首通道做整波视锥拒绝与上帧 Hi-Z 批量推迟（在 Afterlight 30 帧中累计波前视锥拒绝 `415,219`、波前 Hi-Z 拒绝 `8,761`）。对满足 `rootCut` 阈值的远景实例跳过全部 BVH 遍历直接提交 `root_group`。
2. **8-Way BVH 自适应双层融合遍历（[`shaders/cluster_bvh.slang`](../shaders/cluster_bvh.slang)）**：支持至多 8 层间接乒乓遍历（详细调度机制见 [统一遍历状态机](./traversal.md)），对 12 骨以内蒙皮节点按 `bone_mask` 联合变换并集 AABB 叠加材质位移包络 $\text{inflate} = d_x + s \cdot d_y$，对非均匀缩放装配挂点用 Modified Gram-Schmidt 正交化（`orthogonalizeMat4`）。
3. **簇级精裁与透视雅可比覆盖剔除（[`shaders/cluster_occlusion.slang`](../shaders/cluster_occlusion.slang)）**：每线程处理 1 个候选簇（`DAG_RANGE_WIDTH = 4`），依次执行误差切割、视锥/Hi-Z 裁剪、流送保活与缺页反馈发射（刻意放在亚像素采样剔除**之前**以保证流送反馈不受 Halton 抖动影响）。随后 `projectCluster` 利用透视雅可比梯度 $\mathbf{g}_x = \mathbf{VP}_0 - p_x \mathbf{VP}_3$、$\mathbf{g}_y = \mathbf{VP}_1 - p_y \mathbf{VP}_3$ 与最小齐次分母 $w_{\min} = w - r\|\mathbf{VP}_3\|$ 计算紧凑屏幕触达半径 `reach`（刚体进一步与局部 OBB 投影求交）；若簇投影在任一轴完全落入相邻像素中心缝隙之间：

$$
\exists\,i \in \{x, y\}:\; \bigl|\operatorname{frac}(p_{\text{px}, i}) - 0.5\bigr| > \text{reach}_i + \frac{1}{64} + 2\times 10^{-6} S_i
$$

直接亚像素剔除，跳过后续一切光栅任务。

---

## 5. 硬光栅 Mesh Shader vs 24.8 定点软件光栅

### 5.1 三路动态分流与双端共享硬件队列

通过裁剪的三角形簇在 `cluster_occlusion.slang` 中动态分流：
- **SW 微三角形路由**：要求不透明（`alpha_cutoff == 0`）、整体在近平面前、屏幕跨度 $s_{\text{px}} \le \text{cull\_limits.y}$（默认 `64.0 px`，可经 `--sw-triangle-px` 调节），且结合离线烘焙的 14 位斜细工作量提示 `f_footprint` 满足 `fitsMicroTriangleBudget`：

$$
W_{\text{box}} = s_{\text{px}}^2 \cdot f_{\text{footprint}} \le \begin{cases} 9.0, & \text{刚体簇} \\ 6.0, & \text{蒙皮簇} \end{cases}, \qquad
f_{\text{footprint}} = \frac{(\text{flags} \gg 2) \mathbin{\&} \texttt{0x3FFF}}{16383}
$$

- **HW Mesh Shader 双端共享缓冲（`DAG_TRI_LIMIT = 2^{21}`）**：所有大三角、跨近平面及带 Alpha-Cutout / HLOD 抖动的簇先过 `admitHardware` 统一票闸防两端碰撞；纯不透明簇从槽 `0` 向上生长并绑定 `[earlydepthstencil]` `fs_opaque` 管线，覆盖测试簇从 `DAG_TRI_LIMIT - 1` 向下生长并绑定 `fs_main` 管线，避免 `discard` 破坏不透明图元的硬件 Early-Z。

### 5.2 24.8 定点边缘方程与 Top-Left 填充规则（`cluster_soft_rast.slang`）

[`shaders/cluster_soft_rast.slang`](../shaders/cluster_soft_rast.slang) 以 `.precise()` 严格浮点模式编译，每个 64 线程工作组消费 1 个簇（$\le 128$ 顶点 / $\le 128$ 三角形）：
1. **顶点 24.8 定点量化**：协作变换顶点至 NDC 并四舍五入至 1/256 像素整数网格存入 `groupshared sSubPx[128]`：$\mathbf{v}_k = \operatorname{round}\bigl(\frac{\mathbf{ndc}_{k,xy}+\mathbf{1}}{2}\odot(W,H)\cdot 256\bigr) \in \mathbb{Z}^2$；
2. **精确整数边缘方程与 Top-Left 偏置**：计算 2 倍有向面积 $A = (\mathbf{v}_1 - \mathbf{v}_0) \times (\mathbf{v}_2 - \mathbf{v}_0)$，剔除 $A = 0$，以 $w = \operatorname{sgn}(A)$ 规范化 3 条逆时针边 $\mathbf{e}_0, \mathbf{e}_1, \mathbf{e}_2$。在像素中心 $\mathbf{p}(x,y) = (256x + 128, 256y + 128)$ 处的边缘值与 D3D/Vulkan 精确 Top-Left 偏置为：

$$
E_0 = \mathbf{e}_0 \times (\mathbf{p} - \mathbf{v}_1),\quad
E_1 = \mathbf{e}_1 \times (\mathbf{p} - \mathbf{v}_2),\quad
E_2 = \mathbf{e}_2 \times (\mathbf{p} - \mathbf{v}_0), \qquad
b(\mathbf{e}) = \begin{cases} 0, & e_y < 0 \lor (e_y = 0 \land e_x > 0) \\ -1, & \text{其他} \end{cases}
$$

当 $E_i + b(\mathbf{e}_i) \ge 0$ 对三边同时成立时命中像素，逐像素增量仅需整数加法 $\Delta_x E_i = -256 e_{i,y}$、$\Delta_y E_i = +256 e_{i,x}$，深度使用单次舍入 FMA 与硬件深度严格对齐：

$$
z(x, y) = z_2 + \operatorname{fma}\!\left(E_0,\; \frac{z_0 - z_2}{|A|},\; E_1 \cdot \frac{z_1 - z_2}{|A|}\right)
$$

通过 `hlodCovers` 后以 `InterlockedMax` 原子写入 `vis64_buf`。

---

## 6. 深度分桶 SGGX $4\times 4\times 4$ 体素砖光栅化

### 6.1 64 桶对数深度前到后排序

为最大化软/硬体素砖的 Early-Z 拒绝率，`cluster_occlusion.slang` 将每块砖的视图深度 $z \in [2.0, 2500.0]\text{ m}$ 映射至 64 个对数深度桶：

$$
b(z) = \operatorname{clamp}\!\left(\left\lfloor 64 \cdot \frac{\log_2(\operatorname{clamp}(z, 2.0, 2500.0)) - \log_2(2.0)}{\log_2(2500.0) - \log_2(2.0)} \right\rfloor,\; 0,\; 63\right)
$$

经 [`brick_depth_prefix.slang`](../shaders/brick_depth_prefix.slang)（2 个 64 线程工作组执行 LDS Blelloch 独占前缀和）与 [`brick_depth_scatter.slang`](../shaders/brick_depth_scatter.slang)（`while (WaveActiveAnyTrue(pending))` 波前标量化每桶单次 `InterlockedAdd` 重排）产出严格前到后排序队列。

### 6.2 SW 64 砖/WG 重分配 3D DDA vs HW 8 砖/WG Mesh Shader

按单砖最大投影直径 `max_brick_px <= cam.cull_limits.z`（默认 `14.0 px`，可经 `--sw-brick-px` 调节，保证严格落入 $31\times 31$ 像素窗内零裁剪）分流：
- **软件体素砖（[`shaders/brick_soft_rast.slang`](../shaders/brick_soft_rast.slang)）**：32 线程单波双半批处理 64 砖/WG：
  1. **$\le 4\text{ px}$ 极小砖快速 Early-Z 预剔除**：在求 `invert3x3` 与写 LDS 前直接比对 `vis64_buf`，早期淘汰 $> 70\%$ 被遮挡远景砖；
  2. **跨通道像素工作重分配**：对 32 砖像素数执行 `scan32` 前缀和均摊给全部 32 通道，利用无除法 1 周期精确倒数乘移解码行内像素坐标（对全部 $rw \le 31$ 精确）：

     $$
     \text{inv\_rw} = \left\lceil \frac{32768}{rw} \right\rceil, \qquad
     b_y = \left\lfloor \frac{k \cdot \text{inv\_rw}}{2^{15}} \right\rfloor, \qquad
     b_x = k - b_y \cdot rw
     $$

  3. **64 槽环形队列满载 3D DDA**：经 `hlodCovers` 与 `vis64[px] >= nearest_key` 过滤后的存活像素攒入 `sQueue[64]`，每凑满 32 像素即锁步触发 32 路满载 3D DDA（射线与紧凑子盒 $[lo, hi]$ 求交内缩 $0.04$ 体素，最多 12 步，单周期 `ReverseBrickBits` 符号位测试 $\operatorname{int64}(\text{rev64} \ll \text{bit}) < 0$）；
  4. **确定性 CAS 提交（`writeBrickHit`）**：当 `(depth, kind, pass, is_soft)` 高 36 位相等时改用 `InterlockedCompareExchange` 循环按 `(instance, part, logical_page, local_cluster, brick, bit)` 决胜，彻底消除体素砖排序扰动引起的静态闪烁。
- **硬件体素砖（[`brick_mesh.slang`](../shaders/brick_mesh.slang) + [`brick_frag.slang`](../shaders/brick_frag.slang)）**：每工作组输出最多 8 砖的紧凑外接 2 三角形矩形并赋予保守最近深度，片段着色器执行相同 3D DDA 并通过 `SV_DepthLessEqual` 输出精确深度。

---

## 7. 验证与调优命令

```powershell
# 1. 验证空间哈希多视图粗剔除与 RDG 布局测试
cargo test -p engine-render-core spatial_culling --offline --locked

# 2. 对比关闭/分段开启 Hi-Z、双层融合与软光栅阈值对吞吐与剔除率的影响
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 120 --dag-hiz all --dag-expand 256 --sw-triangle-px 64 --sw-brick-px 14
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 120 --dag-hiz none --raster-audit
```
