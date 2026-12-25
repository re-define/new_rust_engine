# `render-geometry` 模块技术文档

## 1. 模块定位与核心职责

`render-geometry` 位于引擎渲染特性层（Render Feature Layer）的最前端，是整个 Visibility-Buffer 延迟着色管线的**几何可见性生产者**。它以完全解耦的 `RenderSystem` 插件形式注册进 `engine-render-core` 的 `RenderSystemGraph`，负责在每一帧将 `GpuSceneCache` 中的持久化实例表、传统索引网格（Traditional Indexed Mesh）与分页统一集群 DAG（Paged Unified Triangle + Voxel Cluster DAG，简称 `NDAG`）经过**两趟 Reverse-Z Hi-Z 遮挡剔除**、**8-Way BVH 自适应遍历**、**硬/软光栅动态分流**以及 **SGGX $4\times 4\times 4$ 体素砖深度分桶光栅化**，最终生成供下游全管线消费的核心几何缓冲：

- **规范 64 位可见性缓冲（`vis64_buf`，`uint64_t[W × H]`）**：高 32 位存储 IEEE-754 Reverse-Z 深度，低 32 位编码 4 类几何图元 ID（DAG 硬件/软件/细分三角形、硬件/软件体素砖体素单元、传统宽索引图元、传统直接图元），通过单条 64 位原子 `InterlockedMax`（或体素砖确定性 CAS）统一完成深度竞争与图元写入；UE6 对标 Nanite Tessellation 直接复用 `VIS_KIND_DAG_TRI` + `VIS_DAG_SOFT_BIT`，**零扩展 `VisBuffer64` 位宽**。
- **Reverse-Z 硬件深度图（`depth_reverse_z`，`D32Sfloat`）**：在主趟（Pass 1）清零为 `0.0`（无穷远），恢复趟（Pass 2）以 `LoadOp::Load` 增量叠加，确保传统顶点管线、Mesh Shader 与 Early-Z 深度测试保持一致。
- **两级保守层次深度金字塔（`hiz_pyramid_buf`）**：主趟后生成 `HiZMid` 供 Pass 2 遮挡恢复，恢复趟后生成 `HiZFinal` 作为下一帧 Pass 1 历史遮挡金字塔（若启用 `screen_first` 光追则同步生成最近深度 `nearest` 最大值金字塔）。
- **GPU 流式反馈（`geom_feedback_buf`、`geom_page_used_bits_buf`）**：在簇裁剪阶段仅对通过视锥与 Hi-Z 剔除且需要更精细 LOD 的驻留后备簇发射按优先级排序的 128 KiB 流式页请求，并置位 LRU 保活掩码。

> **架构设计边界**：`render-geometry` 在生产依赖中**零依赖** `engine-rhi-vulkan` 与 `ash`，也不依赖任何其他 `render-*` 兄弟 crate，所有指令完全通过 `engine-render-core` 的 `GpuSystemGraph` / `RenderContext` 与 `engine-rhi` 抽象层提交。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-geometry/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-geometry/Cargo.toml`](../../crates/render-geometry/Cargo.toml) | 仅依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`；构建期依赖 `engine-shader-build` 编译 27 个 SPIR-V 入口。 |
| [`crates/render-geometry/build.rs`](../../crates/render-geometry/build.rs) | 编译 16 个 Compute 着色器目标（其中 `cluster_soft_rast`、`cs_audit`、`cluster_tess_rast`、`tess_patch_split`、`tess_patch_rasterize` 启用 `.precise()` 精确浮点编译）及 11 个光栅化阶段目标（传统 VS/FS/OpaqueFS、Mesh Shader + 4 组不透明/覆盖率/审计 Fragment 变体、体素砖 Mesh/Frag）。 |
| [`crates/render-geometry/src/lib.rs`](../../crates/render-geometry/src/lib.rs) | 定义 `Phase::{Main, Recovery}`、`RasterLists` 与 `Geometry` 上下文封装；实现脏实例补丁散射 `patches()`、帧初 6 缓冲清零 `clear()`、体素砖深度前缀和 `prefix()` 与波前标量化重排 `scatter()`。 |
| [`crates/render-geometry/src/schedule.rs`](../../crates/render-geometry/src/schedule.rs) | 导出 [`add_visibility_systems`](../../crates/render-geometry/src/schedule.rs#L26-L310)，声明 `VisibilityStage`（16 类阶段，两趟共注册 29 个逻辑系统节点，含 Pass 1/Pass 2 完整 `TessClusters` / `TessPatchSplit` / `TessPatchRaster` 显式顺序链），控制传统网格与 DAG 集群的动态启用条件 `is_enabled`。 |
| [`crates/render-geometry/src/culling.rs`](../../crates/render-geometry/src/culling.rs) | 实现传统实例两趟剔除 `instances()`、DAG 实例播种 `seed()`、8-Way BVH 多层间接遍历 `traverse()`（复用 `BvhPass::levels`）与簇级 LOD 裁切/Hi-Z/硬软与细分分流 `occlusion()`。 |
| [`crates/render-geometry/src/raster.rs`](../../crates/render-geometry/src/raster.rs) | 实现统一硬件动态渲染通道 `hardware()`（多线程录制传统 `DrawIndexedIndirect` 二级命令 + `VK_EXT_mesh_shader` 不透明单双面/Alpha 覆盖/体素砖间接绘制）、计算软件光栅 `software()` 及逐级 Hi-Z 金字塔构建 `hiz()`。 |
| [`crates/render-geometry/src/tessellation.rs`](../../crates/render-geometry/src/tessellation.rs) | 实现完整 UE6 对标 Nanite Tessellation 两级调度：`tess_clusters()`（Pass 2 先执行 `TessSeedOccludedPatchesP2`，随后执行 `ClusterTessRast` Immediate Dice + `FClusterSplitTask`）、`tess_patch_split()`（`TessInitSplitArgs` + 6 级递归 `TessPatchSplit` 含 Nießner–Loop 位移包围与双趟 HZB 延迟恢复）与 `tess_patch_rasterize()`（每可见叶 Patch 64 线程 SW 光栅写入 `VisBuffer64`）。 |
| [`crates/render-geometry/src/pipelines.rs`](../../crates/render-geometry/src/pipelines.rs) | 定义 `GeometryPipelines`（27 个管线句柄：16 Compute + 11 Graphics），通过 `FeatureStorage::get_or_init` 延迟并行编译并在不支持 `supports_mesh_shader` 的设备上将 Mesh 管线安全置空。 |
| [`crates/render-geometry/src/push.rs`](../../crates/render-geometry/src/push.rs) | 15 个严格 `#[repr(C)]` Push Constant ABI 结构体及编译期尺寸断言（详见下表）。 |

#### Push Constant ABI 尺寸契约（`crates/render-geometry/src/push.rs`）

| 结构体 | 大小 | 绑定着色器 | 核心负载 |
| :--- | :---: | :--- | :--- |
| `ScatterPush` | 24 B | `gpu_scene_scatter.slang` | `patches_bda`、`instances_bda`、`patch_count`、`max_instances` |
| `CullPush` | 88 B | `cull_frustum.slang` | 相机/实例/间接绘制/可见索引/Hi-Z/延迟队列/统计/绘制组 BDA + `pass_mode` |
| `HiZPush` | 80 B | `hiz_build.slang` | `hiz_bda`、`camera_bda`、`vis64_bda`、源/目标 5 级偏移、footer 偏移、`mode`、`nearest_offset` |
| `GeometryPush` | 72 B | `geometry_vis.slang` | 相机/实例/材质/蒙皮/可见索引/`vis64`/VT 表 BDA + `base_instance`、`pass_bit`、`visible_stride` |
| `ClusterInstPush` | 96 B | `cluster_instances.slang` | 相机/实例/蒙皮/BVH 队列 0/候选队列/参数/DAG 索引/延迟队列/Hi-Z BDA + 上限与 Hi-Z 尺寸 |
| `ClusterBvhPush` | 104 B | `cluster_bvh.slang` | 乒乓节点队列 `in/out_nodes_bda`、候选/延迟队列、参数字偏移 `in/out_args_word`、`pass_mode` |
| `ClusterOccPush` | 128 B | `cluster_occlusion.slang` | 候选/延迟/硬软三角/硬软砖/Hi-Z/参数/深度桶/材质 BDA + `pass_and_soft_cap`（满 128 B 限额） |
| `DepthPrefixPush` | 16 B | `brick_depth_prefix.slang` | `depth_buckets_bda`、`base_block`（Pass 1 为 0，Pass 2 为 2） |
| `DepthScatterPush` | 48 B | `brick_depth_scatter.slang` | 未排序/排序输出 BDA、深度桶、参数 BDA、`count_word_idx`、`bucket_block`、`max_items` |
| `ClusterMeshPush` | 72 B | `cluster_mesh.slang` / `vis_tri_frag.slang` | 相机/实例/材质/蒙皮/可见簇/`vis64`/VT/参数 BDA + `count_word_idx`、`pass_bit` |
| `BrickMeshPush` | 56 B | `brick_mesh.slang` / `brick_frag.slang` | 相机/实例/蒙皮/排序砖队列/`vis64`/参数 BDA + `count_word_idx`、`pass_bit` |
| `SoftRasterPush` | 56 B | `cluster_soft_rast.slang` / `brick_soft_rast.slang` | 相机/实例/蒙皮/软件任务队列/`vis64`/参数 BDA + `count_word_idx`、`pass_bit` |
| `ClusterTessPush` | 88 B | `cluster_tess_rast.slang` | 相机/实例/材质/蒙皮/VT 表/`soft_tri_jobs`/`split_queue`/`vis64`/`cluster_args` BDA + `pass_bit`、`max_split_patches` |
| `PatchSplitPush` | 112 B | `tess_patch_split.slang`（3 入口） | 相机/实例/材质/蒙皮/两趟 `soft_tri`/`split_queue`/`occluded_patches`/`visible_patches`/Hi-Z/`cluster_args` BDA + `level_pass_flags` |
| `PatchRastPush` | 96 B | `tess_patch_rasterize.slang` | 相机/实例/材质/蒙皮/VT 表/两趟 `soft_tri`/`split_queue`/`visible_patches`/`vis64`/`cluster_args` BDA |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 管线阶段 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/common.slang`](../../shaders/common.slang) | 共享模块 | `GpuCamera`、`GpuDrawInstance`（112 B）、`GpuBvhNode`（80 B）、`GpuMeshlet`（96 B）、`GpuVoxelBrick`（48 B）、`VisBuffer64` 打包/解包、`sphereOccludedByHiZ`、`depthToBucket`、`projectCluster`、`fitsMicroTriangleBudget`、`orthogonalizeMat4`。 |
| [`shaders/ndag.slang`](../../shaders/ndag.slang) | 共享模块 | `DagPart`、Gram 矩阵尺度上界 `extentScale`、视锥切线投影误差 `projectedEdgeScales`/`cameraError`、自适应双层前沿展开 `dagNodeSlot`/`dagFrontier`、蒙皮包围球合并 `nodeBounds`/`clusterBounds`、波前聚合队列 `reserveDag`。 |
| [`shaders/skinning.slang`](../../shaders/skinning.slang) | 共享模块 | 4 权重线性混合蒙皮（LBS）`blendedSkinMatrix`/`skinnedPosition` 与体素砖单骨骼刚体绑定 `brickGridToWorld`。 |
| [`shaders/raster_work.slang`](../../shaders/raster_work.slang) | 共享头文件 | 编译期泛型 `submitVisibility<AUDIT>`（生产路径零返回值原子，审计路径波前规约统计过度绘制损失）。 |
| [`shaders/gpu_scene_scatter.slang`](../../shaders/gpu_scene_scatter.slang) | Compute `(64,1,1)` | 将主机写入的 128 B 脏补丁 `GpuInstancePatch` 稀疏散射进持久化 `GpuOnly` 实例缓冲。 |
| [`shaders/cull_frustum.slang`](../../shaders/cull_frustum.slang) | Compute `(64,1,1)` | 传统索引网格 5 平面视锥裁剪 + Pass 1/Pass 2 Hi-Z 遮挡剔除与 16 位图元分段追加。 |
| [`shaders/hiz_build.slang`](../../shaders/hiz_build.slang) | Compute `(8,8,1)` | Reverse-Z 最小深度（最远遮挡）金字塔与可选 `nearest` 最大深度金字塔构建，并在 $1\times 1$ 级写入 20-float 矩阵 Footer。 |
| [`shaders/cluster_instances.slang`](../../shaders/cluster_instances.slang) | Compute `(32,1,1)` | `DAG_CELL_WIDTH = 32` 莫顿网格层级波前联合裁剪、装配部件（Nanite Assembly）展开与根 LOD 提前终止。 |
| [`shaders/cluster_bvh.slang`](../../shaders/cluster_bvh.slang) | Compute `(64,1,1)` | 8-Way BVH 单层批量/双层融合无中间落盘遍历、LOD 误差剪枝、节点级历史/本帧 Hi-Z 延迟队列入队。 |
| [`shaders/cluster_occlusion.slang`](../../shaders/cluster_occlusion.slang) | Compute `(64,1,1)` | 候选簇级（`DAG_RANGE_WIDTH = 4`）LOD 精裁、Hi-Z 剔除、流式页请求发射、亚像素覆盖剔除、硬/软三角形分流与 64 桶体素砖分桶计数。 |
| [`shaders/brick_depth_prefix.slang`](../../shaders/brick_depth_prefix.slang) | Compute `(64,1,1)` | 2 个工作组对 SW/HW 各自 64 个对数深度桶执行 Blelloch 独占前缀和（前到后偏移）。 |
| [`shaders/brick_depth_scatter.slang`](../../shaders/brick_depth_scatter.slang) | Compute `(64,1,1)` | `ScalarizeForEachMatching` 波前标量化散射，每波对每个唯一深度桶仅执行 1 次原子加，输出严格由近到远的体素砖队列。 |
| [`shaders/geometry_vis.slang`](../../shaders/geometry_vis.slang) | Vertex + Fragment | 传统索引网格蒙皮、可选水面 UV 流位移、Alpha 截断与 HLOD 棋盘抖动写入 `vis64_buf`。 |
| [`shaders/cluster_mesh.slang`](../../shaders/cluster_mesh.slang) | Mesh `(32,1,1)` | 硬件 `VK_EXT_mesh_shader` 三角簇光栅化（单簇上限 128 顶点 / 128 三角形），同缓冲两端分别读取不透明与覆盖测试任务。 |
| [`shaders/vis_tri_frag.slang`](../../shaders/vis_tri_frag.slang) | Fragment（4 入口） | `fs_main` / `fs_audit`（含 Alpha 测试与 HLOD 抖动）及带 `[earlydepthstencil]` 的 `fs_opaque` / `fs_opaque_audit`。 |
| [`shaders/cluster_soft_rast.slang`](../../shaders/cluster_soft_rast.slang) | Compute `(64,1,1)` | 微小不透明三角簇 24.8 定点精确边缘方程软件光栅化（`cs_main` 与 `cs_audit`，`.precise()` 严格浮点模式）。 |
| [`shaders/tessellation.slang`](../../shaders/tessellation.slang) | 共享模块 | UE6 对标 Nanite Tessellation 核心算法库：15-bit `encodeBarycentrics`/`decodeBarycentrics`、`FTessellatedPatch`、`FSplitPatch`、`getTessFactors`、`calcDisplacementLowTessDistance`、Nießner & Loop (2021) `displaceBounds`、`evaluateTessDomain`（Phong/PN 平滑 + RVT 位移 + 显式 Mip 高度贴图/3D 程序浮雕）、`perturbDisplacedHeightNormal` 与 `computeDisplacedBary` 2 次迭代反解器。 |
| [`shaders/cluster_tess_rast.slang`](../../shaders/cluster_tess_rast.slang) | Compute `(32,1,1)` | 跨 Wave16/32/64 便携 32 线程簇细分光栅化：`max(tf) <= 8` 且全在近平面前走 Immediate Dice（$2\times 32$ 滑动顶点缓存直写 `vis64_buf`，零全局队列）；粗/跨近平面三角形经 `FClusterSplitTask` 输出 16 B `FSplitPatch` 入 `SplitWorkQueue`。 |
| [`shaders/tess_patch_split.slang`](../../shaders/tess_patch_split.slang) | Compute（3 入口） | `cs_seed_occluded`（Pass 2 将 Pass 1 HZB 遮挡 Patch 播入队列）、`cs_init_args`（初始化 6 级间接参数）与 `cs_patch_split`（6 级递归细分 + 法线锥 `displaceBounds` + 5 平面视锥与双趟 `prev_model` Hi-Z 遮挡剔除 + 8 B `VisiblePatches` 引用输出）。 |
| [`shaders/tess_patch_rasterize.slang`](../../shaders/tess_patch_rasterize.slang) | Compute `(64,1,1)` | 每可见叶 Patch 1 个 64 线程工作组：并行求值位移顶点（24.8 亚像素量化入 LDS）并逐微三角形精确 Top-Left 软件光栅写入 `vis64_buf`。 |
| [`shaders/brick_mesh.slang`](../../shaders/brick_mesh.slang) + [`shaders/brick_frag.slang`](../../shaders/brick_frag.slang) | Mesh `(32,1,1)` + Fragment | 硬件大体素砖光栅化：每工作组输出最多 8 块体素砖的紧凑屏幕外接矩形（32 顶点/16 三角形），片段着色器执行 `ReverseBrickBits` 3D DDA 并输出 `SV_DepthLessEqual`。 |
| [`shaders/brick_soft_rast.slang`](../../shaders/brick_soft_rast.slang) | Compute `(32,1,1)` | 小体素砖软件光栅化：单波双半批处理 64 砖/WG、$\le 4\text{ px}$ 快速 Early-Z 预剔除、跨通道像素工作量重分配 + 64 槽环形队列满载 32 路 DDA。 |

---

## 3. 核心算法原理与数学公式

### 3.1 Reverse-Z 深度表示与 64 位 Visibility Buffer 位布局

引擎采用无限远平面的 Reverse-Z 透视投影，将近平面深度映射至 $z_{\text{ndc}} = 1.0$、无穷远背景映射至 $z_{\text{ndc}} = 0.0$。由于 $[0, 1]$ 区间内的非负 IEEE-754 单精度浮点数在按位重解释为无符号整数 $\operatorname{asuint}(z)$ 时严格保序，将深度与可见性标识符拼接为 64 位无符号键值：

$$K(z, \text{vis\_id}) = \left(\operatorname{asuint}(z) \ll 32\right) \;\big|\; \text{vis\_id}$$

因此，硬件光栅器（传统 FS、Mesh FS）与计算软件光栅器（微三角形 CS、微体素砖 CS）只需对共享线性缓冲 `vis64_buf[y \cdot W + x]` 执行单条原子比较更新：

$$\text{vis64}[p] \leftarrow \max\big(\text{vis64}[p],\; K(z, \text{vis\_id})\big)$$

即可无锁同时完成 Reverse-Z 深度测试与可见图元原子提交。对于深度分桶散射后队列顺序在帧间可能波动的体素砖，`writeBrickHit` 在 `(depth, kind, pass, is_soft)` 的高 36 位相等时改用 `InterlockedCompareExchange` 循环配合确定性次序判据 `preferBrickHit`（依次比较实例槽、部件槽、逻辑页号、页内簇号、砖号与体素位），彻底消除静态相机下的像素闪烁。

低 32 位 `vis_id` 按最高 2 位 `kind = vis_id >> 30` 编码 4 种几何源（常量定义见 [`crates/engine-render-core/src/layout.rs`](../../crates/engine-render-core/src/layout.rs#L4-L5) 与 [`shaders/common.slang`](../../shaders/common.slang#L495-L538)）：

```text
位偏移: 31..30 | 29   | 28   | 27.................9 | 8..6  | 5..0
-------+-------+------+------+----------------------+-------+-------
kind=00|  00   | pass |         cluster_slot (22b) [b21=SW] | tri(7b)   (DAG 三角形: 2^21 槽/通道, 128 三角/簇)
kind=01|  01   | pass | soft |    job_slot (19b)    | b(3b) | bit(6b)   (4x4x4 体素砖: HW=8砖/job, SW=22b扁平砖槽)
kind=10|  10   | pass | trad_vis_slot(13b) << 16 + prim_id (16b分段)    (传统宽索引网格: prim_id >= 8192)
kind=11|  11   |       inst_idx (17b)               | prim_id (13b)     (传统直连网格: prim_id < 8192, 绕过可见列表)
```

同时，为静态 HLOD 边界提供跨传统索引、Mesh Shader 与计算软件光栅完全互补的像素覆盖决策，`hlodCovers` 使用纯整数无抖动哈希秩（[`shaders/common.slang`](../../shaders/common.slang#L263-L268)）：

$$g(x,y) = (4398x + 383y) \bmod 2^{16}, \qquad r(x,y) = \left\lfloor \frac{6782 \cdot g(x,y)}{2^{16}} \right\rfloor \bmod 128$$

当 `mask != 0` 时，低 7 位阈值 $m = \text{mask} \mathbin{\&} 127$、第 7 位符号位 $s = (\text{mask} \gg 7) \mathbin{\&} 1$，像素被保留当且仅当 $(r < m) \equiv (s = 1)$，保证 HLOD 交界两侧像素互补、无缝无空洞。

---

### 3.2 两趟 Reverse-Z Hi-Z 遮挡剔除与保守深度金字塔

#### 1. Hi-Z 保守降采样与双金字塔

[`shaders/hiz_build.slang`](../../shaders/hiz_build.slang) 以 $8\times 8$ 线程组逐级归约。Mip 0 直接从 `vis64_buf` 高 32 位解包 Reverse-Z 深度，每个目标纹素覆盖源图 $2\times 2$ 区域并夹紧到边界：

$$z_{\text{far}}^{(l)}(x,y) = \min_{\substack{dx,dy \in \{0,1\}}} z_{\text{far}}^{(l-1)}\!\big(\min(2x+dx, W_{l-1}-1),\;\min(2y+dy, H_{l-1}-1)\big)$$

在 Reverse-Z 下最小值即**最远遮挡深度**，确保保守遮挡不产生漏画。在 Pass 2 的最终 `HiZFinal` 中，若启用的光线追踪策略满足 `screen_first`（[`crates/render-geometry/src/schedule.rs`](../../crates/render-geometry/src/schedule.rs#L207-L215)），同步在 `nearest_offset` 构建最大值金字塔 $z_{\text{near}}^{(l)} = \max z_{\text{near}}^{(l-1)}$ 供屏幕空间层次深度追踪使用。$1\times 1$ 顶层纹素原子性写入 20 个 `float` 的 Footer（16 个 `view_proj` 元素 + 3 个 `camera_world_pos` 分量 + 有效标志 `1.0`）。

#### 2. 跨帧重投影与两趟恢复机制

[`shaders/common.slang`](../../shaders/common.slang#L1141-L1225) 中的 `sphereOccludedByHiZ` 在两趟中采用完全统一的测试核：

- **Pass 1（`use_prev_rebase = true`）**：使用**上一帧** `HiZFinal` 及其 Footer 中记录的上一帧视图投影矩阵 $\mathbf{VP}^{(t-1)}$ 与相机世界坐标 $\mathbf{p}_{\text{cam}}^{(t-1)}$。对动态/蒙皮物体先由 `previousPart` 恢复上一帧模型矩阵与骨骼偏移计算历史包围球 $(\mathbf{c}_{\text{rel}}, r)$，并执行相机平移基点变换：

$$\mathbf{c}' = \mathbf{c}_{\text{rel}} + \left(\mathbf{p}_{\text{cam}}^{(t)} - \mathbf{p}_{\text{cam}}^{(t-1)}\right)$$

- **Pass 2（`use_prev_rebase = false`）**：使用**本帧 Pass 1 光栅化后**立刻生成的 `HiZMid`（对应当前 $\mathbf{VP}^{(t)}$），直接测试被 Pass 1 推迟（Deferred）的实例、BVH 节点与候选簇的当前包围球。

包围球的外接立方体 8 个角点 $\mathbf{v}_k = \mathbf{c}' + r(\pm 1, \pm 1, \pm 1)$ 投影至裁剪空间 $\tilde{\mathbf{q}}_k = \mathbf{VP}\cdot(\mathbf{v}_k, 1)^T$。若任一角点满足 $\tilde{q}_{k,w} \le 0.05$ 或 $\tilde{q}_{k,z} \ge \tilde{q}_{k,w}$，或球体半径 $r > 92\text{ m}$、距相机过近 $\|\mathbf{c}_{\text{rel}}\| < r + 4.5$、或 NDC 外接框超出 $[-0.99, 0.99]$，则保守判定可见。否则取 8 角点中最近（最大）Reverse-Z 深度 $z_{\text{obj}} = \max_k (\tilde{q}_{k,z} / \tilde{q}_{k,w})$，将覆盖矩形映射至半分辨率坐标（避免奇数视口最末纹素跨界误剔除），并逐级上移金字塔直至覆盖不超过 $2\times 2$ 纹素 $[a_x, b_x] \times [a_y, b_y]$，提取最远遮挡深度 $z_{\text{hiz}} = \min_{x\in[a_x,b_x],\,y\in[a_y,b_y]} H(x,y)$，判定遮挡条件为：

$$z_{\text{obj}} + 1.2 \times 10^{-5} < z_{\text{hiz}}$$

Pass 1 中被判遮挡的条目不直接丢弃，而是分别压入 `deferred_occ_buf`（传统实例）、`bvh_deferred_buf`（被剔除的实例根或内部 BVH 切片）与 `cluster_deferred_buf`（被剔除的候选簇），在 Pass 2 对 `HiZMid` 重测，实现**零画面缺漏的 100% 精确消隐恢复**。

---

### 3.3 8-Way BVH 自适应遍历、屏幕投影误差与蒙皮包围体

#### 1. 层次化实例播种与 8-Way BVH 双层融合遍历

- **波前莫顿单元联合裁剪（`cluster_instances.slang`）**：每工作组 32 线程（`DAG_CELL_WIDTH = 32`）处理连续莫顿排序的 DAG 实例。利用 `WaveActiveMin/Max` 合成整个波前的联合包围球（`waveBounds`），先由首通道统一做视锥与上帧 Hi-Z 测试，若整波在视锥外则一步拒绝，若整波被上帧 Hi-Z 遮挡则直接批量压入 `bvh_deferred_buf`（附带 `DAG_RETEST_INSTANCE` 标志）。若根节点已满足 `rootCut` 误差阈值，则跳过全部 BVH 遍历直接提交 `root_group`（提前终止）。
- **双层融合展开（`ndag.slang::dagNodeSlot` & `dagFrontier`）**：每个 BVH 节点扇出为 `DAG_FANOUT = 8`，64 线程工作组在常规宽队列模式下同时展开 `BVH_NODES_PER_WG = 64 / 8 = 8` 个父节点。当队列节点数 $N$ 小于扩展预算 $E = \text{cam.expansion\_groups}$ 对应的满载容量 $8E$ 时，计算可升级为“双层融合”的工作组数量：

$$F = \left\lfloor \frac{\min(N, E) \cdot 8 - \min(N, 8E)}{7} \right\rfloor$$

前 $F$ 个工作组每个仅消费 **1 个父节点**，用全部 64 个通道直接穿透两层（$8 \times 8 = 64$ 个孙节点），省去整整一层全局显存队列读写与同步开销；对宽队列则读取节点烘焙的 `frontier` 位图，将稀疏子树填充至空闲通道，使每一层级遍历的 SIMD 利用率接近满载。遍历深度最多 `BVH_LEVELS = 8` 层，由 `BvhPass::levels` 交替调度乒乓队列 `bvh_nodes_a_buf` / `bvh_nodes_b_buf`。

#### 2. 切线视锥精确屏幕投影误差判据

为使相邻 LOD 切面在视角变化与透视畸变下保持严格一致的无缝切割（`ndag.slang::projectedEdgeScales`、`cameraScale`、`cameraError`），对变换到相机相对空间（使用不含抖动的 LOD 共享变换 `d.lod`）的 LOD 包围球 $(\mathbf{c}, r)$，计算视图空间深度 $z = -(\mathbf{V}\mathbf{c})_z$、距相机欧氏距离 $d = \|\mathbf{c}\|$、侧向偏移 $\ell = \sqrt{\max(0, d^2 - z^2)}$ 与球面切线长 $t = \sqrt{\max(0, d^2 - r^2)}$。在径向截面上，与球体相切的两条轮廓射线与光轴夹角余弦为：

$$\cos\theta_{\mp} = \frac{z t \mp \ell r}{\max(d^2, 10^{-12})}$$

当切点位于近平面 $z_{\text{near}}$ 之后（$\cos\theta \cdot t < z_{\text{near}}$）时，将轮廓射线精确夹紧至近平面截面圆盘边缘；随后计算球体最近/最远有效投影距离与像素焦距：

$$D_{\min,\max} = \operatorname{sat}(\cos\theta_{\mp}) \cdot \max(z \mp r,\; z_{\text{near}}), \qquad f_{\text{px}} = \frac{1}{2}\max\big(H |P_{11}|,\; W |P_{00}|\big)$$

由此得到物体局部单位长度在屏幕上的最大/最小像素投影尺度及像素误差：

$$S_{\max,\min} = \frac{s_{\text{lod}} \cdot f_{\text{px}}}{\max(D_{\min,\max}, 10^{-6})}, \qquad \varepsilon_{\text{px}} = \varepsilon_{\text{world}} \cdot S_{\max}$$

其中矩阵尺度上界 $s_{\text{lod}} = \text{extentScale}(\mathbf{M})$ 通过 $3\times 3$ 线性部列向量 $\mathbf{a}, \mathbf{b}, \mathbf{c}$ 的 Gram 矩阵无穷范数给出（同时保守包络分层非均匀缩放产生的剪切）：

$$\text{extentScale}(\mathbf{M}) = \sqrt{\max\!\Big(\|\mathbf{a}\|^2 + |\mathbf{a}\cdot\mathbf{b}| + |\mathbf{a}\cdot\mathbf{c}|,\;\|\mathbf{b}\|^2 + |\mathbf{a}\cdot\mathbf{b}| + |\mathbf{b}\cdot\mathbf{c}|,\;\|\mathbf{c}\|^2 + |\mathbf{a}\cdot\mathbf{c}| + |\mathbf{b}\cdot\mathbf{c}|\Big)}$$

- **BVH 剪枝**：若 `node.max_error * S_max <= cull_limits.x` 则该子树无需细分；若叶组满足 `leaf.geometric_error * S_min > cull_limits.x` 且不含 `MESHLET_FLAG_STREAMING_LEAF` 后备标志，则说明更细子代已全部驻留，跳过当前粗叶组。
- **簇级裁切与流式页优先级**：在 `cluster_occlusion.slang` 中，若 $\varepsilon_{\text{px}} > \text{cull\_limits.x}$ 且簇携带 `MESHLET_FLAG_STREAMING_LEAF`，则将其作为驻留后备渲染并按视觉增益发射流式请求（[`shaders/common.slang`](../../shaders/common.slang#L962-L964)）：

$$\text{score} = \frac{f_{\text{px}}}{\max(z_{\text{center}}, z_{\text{near}})} \cdot \sqrt{\max\!\big(0,\;\min(\varepsilon_{\text{world}} s_{\text{lod}},\; 2 r_{\text{world}})\big)}$$

#### 3. 12 骨双帧蒙皮包围体与装配正交化

- **层级蒙皮包围体合并（`ndag.slang::nodeBounds` / `clusterBounds`）**：对于骨骼数 $\le 12$ 的骨架（如植被 12 骨风动骨架），`GpuBvhNode.bone_mask` 与 `GpuMeshlet.bone_influences` 精确编码影响该节点/簇的活跃骨骼集合；对每根影响骨骼矩阵 $\mathbf{B}_i$，以局部 AABB 半尺寸 $\mathbf{e}$ 经绝对值矩阵变换 $\mathbf{e}'_k = \sum_{j=0}^{2} |B_{i,kj}| e_j$（`transformAabbExtent`）求并集，再叠加材质位移包络 $\text{inflate} = d_x + s \cdot d_y$，在当前帧与上一帧双 pose 均严格保守不剪裁。
- **装配体骨骼挂点正交化（`common.slang::orthogonalizeMat4`）**：针对绑定到非均匀缩放骨骼的 Nanite Assembly 部件，采用 Modified Gram-Schmidt 消除剪切畸变同时保留各轴长度，确保法线与包围球无畸变。
- **亚像素覆盖剔除（`common.slang::projectCluster`）**：利用透视投影雅可比梯度 $\mathbf{g}_x = \mathbf{VP}_0 - p_x \mathbf{VP}_3$、$\mathbf{g}_y = \mathbf{VP}_1 - p_y \mathbf{VP}_3$ 与最小齐次分母 $w_{\min} = w - r\|\mathbf{VP}_3\|$ 计算紧凑屏幕触达半径 `reach`（刚体额外与局部 OBB 投影求交），若簇区间在任意轴上错开全部像素中心（$\exists i \in \{x,y\}: |\operatorname{frac}(p_{\text{px},i}) - 0.5| > \text{reach}_i + \frac{1}{64} + 2\times 10^{-6} S_i$）则直接剔除。

---

### 3.4 硬光栅 Mesh Shader 与 24.8 定点计算软件光栅化

#### 1. 三路动态分流与双端共享队列

在 `cluster_occlusion.slang` 中，每个通过裁剪的三角形簇依据以下条件决定路由：

- **微三角形软件光栅（`cluster_soft_rast.slang`）**：需同时满足不透明（`alpha_cutoff == 0`）、整体位于近平面前（`all_in_front`）、屏幕跨度 $s_{\text{px}} \le \text{cull\_limits.y}$，且估算包围盒面积工作量满足 `fitsMicroTriangleBudget`：

$$W_{\text{box}} = s_{\text{px}}^2 \cdot f_{\text{footprint}} \le \begin{cases} 9.0, & \text{刚体簇} \\ 6.0, & \text{蒙皮簇} \end{cases}, \qquad f_{\text{footprint}} = \frac{(\text{flags} \gg 2) \mathbin{\&} \text{0x3FFF}}{16383}$$

- **硬件 Mesh Shader 双端共享队列（`cluster_mesh.slang` + `vis_tri_frag.slang`）**：其余所有大三角形簇、跨近平面簇及带 Alpha-Cutout / HLOD 抖动的簇经 `admitHardware` 共享总容量为 `DAG_TRI_LIMIT`（$2^{21}$）的同一段显存：纯不透明簇从索引 $0$ 向高地址生长，绑定带 `[earlydepthstencil]` 的 `fs_opaque` 管线；需要 `discard` 的覆盖测试簇从 `DAG_TRI_LIMIT - 1` 向低地址生长，绑定 `fs_main` 管线，彻底避免不透明图元因混合 `discard` 丧失 Early-Z 硬件加速。

#### 2. 24.8 定点精确边缘方程与 Top-Left 填充规则

[`shaders/cluster_soft_rast.slang`](../../shaders/cluster_soft_rast.slang) 以 `.precise()` 编译，每个 64 线程工作组负责 1 个簇（最多 `DAG_MAX_VERTICES = 128` 顶点、`DAG_MAX_TRIANGLES = 128` 三角形）：

1. **阶段 A（顶点变换与 24.8 量化）**：64 线程协作将全部顶点经蒙皮与 $\mathbf{VP}\cdot\mathbf{M}$ 变换至 NDC，四舍五入为 24.8 定点亚像素整数坐标存入 `groupshared sSubPx[128]`：

$$\mathbf{v}_k = \operatorname{round}\!\left(\left(\frac{\mathbf{ndc}_{k,xy} + \mathbf{1}}{2}\right) \odot (W, H) \cdot 256\right) \in \mathbb{Z}^2$$

2. **阶段 B（整数边缘方程与无漂移增量扫描）**：每线程逐个处理 1–2 个三角形，计算像素中心包围盒 $x \in \big[\lfloor(\min v_{k,x}+127)/256\rfloor,\, \lfloor(\max v_{k,x}-128)/256\rfloor\big]$ 并与视口求交。利用顶点差值计算带符号 2 倍面积 $A = (\mathbf{v}_1 - \mathbf{v}_0) \times (\mathbf{v}_2 - \mathbf{v}_0)$，剔除退化三角形（$A=0$），并用绕序符号 $w = \operatorname{sgn}(A)$ 统一构造 3 条逆时针边向量 $\mathbf{e}_0 = w(\mathbf{v}_2 - \mathbf{v}_1)$、$\mathbf{e}_1 = w(\mathbf{v}_0 - \mathbf{v}_2)$、$\mathbf{e}_2 = w(\mathbf{v}_1 - \mathbf{v}_0)$。在像素中心 $\mathbf{p}(x,y) = (256x + 128,\, 256y + 128)$ 处的边缘方程与 Direct3D/Vulkan Top-Left 填充规则偏置为：

$$E_0(x,y) = \mathbf{e}_0 \times (\mathbf{p} - \mathbf{v}_1), \qquad E_1(x,y) = \mathbf{e}_1 \times (\mathbf{p} - \mathbf{v}_2), \qquad E_2(x,y) = \mathbf{e}_2 \times (\mathbf{p} - \mathbf{v}_0)$$

$$b(\mathbf{e}) = \begin{cases} 0, & e_y < 0 \;\lor\; (e_y = 0 \land e_x > 0) \\ -1, & \text{其他} \end{cases}$$

像素 $(x,y)$ 命中三角形当且仅当三者同时满足：

$$E_0(x,y) + b(\mathbf{e}_0) \ge 0 \;\land\; E_1(x,y) + b(\mathbf{e}_1) \ge 0 \;\land\; E_2(x,y) + b(\mathbf{e}_2) \ge 0$$

逐像素步进仅需整数加法 $\Delta_x E_i = -256 e_{i,y}$、$\Delta_y E_i = +256 e_{i,x}$；深度插值采用单次舍入 FMA 保持与硬件光栅数值对齐：

$$z(x,y) = z_2 + \operatorname{fma}\!\left(E_0,\; \frac{z_0 - z_2}{|A|},\; E_1 \cdot \frac{z_1 - z_2}{|A|}\right)$$

随后检验 $z \in (0, 1]$ 与 `hlodCovers`，通过 `InterlockedMax` 提交至 `vis64_buf`。

---

### 3.5 SGGX $4\times 4\times 4$ 体素砖对数深度分桶与硬/软 DDA 光栅化

远距离或高几何复杂度的植被与细碎结构在 `NDAG` 中无缝过渡为带有 `MESHLET_FLAG_VOXEL_BRICKS` 标记的稀疏 $4\times 4\times 4$ 体素砖簇（每砖 48 B `GpuVoxelBrick`，含 64 位倒序占据掩码 `rev_occ_lo/hi`、紧密子盒 `bounds_packed`、主导骨骼索引 `joint_idx` $0..11$，每个实心体素关联 24 B `GpuVoxelCell` 存储拟合的 SGGX 对称轴 `AvgNormal` 与微面元粗糙度 `ndf_alpha`）。

#### 1. 64 桶对数前到后深度排序

为最大化软/硬体素砖的 Early-Z 拒绝率，`cluster_occlusion.slang` 将每块砖的视图深度 $z \in [2.0, 2500.0]\text{ m}$ 对数映射至 64 个深度桶（[`shaders/common.slang`](../../shaders/common.slang#L1011-L1019)）：

$$b(z) = \operatorname{clamp}\!\left(\left\lfloor 64 \cdot \frac{\log_2(\operatorname{clamp}(z, 2.0, 2500.0)) - \log_2(2.0)}{\log_2(2500.0) - \log_2(2.0)} \right\rfloor,\; 0,\; 63\right)$$

在 `depth_buckets_buf`（`uint[256]` = 4 块 $\times$ 64 桶，覆盖 Pass 1/2 的 SW/HW）中累加直方图后：
1. [`brick_depth_prefix.slang`](../../shaders/brick_depth_prefix.slang) 启动 2 个 64 线程工作组，通过 Blelloch Up-Sweep / Down-Sweep 在 LDS 中一次完成 SW 与 HW 各自的独占前缀和；
2. [`brick_depth_scatter.slang`](../../shaders/brick_depth_scatter.slang) 执行波前标量化循环（`while (WaveActiveAnyTrue(pending))`）：每轮提取活跃首通道桶号 `u_bucket`，同一波内命中相同桶的通道合并为单次 `InterlockedAdd`，将未排序任务零冲突重排至由近到远的排序队列。

#### 2. 砖级硬/软分流、波前工作重分配与 `ReverseBrickBits` DDA

体素砖依据最大单砖屏幕直径 `max_brick_px <= cam.cull_limits.z` 且全在近平面前路由至软件光栅 `brick_soft_rast.slang`（像素窗严格封顶至 $31\times 31$），超大近景砖则路由至硬件 Mesh Shader `brick_mesh.slang` + `brick_frag.slang`（每工作组处理最多 8 砖，生成紧贴屏幕投影的 2 三角形矩形并赋予保守最近深度 `nearest_z`，片段着色器输出 `SV_DepthLessEqual`）。

在 [`shaders/brick_soft_rast.slang`](../../shaders/brick_soft_rast.slang) 中，采用 32 线程单波工作组顺序处理两个 32 砖半批（合计 64 砖/WG，跨 Wave32/Wave64 无死锁）：
- **$\le 4\text{ px}$ 极小砖快速 Early-Z 预剔除**：在计算 $3\times 3$ 逆矩阵 `invert3x3` 与写入 3 KiB LDS（`sBrick[32]`）之前，先直接比对 `vis64_buf` 与 `nearest_z`，早期淘汰 >70% 被遮挡远景砖。
- **跨通道像素重分配（`BRICK_TRACE_WORK_REDISTRIBUTION`）**：对 32 块存活砖的像素数执行 `scan32` 前缀和，通过 `sWorkEnd[32]` 区间标记与 `ballot32` 将不同尺寸砖的像素均匀拆摊给全部 32 通道；利用 1 周期精确倒数乘移（对所有 $rw \le 31$ 无整数除法）：

$$\text{inv\_rw} = \left\lceil \frac{32768}{rw} \right\rceil, \qquad b_y = \left\lfloor \frac{k \cdot \text{inv\_rw}}{2^{15}} \right\rfloor, \qquad b_x = k - b_y \cdot rw$$

- **64 槽环形队列批处理与 3D DDA**：每个像素先经 `hlodCovers` 与 `vis64[px] >= nearest_key` Early-Z 过滤，仅存活像素压入 `sQueue[64]`，一旦凑满 32 个即锁步触发 `traceQueuedBatch32` 满载执行 3D DDA（彻底消除大砖/小砖混排导致的尾波空转）。
- **网格空间射线构造与 `ReverseBrickBits` 单指令测试**：设体素砖经 `brickGridToWorld`（含装配体与单骨骼 `br.joint_idx` 刚体矩阵）后的模型线性部为 $\mathbf{M}_3$、平移为 $\mathbf{t}$、体素边长为 $s$，则在体素网格空间 $[0,4]^3$ 中射线起点与像素增量步长为：

$$\mathbf{o}_g = \frac{\mathbf{M}_3^{-1}(-\mathbf{t}) - \mathbf{o}_{\text{brick}}}{s}, \qquad \mathbf{d}_g(x,y) = \operatorname{normalize}\!\left(\mathbf{r}_c + x\mathbf{r}_x + y\mathbf{r}_y\right)$$

射线与紧凑子盒 $[lo, hi]$ 求交后沿入/出射端各内缩 $0.04$ 体素单位（消除掠射角浮点抖动），最多步进 12 步。每步对体素索引 $\text{bit} = c_x + 4c_y + 16c_z$ 执行单条 64 位左移符号位测试（由于 `rev64` 预先按位反转，第 `bit` 位移至符号位 bit 63）：

$$\operatorname{int64}(\text{rev64} \ll \text{bit}) < 0$$

命中首个占据体素后取穿越中点 $t_{\text{mid}} = \frac{1}{2}\big(t_{\text{enter}} + \min(t_{\text{exit}}, t_{\text{end}})\big)$，投影回 Reverse-Z 深度 $z = (\mathbf{r}_{\text{depth}} \cdot \mathbf{p}_g) / (\mathbf{r}_w \cdot \mathbf{p}_g)$ 并由 `writeBrickHit` 确定性写入 `vis64_buf`。

---

### 3.6 UE6 对标 Nanite Tessellation（两级递归曲面细分与零裂缝位移光栅化）

为在不修改 `VisBuffer64` 位布局、不依赖硬件 Tessellation Shader 且与 NDAG 两趟 Hi-Z 遮挡剔除完全正交的前提下支持高精度几何位移（RVT 3D 雪地足迹、显式 Mip 高度贴图、3D 程序浮雕与 Phong/PN-Triangles 轮廓平滑），引擎完整对标 UE6 `TessellationTable.cpp` + `NaniteTessellation.ush` + `NaniteSplit.usf` + `NaniteRasterizer.usf` 实现了两级细分流水线：

1. **零裂缝预计算查表（[`engine-render-core/src/tessellation.rs`](../../crates/engine-render-core/src/tessellation.rs)）**：
   - 启动期离线构建 `560` 个常规模式（$1 \le t_z \le t_y \le t_x \le 14$，$\binom{14+2}{3}=560$）与 `120` 个立即模式（$1 \le t_z \le t_y \le t_x \le 8$，$\binom{8+2}{3}=120$）。
   - 不等边模式经严格保界面的 `Collapse -> Flip -> Split` 重网格化 + Gauss-Seidel 1-环质心松弛，所有边界顶点经镜像对称 `snap_at_edges` 量化至 15-bit 定点重心坐标（`BARYCENTRIC_MAX = 32768`），保证相邻三角形共享边无论朝向均 bit-identical 零裂缝。
   - 120 个立即模式额外执行 `constrain_to_cache_window`（模拟退火 32 槽 FIFO 权重）与 `constrain_for_immediate_tessellation`（插入前导顶点预热退化三角形使 `num_verts == num_tris` 且每微三角引用顶点滞后 $\le 31$）。

2. **屏幕空间细分因子与衰减距离（`shaders/tessellation.slang`）**：
   对每条共享边 $(i_0, i_1)$，取严格对称视图深度尺度 $z_{\text{edge}} = \max(\max(\min(z_0, z_1), 0.35\max(z_0, z_1)), z_{\text{near}})$，在距离超过低细分淡出距离 $D_{\text{low}} = \frac{d_{\max}\cdot f_{\text{px}}}{\text{fade\_px}}$ 时平滑折减至 $0.25\times$：

   $$\text{tf}_i = \frac{\|\mathbf{p}_{i_0} - \mathbf{p}_{i_1}\|}{z_{\text{edge}}} \cdot f_{\text{px}} \cdot \text{inv\_dice\_rate} \cdot \begin{cases} 0.25, & z_{\text{edge}} > D_{\text{low}} \\ 1.0, & \text{其他} \end{cases}$$

3. **簇级路由与两级光栅化**：
   - **路由零开销复用**：`cluster_occlusion.slang` 将带 `MAT_FLAG_TESSELLATE_DISPLACE | MAT_FLAG_TESSELLATE_PN` 的不透明 NDAG 簇写入 `cluster_soft_tri_pass{1,2}_buf` 顶端逆向区间 `[DAG_TRI_LIMIT - 1 .. down]`（与常规 `SoftTriangles` 正向槽互斥，下游 `loadVisTriangle` 与 `VisBuffer64` 零改动）。
   - **第一级 `ClusterTessRast`（`cluster_tess_rast.slang`）**：32 线程便携工作分配；`max(tf) <= 8` 且全在近平面前直接执行 **Immediate Dice**（$2\times 32$ 滑动缓存求值并写入 `vis64_buf`）；其余三角形按 `split_tf = clamp(tf / 14, 1, 8)` 对称拆分为 16 B `FSplitPatch` 写入 `SplitWorkQueue`。
   - **第二级 6 级递归 `TessPatchSplit`（`tess_patch_split.slang`）**：对每个子 Patch 计算局部法线锥 $(\bar{\mathbf{n}}, \cos\theta)$，应用 **Nießner & Loop (2021) `displaceBounds`** 紧致扩展局部 AABB：

     $$\mathbf{A} = \cos\theta\,|\bar{\mathbf{n}}|,\quad \mathbf{B} = \sqrt{(1 - \cos^2\theta)(1 - \bar{\mathbf{n}}^2)},\quad \mathbf{c}_{\min} = \mathbf{A} - \mathbf{B},\quad \mathbf{c}_{\max} = \operatorname{select}(|\bar{\mathbf{n}}| \ge \cos\theta,\, \mathbf{1},\, \mathbf{A} + \mathbf{B})$$

     随后执行逐 Patch 5 平面视锥裁剪与两趟 Hi-Z 遮挡剔除（Pass 1 使用 `prev_model` 测试历史 Hi-Z 并将被遮挡 Patch 存入 `OccludedPatches`；Pass 2 先由 `TessSeedOccludedPatchesP2` 播回队列再测本帧 `HiZMid`）；叶 Patch（`max(tf) <= 14` 或 `Level 5`）回写旋转编码并输出 8 B `(QueueOffset, Pattern)` 引用至 `VisiblePatches`。
   - **叶光栅 `TessPatchRasterize`（`tess_patch_rasterize.slang`）**：每可见叶 Patch 调度 1 个 64 线程工作组，并行调用 `evaluateTessDomain`（Phong/PN 平滑 + 线性法线插值匹配 `Barycentrics.ush` + RVT `HeightDisp.g` 位移 + 统一 Mip 高度贴图/无缝 3D 程序浮雕）并在 LDS 中完成 24.8 亚像素软件光栅写入 `vis64_buf`。

---

## 4. 运行时逻辑与执行流程

`add_visibility_systems` 在 `RenderSystemGraph` 中注册了 1 个补丁散射节点、1 个清零节点以及主趟（`Phase::Main`）与恢复趟（`Phase::Recovery`）对称的两套完整剔除/排序/光栅/Hi-Z 节点链。所有任务均在 `RdgQueue::Graphics` 队列顺序编排；当场景中不含传统网格或不含 DAG 网格时，对应阶段通过 `RenderSystem::is_enabled` 自动跳过，实现零冗余调度。

```mermaid
flowchart TD
    Start["BindTargets (帧目标与瞬态别名就绪)"] --> Patches["InstancePatches (gpu_scene_scatter 脏实例散射)"]
    Start --> Clear["VisibilityClear (清零 vis64 / 深度桶 / 反馈 / cluster_args)"]

    subgraph P1 ["Phase::Main (主趟 — 消费上一帧 HiZFinal)"]
        direction TB
        IC1["InstanceCull (传统网格视锥 + 上帧 Hi-Z)"]
        CS1["ClusterSeed (32-lane 莫顿波前裁剪 + 根提前终止)"]
        CT1["ClusterTraversal (8-Way BVH 最多8层双层融合遍历)"]
        CO1["ClusterOcclusion (LOD精裁 + 上帧 Hi-Z + 流式请求 + 硬软分流)"]
        DP1["DepthPrefix (64桶 Blelloch 前缀和)"]
        DS1["SortSoftBricks & SortHardwareBricks (波前标量化重排)"]
        HR1["HardwareRaster (DynamicRendering Clear=0.0: 传统 + Mesh不透明/覆盖 + HW砖)"]
        ST1["SoftTriangles (24.8 定点软件光栅)"]
        SB1["SoftBricks (32-lane 重分配 + 64槽队列 DDA)"]
        TC1["TessClusters (Immediate Dice <= 8 + FClusterSplitTask)"]
        TS1["TessPatchSplit (6级递归 + displaceBounds + Hi-Z 延迟)"]
        TR1["TessPatchRaster (64线程叶 Patch SW 光栅)"]
        HIZ1["HiZMid (由本帧 Pass 1 vis64 构建中间最小深度金字塔)"]

        CS1 --> CT1 --> CO1 --> DP1 --> DS1
        IC1 --> HR1
        CO1 --> HR1
        DS1 --> HR1
        CO1 --> ST1
        DS1 --> SB1
        CO1 --> TC1 --> TS1 --> TR1
        HR1 --> HIZ1
        ST1 --> HIZ1
        SB1 --> HIZ1
        TR1 --> HIZ1
    end

    subgraph P2 ["Phase::Recovery (恢复趟 — 消费本帧 HiZMid)"]
        direction TB
        IC2["InstanceRecovery (传统延迟实例重测)"]
        CT2["ClusterRecovery (bvh_deferred 延迟节点最多8层遍历)"]
        CO2["ClusterRetest (cluster_deferred 重测 + 硬软/细分分流)"]
        DP2["RecoveryDepthPrefix"]
        DS2["RecoverySortSoftBricks & RecoverySortHardwareBricks"]
        HR2["RecoveryHardwareRaster (DynamicRendering LoadOp::Load 增量叠加)"]
        ST2["RecoverySoftTriangles"]
        SB2["RecoverySoftBricks"]
        TC2["RecoveryTessClusters (TessSeedOccluded + Immediate Dice + Split)"]
        TS2["RecoveryTessPatchSplit (6级递归重测 HiZMid)"]
        TR2["RecoveryTessPatchRaster (64线程叶 Patch 恢复光栅)"]
        HIZ2["HiZFinal (最终最小深度 + 可选 nearest 最大深度金字塔)"]

        CT2 --> CO2 --> DP2 --> DS2
        IC2 --> HR2
        CO2 --> HR2
        DS2 --> HR2
        CO2 --> ST2
        DS2 --> SB2
        CO2 --> TC2 --> TS2 --> TR2
        HR2 --> HIZ2
        ST2 --> HIZ2
        SB2 --> HIZ2
        TR2 --> HIZ2
    end

    Patches --> IC1
    Patches --> CS1
    Clear --> IC1
    Clear --> CS1
    HIZ1 --> IC2
    HIZ1 --> CT2
    HIZ2 --> Mat["下游: render-material (Shading Binning & Resolve)"]
```

### 线程归属与同步细节

- **录制线程（Render Thread + WorkerPool）**：`HardwareRaster` 中传统批次的 `DrawIndexedIndirect` 命令通过 `env.record_depth_batches` 在 `WorkerPool` 上并行录制为多个二级命令缓冲；若启用 DAG 且硬件支持 `VK_EXT_mesh_shader`，再追加 1 个二级命令缓冲依次录制不透明簇、覆盖测试簇与排序硬件体素砖的 `draw_mesh_tasks_indirect`，全部汇入单一 `DynamicRendering` 作用域。
- **GPU 同步与异步/重叠加锁**：
  - 软件三角光栅与软件体素砖光栅对 `vis64_buf` 均声明 `RdgBufferUsage::ComputeAtomicOverlap`，允许 RDG 在硬件光栅与软件光栅之间精确插入存储屏障同时避免不必要的全流水线停顿；
  - `InstancePatches` 对 `instances_gpu_buf` 标记 `mark_external_buffer_output`，`HiZMid`/`HiZFinal` 对 `hiz_pyramid_buf` 标记 `mark_external_buffer_output`，防止空场景或帧末死系统消除（DCE）误删跨帧持久化历史数据。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入（来自 `engine-render-core` 帧前上传系统）

| 逻辑产品 / 资源 | 生产者（`engine-render-core`） | 用途 |
| :--- | :--- | :--- |
| `SceneTables` / `dirty_patches_buf` | `SceneTransfer` / `InstanceSync` | 稀疏更新持久化 `instances_gpu_buf`、查询 `mesh_table_buf` 与 `assembly_transforms_buf`。 |
| `View`（`camera_buf`） | `ViewUniforms` | 提供当前/上帧矩阵、5 平面视锥、`cull_limits`（LOD 误差/微三角/微砖像素上限、近平面）与 `culling_flags`。 |
| `GeometryPages` | `GeometryStreaming` | 64 KiB Root Page Bank 与 128 KiB Streaming Page Pool 的 BDA，供 BVH/簇/光栅器直接解引用。 |
| `SkinBuffer` / `prev_models_buf` | `SkinUpload` / `InstanceSync` | 当前帧与上一帧双骨骼调色板及动态实体上帧仿射矩阵。 |
| `Materials` / `TexturePages` | `SurfacePool` / `TextureStreaming` | 材质位移包络、Alpha 截断阈值与 SVT 虚拟纹理覆盖采样。 |
| 跨帧历史 `HiZ` | 上一帧 `render-geometry` (`HiZFinal`) | Pass 1 历史遮挡剔除基线。 |

### 5.2 下游输出（通过 `RenderBlackboard` 与 `GpuSceneCache` 共享）

| 逻辑产品 / 物理资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `Visibility`（`targets.vis64_buf`） | `render-material`、`render-lighting`、`render-effects` | 规范 64 位可见性缓冲；包含所有 4 类几何图元的最近 Reverse-Z 深度与 ID。 |
| `Depth`（`bb.depth_reverse_z`） | `render-post`、`render-ngx`、`render-effects` | Reverse-Z `D32Sfloat` 深度附件（Pass 1 清零为 `0.0`，Pass 2 增量叠加）。 |
| `HiZ`（`targets.hiz_pyramid_buf`） | 下帧 `render-geometry`、`render-lighting`、`render-effects` | `HiZFinal` 最小深度金字塔及可选 `nearest_offset` 最大深度金字塔（供 `screen_depth_trace.slang` 屏幕空间层次光线步进）。 |
| `GeometryFeedback` / `WantedPages` / `Counters` | `engine-render-core` (`FrameOutput` -> 下帧 `FeedbackReceive`) | `geom_feedback_buf` 请求哈希表、`geom_page_used_bits_buf` LRU 掩码及 `cluster_args_buf` / `feedback_buf` 诊断计数（N+`MAX_FRAMES_IN_FLIGHT` 延迟回读）。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 与 [`crates/render-geometry/Cargo.toml`](../../crates/render-geometry/Cargo.toml)：
- **零兄弟特性互依（CI 强断言）**：`render-geometry` 禁止依赖任何其他 `render-*` crate 或任何 `scene-*` crate，所有跨特性协作完全由 `engine-runtime` 的 [`default_render_systems`](../../crates/engine-runtime/src/render_systems.rs#L6-L29) 按声明式 `reads`/`writes` 组装。
- **零底层 Vulkan 直连**：`render-geometry` 的生产依赖仅为 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`，不含 `engine-rhi-vulkan` 或 `ash`（是 6 个零 `engine-rhi-vulkan`/`ash` 依赖的 `render-*` 特性 crate 之一；注：`module_boundaries.rs` 对另外 5 个 `render-*` crate 显式固化断言，`render-geometry` 同样在 `Cargo.toml` 中保持零依赖）。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-geometry（含 build.rs 全部 20 个 Slang -> SPIR-V 目标编译）
cargo check -p render-geometry --offline --locked

# 2. 运行 CI 模块依赖边界测试，核验零 render-* 互依与零 scene-* 反向依赖
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证 engine-render-core 中 BVH 乒乓层级计划、布局常量与 RDG 瞬态别名测试
cargo test -p engine-render-core --offline --locked

# 4. 验证 engine-runtime 默认渲染图拓扑合法性与无环检查
cargo test -p engine-runtime render_systems --offline --locked
```
