# Cluster DAG、LOD 分层 8 路 BVH 构建与 GPU 运行时筛选算法详解

> 本文档系统梳理 **`new_rust_engine`**（Rust 2024 + Vulkan 1.3 + Slang）中对标 **Unreal Engine 5.7+ Nanite** 的完整几何层级构建与运行时 GPU-Driven 筛选管线，涵盖从离线网格切分、混合三角+体素 Cluster DAG 烘焙、`NDAG` v10 自包含 64 KiB 根页 / 128 KiB 流式页分页、单层根部 LOD 分桶的 8 路空间 BVH 构建，到运行时自适应 1–8 层间接 BVH 遍历、GPU 反馈驱动的簇页级按需流式、GPU 原生零展平 Nanite Assemblies、双趟 Reverse-Z Hi-Z 遮挡恢复、4 路软硬件光栅分流与 64 对数深度桶排序的全部核心算法、数学公式、数据结构字节布局与工程调优实战。

> **版本说明**：第三 ~ 六章记录离线 DAG/BVH 构建算法与运行时筛选主干的推导；后续重构引入的分页格式、流式状态机与装配体遍历见第二章（已更新）与[第七章](#七p2-更新ndag-v10-簇页级按需流式与-gpu-零展平装配体)，两者描述不一致处以第七章为准。

**核心源码入口：**
- 离线 DAG + SGGX 体素 + 8 路 BVH 烘焙器与分页：`crates/engine-assets/src/dag_bvh.rs` · `crates/engine-assets/src/dag_paging.rs` · `crates/engine-assets/src/sggx.rs` · `crates/engine-assets/src/foliage.rs`
- 运行时 GPU 资源、几何页流式与管线编排：`crates/engine-render-core/src/gpu_scene.rs` · `crates/engine-render-core/src/geometry_streaming.rs` · `crates/render-geometry/src/lib.rs` · `crates/render-shadow/src/lib.rs`
- GPU 筛选与光栅分流着色器：`shaders/common.slang` · `shaders/cluster_instances.slang` · `shaders/cluster_bvh.slang` · `shaders/cluster_occlusion.slang` · `shaders/brick_depth_prefix.slang` · `shaders/brick_depth_scatter.slang` · `shaders/hiz_build.slang` · `shaders/cluster_soft_rast.slang`

---

## 一、端到端全景架构与核心数学不变量

### 1.1 离线构建 ↔ 运行时筛选全链路流程图

```mermaid
flowchart TB
    subgraph Offline["离线烘焙阶段 (dag_bvh.rs + dag_paging.rs --bake-dags -> NDAG v10)"]
        O1["MeshAsset 输入\n(位置 / 法线 / UV / 12骨骼蒙皮)"]
        O2["Morton-3D 排序与 Meshlet 切分\n(<= 64 顶点, <= 124 三角面)"]
        O3["同层聚类分组 (每组 <= 4 簇)\n三角簇: 边邻接+O(N)Morton滑窗\n体素簇: 空间质心最近邻"]
        O4{"统一 ReduceGroup 竞争\nQEM 误差 vs Nyquist VoxelSize"}
        O5["边界锁定 Garland-Heckbert QEM\n(跨组边界顶点锁定, 无裂缝简化)"]
        O6["12光线 Fibonacci SGGX 体素化\n+ CoverageHeap + ExtraVoxels\n-> 4x4x4 ReverseBrickBits 砖"]
        O7["单层根部 LOD 分桶 BVH8\n(根按 lod_level <= 8 桶, 桶内8路空间划分)"]
        O8["NDAG v10 内容寻址落盘\n(元数据 + 64 KiB 根页 | 128 KiB 流式页, 逐页 CRC32)"]

        O1 --> O2 --> O3 --> O4
        O4 -->|"硬表面 / 近景清晰几何"| O5 -->|"下一层循环 (至根组 <= 2 簇)"| O3
        O4 -->|"高密针叶 / 粗层植被"| O6 -->|"体素向上重采样至根体素簇"| O3
        O3 -->|"全部 LOD 层合并"| O7 --> O8
    end

    subgraph Runtime["运行时 GPU-Driven 双趟筛选阶段 (render-geometry + shaders)"]
        R0["Stage 0: cluster_instances.slang\n1. 实例/装配体粗剔除 -> 展开共享部件子 DAG\n2. O(1) 根组早停或写 BVH L0 队列\n3. 统一 BVH8 近/远阴影遍历"]
        R1["Stage 1 (Pass 1): cluster_bvh.slang\n自适应 1~8 层 Ping-Pong 间接遍历\n节点级蒙皮视锥 + 子树误差 + Prev-Hi-Z 剪枝\n叶节点无缝 DAG Cut + STREAMING_LEAF 页请求"]
        R2["Stage 2 (Pass 1): cluster_occlusion.slang\n簇级 SkinClusterBounds + Prev-Hi-Z 剔除\n4路光栅分流 (SW微三角/HW三角/SW砖/HW砖)\n+ 64 对数深度桶直方图计数"]
        R3["Stage 2B: Blelloch 前缀和 + Wave 标量化散布\n(brick_depth_prefix + brick_depth_scatter)"]
        R4["Pass 1 光栅化写入统一 VisBuffer64\n(HW Mesh + SW MicroTri + HW/SW Voxel Bricks)"]
        R5["Mid-Frame Hi-Z 构建 (hiz_build.slang)\n直读 VisBuffer64 高32位构建保守 min 金字塔"]
        R6["Pass 2 零闪烁恢复\nClusterBvhRecover (<=3步) 展开 bvh_deferred_buf\n-> ClusterOcclusionPass2 复检 cluster_deferred_buf\n-> 深度桶排序 -> Pass 2 补画写入 VisBuffer64"]
        R7["Final Hi-Z 构建\n供下一帧 Pass 1 与半分辨率 HZB GTAO/接触阴影复用"]

        R0 --> R1 --> R2 --> R3 --> R4 --> R5 --> R6 --> R7
    end

    O8 ==>|"启动仅读元数据+根页; 流式页由 GPU 反馈按需调入"| R0
```

### 1.2 保证“零裂缝、零破洞、零闪烁”的四条核心数学不变量

整个 DAG + BVH + 运行时筛选系统建立在四条严格成立的数学不变量之上：

1. **无裂缝 DAG 切割不变量（Crack-Free Cut Criterion）**
   - 任意集群 $c$ 属于组 $g$，拥有自身误差 $e_{\text{self}}(c)$ 与所属组的父误差 $e_{\text{parent}}(g)$（根组 $e_{\text{parent}} = +\infty$）。
   - 屏幕投影误差函数为：
     $$E_{\text{px}}(S, e) = \frac{e \cdot s_{\max}(M) \cdot f_y}{\max(\|M \cdot S_{\text{center}}\|_2 - S_{\text{radius}} \cdot s_{\max}(M),\, 0.25)}, \quad f_y = \frac{H}{2} \cdot |P_{1,1}|$$
   - 当且仅当满足以下半开区间条件时，簇 $c$ 被选中渲染：
     $$E_{\text{px}}(S_{\text{lod}}(c),\, e_{\text{self}}(c)) \le T < E_{\text{px}}(S_{\text{group}}(g),\, e_{\text{parent}}(g))$$
   - 由于同一组 $g$ 内所有子簇共享完全一致的 `(grp.bounds_sphere, grp.parent_error)`，且简化阶段锁死了跨组共享边界顶点，因此任意一条从根到叶的路径上，**有且仅有唯一一层**同时满足该条件，相邻组之间几何边界严丝合缝。

2. **单调嵌套包围与误差不变量（Monotonic LOD Hierarchy）**
   - 父组球体满足 $S_{\text{parent}} \supseteq \bigcup_{c \in g} S_{\text{lod}}(c)$，且严格单调递增 $e_{\text{parent}}(g) > \max_{c \in g} e_{\text{self}}(c)$。
   - BVH 内部节点 $u$ 聚合全部后代的最大父误差：
     $$e_{\max}(u) = \max_{v \in \text{children}(u)} e_{\max}(v)$$
   - 因此若在某内部节点处已有 $E_{\text{px}}(S_{\text{lod}}(u), e_{\max}(u)) \le T$，则其子树内**不可能存在任何满足 $E_{\text{px}} > T$ 的叶组**，整棵子树可安全剪枝。

3. **祖先闭合流式驻留不变量（Ancestor-Closed Streaming Residency）**
   - 根组位于常驻 64 KiB 根页永不驱逐；非根组按 `(lod_level DESC, Morton3D)` 打包进 128 KiB 流式页，数学保证 `page(父组) <= page(子组)`。
   - 子组所在页未驻留时，父簇携带 `MESHLET_FLAG_STREAMING_LEAF`（`flags[31:16]` 为子页号），运行时即使 `self_px > T` 也绘制该父簇并发出页请求；子页安装时 `FFixupChunk` 同批写入子组 `resident_page_cluster` 并清除父簇叶位，淘汰时反向恢复。安装严格父先于子、淘汰严格子先于父（`child_resident_count`），流式期间无破洞、无重叠。

4. **双趟 Hi-Z 零漏画不变量（Zero-Popping Two-Pass Occlusion）**
   - Pass 1 使用**上一帧** Hi-Z 剔除被遮挡的 BVH 节点与簇，但**不直接丢弃**，而是压入延迟队列（`bvh_deferred_buf` / `cluster_deferred_buf`）。
   - Pass 1 光栅化完成后立刻从统一 `VisBuffer64` 重建**当帧** Mid-Hi-Z；Pass 2 对所有延迟节点与簇用当帧 Mid-Hi-Z 重新判定，凡因上帧遮挡物移开而露出的几何全部在本帧补画，实现 100% 零单帧漏画闪烁。

---

## 二、核心数据结构与 GPU 内存 ABI

### 2.1 GPU 结构体精确字节布局（`dag_bvh.rs` ↔ `common.slang`）

| 结构体 | 大小 | 核心字段与设计意图 |
| :--- | :---: | :--- |
| **`GpuBvhNode`** | **80 B** | `bounds_sphere[4]`（紧致剔除球）、`lod_sphere[4]`（单调 LOD 球）、`box_center[3]` + `box_extent[3]`（局部 AABB，供 `skinBvhNodeBounds` 蒙皮扩展）、`max_error`（子树最大父误差）、`bone_mask`（32-bit 后代骨骼并集掩码）、`first_child_or_group`、`child_count`（`0` 表示叶节点，指向 `groups[]`）、`level` |
| **`GpuClusterGroup`** | **32 B** | `bounds_sphere[4]`（全组共享的父误差评估球）、`geometric_error`、`parent_error`（根组为 `f32::INFINITY`）、`resident_page_cluster`（`(is_root << 31) \| (phys_slot << 9) \| first_local_cluster`，未驻留为 `0xFFFFFFFF`，由 `FFixupChunk` 修补）、`count_and_page`（低 16 位簇数 + 高 16 位逻辑页号） |
| **`GpuMeshlet`** | **96 B** | 统一表示**三角 Meshlet** 或 **体素砖簇**（由 `MESHLET_FLAG_VOXEL_BRICKS` 区分）：`bounds_sphere[4]`、`lod_sphere[4]`、`box_center/extent`、`cluster_error`、`parent_error`；四元组复用字段：`vertex_offset/count`（三角：局部顶点偏移与个数 `1..=64`；体素：`voxel_bricks[]` 偏移与砖数 `1..=16`）、`triangle_offset/count`（三角：三角形偏移与面数 `1..=124`；体素：起始单元偏移与占满单元数）；`group_idx`、`flags`、`bone_influence_offset/count` |
| **`GpuVoxelBrick`** | **48 B** | `origin_size[4]`（砖最小角 + `voxel_size`）、`rev_occ_lo/hi`（64-bit `occ.reverse_bits()`，实现 UE 单条有符号左移命中测试 `int64_t(rev64 << bit) < 0`）、`bounds_packed`（紧致占满子盒 12-bit：`lo_xyz` 各 2-bit + `hi_xyz` 各 2-bit）、`joint_idx`（主导植被骨骼 `0..11`）、`cell_offset/count` |
| **`GpuVoxelCell`** | **16 B** | `uv_ao_cls[2]`（26 邻域体素 AO + 材质类）、`packed_normal`（`snorm8x3` 拟合 SGGX 对称轴 + `unorm8` SGGX `ndf_alpha`）、`exposed_mask`（6 面暴露掩码 6-bit + `coverage` 8-bit + `uv.xy` 各 9-bit 量化） |
| **`GpuClusterAsset`** | **64 B** | 单资产总表：仅 `bvh_bda` + `groups_bda` 两个设备地址 + 计数、`bvh_depth`、连续根组区间、`root_max_error`、`runtime_asset_id`（页请求键）与根/流式页数；簇、顶点、三角、砖、单元与骨骼影响全部位于物理几何页内 |
| **`GpuGeomPageHeader`** | **64 B** | 每个 64 KiB 根页 / 128 KiB 流式页偏移 0 处的自包含页头：簇数与 `meshlets` / `vertices` / `skin_verts` / `triangles` / `bricks` / `cells` / `bone_inf` 各段 16B 对齐偏移、`page_flags`、`runtime_asset_id`、`resource_page_idx` |
| **`GpuAssemblyPart`** | **80 B** | 持久化 `AssemblyTransforms` SSBO 记录：部件局部 `float3x4`、`part_mesh_idx`、`part_material_idx`、`parent_bone_idx`、`tint_packed`、部件局部包围球；同一装配体资产的所有实例共享同一切片 |

### 2.2 离线 `NDAG` v10 分页二进制格式（`dag_paging.rs`）

内容寻址文件名遵循 `assets/baked_dag/dag_<hash16>.ndag`，哈希覆盖格式版本、体素开关以及 `positions`/`indices`/`uvs`/`joints`/`weights` 全部几何与蒙皮字节，跨场景完全一致的资产自动磁盘去重；该目录是本地派生缓存（git 忽略，缺失时运行期自动重烘）：

- **头部区**：80 B `NdagHeaderV10` + BVH + `GpuPagedClusterGroup[]` + `PageStreamingState[]`（40 B/页：`bulk_offset`、`bulk_size`、`fixup_size`、`page_size`、依赖区间、`lod_level`、根页标志、`page_crc32`）+ 页依赖表 + 全部根页 `[FixupChunk || 页载荷]`，整体 `header_crc32` 校验；`PagedDagMetadata::load_from_file` 启动时只读这一区。
- **流式页区**：按页号顺序追加的 `[FixupChunk || 128 KiB 页载荷]`，逐页 CRC32；运行时由 `DiskIoService` 按 `bulk_offset` 随机读取。
- **页载荷自包含**：页内簇的 `vertex_offset` / `triangle_offset` / `bone_influence_offset` 均为页内局部偏移，顶点按簇复制而非全局共享，因此任何页可独立安装到任意物理槽位。代价是磁盘体积增大（三场景 172 个资产由 115 MiB 增至 422 MiB），待 P3 比特流量化缩减。

### 2.3 `cluster_args_buf`（576 B = 144 `u32` Words）间接调度与遥测槽位表

运行时全部 GPU 间接 Compute / Mesh Shader 参数与无阻塞统计计数器均集中在单块 `GpuOnly` 576 字节缓冲区中（每帧首部由 `vkCmdFillBuffer` 清零，末尾异步 DMA 至读回镜像供 `N - 2` 帧遥测消费）：

| Word 区间 | 字节偏移 | 用途 | 写入阶段 | 消费阶段 |
| :--- | :---: | :--- | :--- | :--- |
| `0..3` | `0` | BVH Level 0 `DispatchIndirect` + 计数 `args[3]` | `cluster_instances` | `ClusterBvhLevel0` |
| `4..7`, `8..11`, `12..15` | `16, 32, 48` | BVH Level 1 / 2 / 3 间接参数与节点计数 | `ClusterBvhLevel0..2` | `ClusterBvhLevel1..3` |
| `16..19` | `64` | Pass 1 候选簇队列 `DispatchIndirect` + 计数 `args[19]` | `cluster_instances` + `cluster_bvh` | `ClusterOcclusionPass1` |
| `20..23` | `80` | Pass 2 延迟簇队列 `DispatchIndirect` + 计数 `args[23]` | `ClusterOcclusionPass1` + `ClusterBvhRecover` | `ClusterOcclusionPass2` |
| `24..27`, `28..31` | `96, 112` | Pass 1 / Pass 2 **HW 三角** `DrawMeshTasksIndirect` + 计数 | `ClusterOcclusionPass1/2` | `cluster_mesh` P1/P2 |
| `32..35`, `36..39` | `128, 144` | Pass 1 / Pass 2 **HW 体素砖** `DrawMeshTasksIndirect` + 计数 | `ClusterOcclusionPass1/2` | `brick_mesh` P1/P2 |
| `40..43`, `44..47` | `160, 176` | 近/远级联 **三角阴影** `DrawMeshTasksIndirect` + 计数 | `cluster_instances` | `cluster_shadow_mesh` |
| `48..63` | `192..255` | 遥测计数器（访问 BVH 节点、选中组、P1/P2 簇、SW/HW 砖、Early-Z 拒绝/追踪数、总着色像素等） | 全管线 | 帧 `N - 2` 遥测 |
| `64..67`, `68..71` | `256, 272` | Pass 1 / Pass 2 **SW 体素砖** `DispatchIndirect` + 计数 | `ClusterOcclusionPass1/2` | `brick_depth_scatter` + `brick_soft_rast` |
| `72..75` | `288` | **远级联体素砖阴影** `DrawMeshTasksIndirect` + 计数（前半区 `[0..65536)`） | `cluster_instances` | `ShadowDepthPass_Far` |
| `76..81` | `304..327` | 6 类材质分桶每帧着色像素统计（`PBR/Toon/Fol/Wat/Em/Ter`） | `material_bin_reserve` | 帧 `N - 2` 遥测 |
| `82..85`, `86..89` | `328, 344` | Pass 1 / Pass 2 **HW 体素砖深度散布** `DispatchIndirect` + 计数 | `ClusterOcclusionPass1/2` | `brick_depth_scatter` (HW) |
| `90` | `360` | `ProxyOnly` 远景体素快路径发射计数 | `cluster_instances` | 遥测 |
| `92..95`, `96..99` | `368, 384` | Pass 1 / Pass 2 **SW 微三角** `DispatchIndirect`（1 WG/簇）+ 计数 | `ClusterOcclusionPass1/2` | `cluster_soft_rast` P1/P2 |
| `100` | `400` | SW 微三角总发射计数 | `ClusterOcclusionPass1/2` | 遥测 |
| `104..107`, `108..111` | `416, 432` | BVH Level 4 / 5 间接参数与节点计数 | `ClusterBvhLevel3..4` | `ClusterBvhLevel4..5` |
| `112..115`, `116` | `448, 464` | Pass 1 被 Hi-Z 遮挡的延迟 BVH 节点队列 + 剪枝统计 | `ClusterBvhLevel` (底 3 层) | `ClusterBvhRecover0` |
| `120..123`, `124..127` | `480, 496` | Pass 2 BVH 恢复步骤 1 / 2 间接参数队列 | `ClusterBvhRecover0..1` | `ClusterBvhRecover1..2` |
| `128..131` | `512` | **近级联体素砖阴影** `DrawMeshTasksIndirect` + 计数（后半区 `[65536..131072)`，与恢复队列严格隔离） | `cluster_instances` | `ShadowDepthPass_Near` |
| `132..135`, `136..139` | `528, 544` | BVH Level 6 / 7 间接参数与节点计数（支持最深 8 层 BVH8） | `ClusterBvhLevel5..6` | `ClusterBvhLevel6..7` |

---

## 三、离线构建阶段一：统一混合三角 + 体素 Cluster DAG 构建算法

入口函数为 `bake_mesh_dag_bvh(mesh, is_foliage, page_unit_base)`（`crates/engine-assets/src/dag_bvh.rs`）。核心思想直接对标 UE 5.7 `FClusterDAG::BuildDAG` + `ReduceGroup`：**三角形簇与体素砖簇共存于同一个多级 DAG 中**，每一层先聚类成组，再按组竞争决定“继续 QEM 简化为三角父簇”还是“原地体素化为 SGGX 体素父簇”，逐层向上规约直至根层仅剩 `<= 2` 簇。

### 3.1 LOD 0：Morton-3D 空间排序与 Meshlet 切分（`build_meshlets_from_tris`）

1. 计算全部有效三角形质心 $c_i = \frac{1}{3}(p_0 + p_1 + p_2)$ 的全局包围盒 $[b_{\min}, b_{\max}]$。
2. 将每个质心归一化到 10-bit 整数网格 $[0, 1023]^3$，经位交错 `expand_bits_10` 计算 30-bit Z-Order Morton 码：
   $$M(x, y, z) = \text{expand}_{10}(x) \mid (\text{expand}_{10}(y) \ll 1) \mid (\text{expand}_{10}(z) \ll 2)$$
3. 对三角形数组按 Morton 码排序，保证空间局部性（邻近三角形紧密相邻、共享顶点率高）。
4. 顺序扫描贪心封包 Meshlet，严格满足硬件 `VK_EXT_mesh_shader` 与 SW 光栅共享内存上限：
   - 单 Meshlet **最多 64 个唯一顶点**（`MAX_MESHLET_VERTS = 64`）
   - 单 Meshlet **最多 124 个三角形**（`MAX_MESHLET_TRIS = 124`）
   - 当加入当前三角形会导致顶点超 64 或面数超 124 时立即封包，计算其精确包围球 `bounds_sphere` 与局部 AABB `(box_center, box_extent)`。

### 3.2 同层聚类分组与 $O(N)$ Morton 窗口优化（`partition_clusters_into_groups`）

每层开始前，将当前层簇列表按类型分治成组（每组最多 4 簇，对应 4:1 的 DAG 归约扇入）：
- **三角簇分组（`group_tri_clusters`）**：
  1. 扫描所有三角簇的无向边 $(a, b)$，建立 `edge -> clusters[]` 倒排表，忽略度数 $> 8$ 的非流形退化边，累加得到簇间共享边权重邻接表 `adj[u][v]`。
  2. 贪心从最小未用索引 `start` 出发，每次优先吸收与当前组成员共享边数最多的邻居 `nb` 直至满 4 簇。
  3. **孤立微片（如 3D 松针）的 $O(N)$ 滑窗回退**：高精摄影测量针叶树（如 `fir_sapling_medium_a`，674,746 面 → 5,442 个孤立针叶簇）簇间几乎没有共享边。若无边邻居时全表扫描 `0..n`，复杂度将退化为 $O(N^2)$。利用 `indices_slice` 已经按 **Morton-3D 空间有序** 且所有下标 `< start` 均已被使用的特性，算法优先在局部滑窗 `(start + 1)..min(start + 192, n)` 内寻找质心距离最近的未用簇，仅当窗口全满时才回退扫描剩余尾部，将分组复杂度压回严格 $O(N)$（5,442 簇分组耗时 `< 2 ms`）。
- **体素簇分组（`group_spatial_clusters`）**：按 `bounds_sphere` 质心欧氏距离贪心聚合成 4 簇一组。

### 3.3 跨组边界锁定的 Garland-Heckbert QEM 半边塌缩（`simplify_group_qem`）

为了保证父层与子层在运行时任意混合切割时**绝不产生接缝裂缝**：
1. **全局边界顶点检测**：对同层所有三角组统计每个全局顶点归属的 `group_idx`；凡出现在 $\ge 2$ 个不同组中的顶点全部加入 `boundary_verts` 锁定集合。
2. **10 元 `f64` 二次误差矩阵初始化**：对组内每个非退化三角形平面 $ax + by + cz + d = 0$（单位法线），构造对称 $4 \times 4$ 平面二次型 $Q_f = \mathbf{p}\mathbf{p}^T$（仅存上三角 10 个 `f64` 防止数值消去），累加到三个顶点：
   $$Q_v = \sum_{f \ni v} Q_f, \qquad \text{eval}(Q, \mathbf{x}) = \mathbf{x}^T Q \mathbf{x} \ge 0$$
3. **半边塌缩优先队列**：
   - 遍历组内所有边 $(a, b)$；若两端均被锁定则跳过。
   - 若仅一端锁定，则**必须向锁定端塌缩**（保持边界几何比特级不动）；否则比较 `eval(Q_a + Q_b, p_a)` 与 `eval(Q_a + Q_b, p_b)`，保留误差更小的现有顶点（Half-Edge Collapse 不产生新顶点，避免膨胀全局顶点缓冲）。
   - 开放边界边（仅被 1 个三角形使用）施加 $4.0\times$ 惩罚 `border_pen`，并叠加微小边长正则项 $0.0025 \cdot \|p_a - p_b\|^2$ 抑制狭长退化条带。
4. **并查集塌缩循环**：不断弹出最小代价边，使用路径压缩并查集 `remap` 重映射相邻三角形并剔除退化面，直至存活面数达到目标 `target = max(group_tris / 2, 10)`。记录实际发生删面的最大二次误差，返回几何误差：
   $$e_{\text{qem}} = \max\!\left(\sqrt{\max Q_{\text{collapsed}}},\; 0.002\right)$$
   仅当成功压缩至少 20%（`out.len() * 5 <= in.len() * 4`）时认为 `qem_ok = true`。

### 3.4 植被三角 ↔ 体素竞争与 UE 5.7 亚像素误差模型（`NDAG` v8）

对标记为植被（`is_foliage && tri_total >= 48`）的三角组，按 UE 5.7 `ClusterDAG.cpp::ReduceGroup`（`SimplifyError = VoxelSize`）竞争 QEM 与体素化：

1. **尺度无关初始体素尺寸**（同时兼容 0.8m 地表花蕨、1.2m 摄影测量幼松放大 14× 与 8.7m–18m 高大冷杉）：
   $$v_{\min} = \max(0.008 H_{\text{mesh}},\; 0.006), \qquad v_{\text{init,max}} = \max(0.055 H_{\text{mesh}},\; 0.028)$$
   $$v_{\text{cand}} = \text{clamp}\!\left(\max\!\left(0.75\sqrt{\frac{A_{\text{group}}}{N_{\text{target}}}},\; 0.92 e_{\max},\; 0.032 R_{\text{group}},\; v_{\min}\right),\; v_{\min},\; v_{\text{init,max}}\right)$$
   其中 $H_{\text{mesh}} = y_{\max} - y_{\min}$，$N_{\text{target}} = \text{clamp}(\lfloor \frac{2}{5} N_{\text{tris}} \rfloor, 24, 128)$。
2. **体素化触发判定**：当 QEM 无法有效简化（`!qem_ok`，如大量离散 3D 松针片），或从 LOD 1 起满足 `cand_voxel_size < 1.5 * qem_new_err`，或到达 LOD 2+，或当前层已收敛至 $\le 2$ 簇时，立即触发 `choose_voxelize = true`，原地转化为 SGGX 体素簇。
3. **UE 5.7 `0.95×voxel_size` 亚像素误差递推**（彻底杜绝三角→体素切出大块体素）：
   - **Path A（三角 → 体素首跳）**：
     $$e_{\text{new}} = \max\!\left(1.45 e_{\max} + 0.0022 H_{\text{mesh}},\; 0.95 v_{\text{cand}},\; 0.015 R_{\text{group}}\right)$$
   - **Path B（体素 → 更粗体素）**：
     $$v_{\text{next}} = \min\!\left(\max(1.50 v_{\text{child}},\; 1.15 e_{\max},\; 0.012 H_{\text{mesh}}),\; \max(0.115 H_{\text{mesh}},\; 0.055)\right)$$
     $$e_{\text{new}} = \max\!\left(1.52 e_{\max} + 0.003 H_{\text{mesh}},\; 0.95 v_{\text{next}}\right)$$
   - 配合运行时植被切分阈值 $T_f = 0.82 \times 1.65 = 1.353\text{ px}$，全场景任意距离上的单个体素单元严格保持 **`<= 1.42 px`（中位约 `0.98 px` 亚像素级）**，视觉尺度与真实 3D 针叶逐像素齐平。

### 3.5 UE 5.7 反膨胀体素化（`MeshRayGrid` + 盒内裁剪 `GenerateRay` + Crofton `CoverageHeap`）

为彻底消除传统体素化“体素比叶片大一圈”的蓬松膨胀问题，`NDAG` v8 逐行对齐 UE 5.7 `Cluster.cpp::Voxelize`（`NumRays = 16`、`RayBackUp = 0.0`、`bVoxelOpacity = false`）：

1. **LOD-0 全网格 3D CSR 空间光追加速网格（`MeshRayGrid`）**：
   - 在 `bake_mesh_dag_bvh` 开头为每套植被资产构建一次紧凑 3D CSR 加速结构（最长轴 `<= 56` 格，零哈希表查找，支持 3D Amanatides–Woo DDA 精确最近命中查询），对应 UE 5.7 `DAG.RayTracingScene`。
   - **所有体素层（含 Path B 粗父层）均直接向原始 LOD-0 真实叶片三角形发射光线**，彻底摒弃对子体素盒叠乘模糊的旧做法，杜绝粗 LOD 逐级膨胀与跨 UV 岛漂移。
2. **精确 13 轴 Akenine-Möller Triangle–AABB SAT 分箱（`tri_intersects_box`）**：
   - 替代粗糙 AABB+平面距测试，对应 UE `VoxelizeTri26`，斜向细针叶仅写入其真实相交的体素格，零外圈空气格残留。
3. **严格体素立方体裁剪的 UE `GenerateRay`（`Cluster.cpp:1533-1570`）**：
   - 每候选题素使用 4D 低差异 R-序列 + Duff 2017 正交基，在垂直于球面随机方向的半径 $\frac{\sqrt{3}}{2}v$ 圆盘上采样，并与体素精确立方体 $[-0.5v, +0.5v]^3$ 求交裁剪（`RayBackUp = 0.0`，丢弃未击中立方体的样本，严格仅追踪 $[t_{\text{enter}}, t_{\text{exit}}]$），保证射线绝不越界击中相邻格的叶片。
   - **零命中空气格即刻丢弃**：`hit_count == 0` 的体素立即移除（记录位置到 `extra_voxels` 供粗父层使用），绝不伪造兜底覆盖率；命中体素严格记录纯 Crofton 投影覆盖率 `coverage = hit_count / ray_count`、对称 SGGX 协方差 `NDF /= ray_count` 与精确命中三角形重心 UV。
4. **Crofton 面积守恒 `CoverageHeap`（`run_coverage_heap_reduction`）**：
   - 由于单个实心立方体的全向平均投影面积为 $1.5v^2$（薄平面叶片为 $0.5A$），纯 `HitCount / RayCount` 恰好等于“格内叶片平均投影面积 / 单个立方体平均投影面积”。按 UE 5.7 `while (grid.len() > floor(CoverageSum))` 持续弹出覆盖率最低的外圈微体素，使最终存活的实心体素总轮廓面积**精确等于原叶片总轮廓面积**！
   - 弹出体素按纯 `SelfData.NDF.ProjectedArea(dir)` 权重向存活 26-邻域传递覆盖率（`Src + Dst - Src * Dst`）、UE 精确 `SrcBlend / DstBlend` SGGX NDF 混合与离散概率 UV 选择（绝不跨 UV 岛线性平均），并完整保留至首父簇 `extra_voxels`。
5. **`4×4×4` 稀疏砖与 `ReverseBrickBits` 打包（`pack_voxels_into_clusters`）**：
   - 按 `div_euclid(4)` 归入空间 `4×4×4` 砖，每砖统计覆盖率加权主导骨骼 `joint_idx`（`0..11`）。
   - 对每个存活单元做 Jacobi 特征分解拟合各向同性 SGGX `(AvgNormal, alpha)`，编码 26 邻域体积 AO 与 6 面暴露掩码写入 `GpuVoxelCell`。
   - 将 64-bit 占位掩码按位翻转存储为 `rev_occ = occ.reverse_bits()`，按砖质心 Morton 排序后每 16 砖封包为一个 `GpuMeshlet`（`MESHLET_FLAG_VOXEL_BRICKS`）。

### 3.6 `NaniteEncodeSkinning` 簇与体素骨骼编码

- **三角簇（`compute_tri_cluster_bone_influences`）**：累加簇内所有顶点的 4 关节权重，截断保留权重最高的前 12 根骨骼，编码 `(bone << 8) | w8` 写入 `cluster_bone_influences[]`，同时置位 32-bit `bone_mask`。
- **体素簇（`compute_voxel_cluster_bone_influences`）**：聚合簇内所有体素的骨骼票数，对前 4 根骨骼调用最大余数法 `quantize_weights_u8` 保证量化权重严格求和等于 `255`，供 GPU `SampleVoxelPerClusterSkinningTransform` 单次加权混合使用。

---

## 四、离线构建阶段二：单层根部 LOD 分桶的 8 路空间 BVH（`build_bvh8`）

完成全部 LOD 层级的组构建并连续打包 `all_groups[]` 与 `gpu_meshlets[]` 后，`build_bvh8(&all_groups, &group_boxes)` 在所有组上构建一棵**最多 8 路扇出（`MAX_BVH_FANOUT = 8`）的扁平化 GPU BVH**。

### 4.1 为什么“纯空间划分 BVH”在高精树上会导致剪枝崩塌？

若直接把 `LOD 0`（1,361 组，`parent_error = 0.049m`）与 `LOD 6`（根组，`parent_error = +∞`）混在一起仅按空间坐标 $(x, y, z)$ 划分：
- 只要某空间八分块里混入了 1 个粗级或根级组，其父节点的 `node.max_error = max(children)` 就会被污染为大值甚至 `INFINITY`。
- 运行时即便树在 400m 之外（只需要 1 个粗体素簇），GPU 仍无法在高层剪掉 LOD 0/1 的 1,700 个细组，被迫沿着 BVH 一路展开到全部细叶节点再逐个丢弃。在 Kovir 场景实测中，纯空间划分曾导致每帧 BVH8 访问膨胀至 **349 万节点**。

### 4.2 单层根部 LOD 分桶算法（Single-Level LOD-Stratified BVH8）

对标 UE 5.7 `NaniteBuilder::BuildHierarchy`，`build_bvh8` 采用**仅在根节点执行一次 LOD 分桶 + 桶内纯空间 8 路划分**策略：

```rust
// 伪代码（精确对应 crates/engine-assets/src/dag_bvh.rs::build_bvh8）
fn build_rec(groups, group_boxes, ids, allow_lod_split) -> BuildNode {
    if ids.len() == 1 { return make_leaf(ids[0]); }
    if ids.len() <= 8 { return merge_children(ids.map(make_leaf)); }

    // 1. 仅在根节点（allow_lod_split == true）按 lod_level 划入 <= 8 个桶
    //    绝不浪费第 2 层树高做二次 LOD 分带，保证 685k 树深度 <= 7！
    if allow_lod_split && min_lod < max_lod {
        buckets[min(g.lod_level - min_lod, 7)].push(id);
        return merge_children(buckets.map(|b| build_rec(..., b, false)));
    }

    // 2. 桶内全部组处于相同（或相邻粗级）LOD：按质心最长轴排序并 8 路均分
    axis = argmax(cmax - cmin);
    ids.sort_by(groups[id].bounds_sphere[axis]);
    return merge_children(ids.chunks(ceil(ids.len() / 8)).map(|s| build_rec(..., s, false)));
}
```

1. **严格隔离误差上界**：根节点 Child 0 包含全部 LOD 0 组，其 `max_error` 严格等于 `max(LOD0.parent_error) ≈ 0.049m`。树距相机超过 63m 时，GPU 在 **BVH Level 0 的单次测试中即可整棵剪掉全部 1,361 个 LOD 0 细组**！
2. **属性自底向上归并**：每个内部节点通过 `merge_children` 精确合并四项元数据：
   - `bounds_sphere = merge_spheres(...)`（最小外接合并球）
   - `lod_sphere = merge_spheres(...)`
   - `(box_center, box_extent) = merge_aabb(...)`
   - `bone_mask |= ch.bone_mask`（子树所有受影响骨骼并集，供 GPU `skinBvhNodeBounds` 零遗漏蒙皮扩展）
   - `max_error = max(ch.max_error)`
3. **BFS 层序展平**：使用 `VecDeque` 按广度优先遍历将树展平为连续数组 `flat: Vec<GpuBvhNode>`，保证同一父节点的最多 8 个子节点严格位于 `first_child .. first_child + child_count` 的连续显存中，使 GPU 8 线程并行读取完全合并访存（Coalesced Memory Read）。

---

## 五、运行时 GPU 筛选全流水线（Runtime GPU-Driven Selection）

整个运行时筛选完全在 GPU 上以 **零 CPU 回读、全间接调度（`vkCmdDispatchIndirect` / `vkCmdDrawMeshTasksIndirectEXT`）** 执行，串联 `cluster_instances` → 自适应 `cluster_bvh` → `cluster_occlusion` → `brick_depth_prefix/scatter` → Pass 1 光栅 → `hiz_build` → Pass 2 恢复闭环。

### 5.1 Stage 0：实例播种、ProxyOnly 快路径与阴影发射（`cluster_instances.slang`）

每个线程处理一个持久化 `GpuOnly` 96B `GpuDrawInstance`（1 线程/实例，`[numthreads(64, 1, 1)]`）：

1. **蒙皮根节点包围球与视锥判定**：
   - 调用 `skinBvhNodeBounds(skin_mats, cam, inst, bvh[0], center, radius)`：遍历 `node.bone_mask` 的每一个置位比特（`firstbitlow` + `mask &= mask - 1`），用每根骨骼矩阵变换局部 AABB 中心与绝对值半长 `transformAabbExtent(bm, ext)` 并取全局并集包络，保证大风摆动树冠绝不误剔除。
   - 测试 5 平面 Reverse-Z 相机视锥 `vis_main`、近阴影正交框（`±100m`）`want_near`、远阴影正交框（`±720m` 且半径 $\ge 5\text{ m}$）`want_far`。
2. **O(1) 根体素簇检测**：
   - 由于 `bake_mesh_dag_bvh` 严格按 LOD 升序发射组，根组必然位于 `groups[]` 尾部。着色器仅扫描最后最多 8 个组（`root_start = max(group_count - 8, 0)`）即可 O(1) 确认 `has_voxel_root`，彻底消除对 1,800+ 组高精树的线性扫描。
3. **主视角双路分流**：
   - **路径 1A（`ProxyOnly` 远景 SGGX 快路径，660m–2,050m）**：若实例带有 `HLOD_PROXY` 标记（`flags & 8`）且存在根体素簇，**完全跳过 BVH8 遍历**，仅扫描最后 `<= 24` 个粗体素组，按 `PROXY_VOXEL_THRESH_PX = 1.35`（与 `LoadedDormant` 植被阈值 `0.82 × 1.65 = 1.353 px` 严格齐平，660m 分块边界零跳变）直接切割并将 SGGX 体素簇推入 `cluster_candidates_buf`（`args[19]`，容量 `2,097,152`）。
   - **路径 1B（近/中景完整实例）**：对所有 `vis_main && !main_via_proxy_voxels` 实例执行 Subgroup 聚合（`WaveActiveCountBits` / `WavePrefixCountBits` + 仅首活跃 Lane 执行 1 次 `InterlockedAdd(args[3])`），将 `(inst_idx, 0)` 写入 `bvh_nodes_a_buf`（容量 `1,048,576`）作为 BVH Level 0 种子。
4. **阴影双轨发射**：
   - **植被近/远双级联 SGGX 体素砖阴影**：将 `MAX_BRICK_JOBS = 524,288` 槽的 `shadow_far_bricks_buf` 均分为两半（各 `262,144` WG，最多承载 `2,097,152` 阴影体素砖/级联，零原子竞争溢出）：
     - 远级联（`[0..262144)`，`args[72..76]`）：直接扫描尾部 `root_start..group_count` 发射根体素砖，每 8 砖打包 1 个 Mesh Workgroup。
     - 近级联（`[262144..524288)`，`args[128..132]`）：扫描尾部最多 48 组，按 `NEAR_VOX_ERR_M = 0.20` 选取细粒度体素砖写入 `brick_shadow_mesh`（以 10cm 阴影纹素精度投射 12 骨骼动态树影，相比 685k 针叶三角阴影提速 **360×** 且零溢出）。
   - **硬表面栈式 `O(log N)` BVH8 阴影遍历**：使用寄存器栈 `uint stack[32]` 从 `bvh[0]` 下钻，按 `node.max_error * sc <= min_err_thresh`（近 `0.22m` / 远 `2.00m`）与正交阴影框提前剪枝整棵子树，叶节点精准筛选 `self_err <= thresh < parent_err` 的三角 Meshlet 发射到 `shadow_near/far_clusters_buf`。

### 5.2 Stage 1：自适应 1–8 层 8 路间接 BVH 遍历与 DAG 切割（`cluster_bvh.slang`）

Render Thread 根据当前场景最大树深 `bvh_levels = max_scene_bvh_depth.clamp(1, 8)` 动态发射 1–8 个 `ComputeIndirect` Pass，在 `bvh_nodes_a_buf` 与 `bvh_nodes_b_buf` 间 Ping-Pong 交替（槽位 `[0, 4, 8, 12, 104, 108, 132, 136]`；空层间接参数为 0，GPU 零开销跳过）。

1. **8-Lane 零发散工作组映射**：
   - 每个 Workgroup 含 64 线程，恰好处理 `BVH_NODES_PER_WG = 8` 个父节点，每个父节点的 8 个子槽由连续 8 个线程负责：
     $$\text{node\_job\_idx} = \text{groupID}.x \times 8 + \lfloor \text{gtid}.x / 8 \rfloor, \qquad \text{lane} = \text{gtid}.x \bmod 8$$
2. **四级节点剪枝**：
   - `skinBvhNodeBounds` 实时计算蒙皮后世界包围球 `(world_c, world_r)`。
   - **视锥 + 子树误差剪枝**：`sphereVisibleFrustum && projectErrorPixels(node.lod_sphere, node.max_error) > cut_thresh`（硬表面 `T = 1.65 px`；植被在 `NDAG` v8 中采用反膨胀 UE 5.7 体素化与 `0.95 * voxel_size` 误差，运行期取 `cut_thresh = 0.82 * 1.65 = 1.353 px`，使所有体素单元严格保持 `<= 1.42 px`、中位约 `0.98 px` 真正亚像素级微体素精度，同时保持 `SWBr` 零溢出并与 660m `ProxyOnly` `1.35 px` 无缝衔接）。
   - **节点级双趟 Hi-Z 遮挡剔除**：仅在底部 3 层（`bvh_levels - lvl <= 3`）开启，确保 Pass 2 的 3 步恢复（`ClusterBvhRecover0/1/2`）必定能将所有被延迟的内部节点完整展开至叶节点！Pass 1 被 `sphereOccludedByHiZ(..., use_prev_rebase=true)` 判遮的内部节点经 Wave 聚合写入 `bvh_deferred_buf`（`args[112..116]`）。
   - **存活内部节点下钻**：Wave 聚合写入下一级 Ping-Pong 缓冲并更新下一级 `publishComputeIndirect`。
3. **叶节点无裂缝 DAG 切割 + 流式驻留兜底**：
   - 当 `node.child_count == 0` 时取出 `grp = groups[node.first_child_or_group]`。
   - 若组含流式页号 `page_unit_id != 0xFFFFFFFF`，向 `feedback_buf[28..31]` 原子置位提交 GPU 需求掩码。
   - **祖先闭合驻留门控**：非根组检查 `isPageUnitResident(cam, grp.page_unit_id)`；若存在 `finer_group_hint` 且其细页尚未驻留，则置 `finer_not_resident = true`，将本组强制作为最细叶渲染防止破洞。
   - **严格水密单调阶跃切割（UE 5.7 官方方案，硬表面与植被统一）**：
     - 对所有几何统一执行精确单调切割 `self_px <= cut_thresh < parent_px`（`packed_fade = 0xFFFF0000` 全覆盖），彻底取消在运动/摆动植被上制造棋盘噪点、重叠深度竞争与额外 33% BVH 访问开销的屏幕空间抖动过渡带；同时在体素 DDA 内环完全移除冗余屏幕空间白噪声抛硬币（离线 `CoverageHeap` 已完成覆盖率守恒压缩，与 UE 5.7 `ClusterTraceBricks` 逐比特一致），并补齐 `NaniteRasterizer.usf:1268` 的 `0.04` 体素单位入/出射内缩偏置与 `+31` SW 砖包围盒上限。

### 5.3 Stage 2：簇级双趟 Hi-Z 遮挡与 4 路光栅分流（`cluster_occlusion.slang`）

读取 `cluster_candidates_buf`（Pass 1）或 `cluster_deferred_buf`（Pass 2），对每个候选簇执行精细筛选与路由：

1. **簇级精确蒙皮包围盒（`skinClusterBounds`）**：
   - **三角簇**：遍历 `cluster_bone_influences` 中所有影响骨骼，计算变换后局部 AABB 的保守并集包络。
   - **体素簇**：按量化权重加权混合所有影响骨骼的变换矩阵，精确变换局部 AABB（匹配 UE `SampleVoxelPerClusterSkinningTransform`）。
2. **簇级 Reverse-Z Hi-Z 遮挡算法（`sphereOccludedByHiZ`）**：
   - 若为 Pass 1（`use_prev_rebase = true`），先将中心点从当帧相机空间重投影到上帧相机空间：`c += (cam_pos - prev_cam_pos)`，乘以上帧保存在 Hi-Z Footer 的 `prev_view_proj`；Pass 2 直接使用 Mid-Hi-Z Footer 中的当帧 `view_proj`。
   - 投影包围球外接立方体 8 个角点到 NDC，记录屏幕矩形 `[ndc_lo, ndc_hi]` 与**最近 Reverse-Z 深度** `nearest_z = max(ndc.z)`（若任意角点靠近近平面 `clip.w <= 0.05` 或超出屏幕 99% 边界，保守返回未遮挡）。
   - 循环降采样直至覆盖区域满足 `<= 2×2` 纹素，取这最多 4 个 Hi-Z 纹素的**最小值** `farthest = min(...)`（在 Reverse-Z `1=近, 0=无穷远` 下，最小值即遮挡体最远保守深度）。
   - 当 `(nearest_z + 1.2e-5) < farthest` 时判定严格被遮挡：Pass 1 将该簇经 Wave 聚合压入 `cluster_deferred_buf`（`args[20..23]`），Pass 2 则直接丢弃。
3. **4 路自适应软硬件光栅分流**：
   - **三角簇分流**（计算集群屏幕投影直径 `cluster_px = 2 * world_r * focal_px / dist`）：
     - **Compute SW 微三角光栅器（`cluster_soft_rast.slang`）**：非 Alpha-Cutout（`alpha_cutoff == 0`）、`cluster_px <= 24.0 px` 且远离近平面（`dist_center > 2.5 * world_r + 6.0`）→ 写入 `soft_tri_buf`（`args[92..95]` / `args[96..99]`）。1 Workgroup 处理 1 簇，64 线程协作投影 `<= 64` 顶点到 `groupshared`，随后以 24.8 定点无裂缝扫描线直接 `InterlockedMax` 写 `VisBuffer64`，彻底消除亚像素三角形的硬件 2×2 Quad 辅助像素浪费（实测承接 **67%–82%** 场景三角簇！）。
     - **HW `VK_EXT_mesh_shader`（`cluster_mesh.slang`）**：大屏幕三角簇（`> 24 px`）或带 Alpha 镂空的材质 → 写入 `cluster_vis_buf`（`args[24..27]` / `args[28..31]`）。
   - **体素砖簇分流**（按单砖世界边长 `4 * voxel_size * sc` 投影屏幕像素 `brick_px`）：
     - **Compute SW 体素砖（`brick_soft_rast.slang`）**：`brick_px <= 11.5 px` → 逐砖展开写入 `brick_soft_unsorted_buf`（`args[64..67]` / `args[68..71]`），每项 `job.z` 高 8 位打入 64 级对数深度桶标签 `depth_bucket << 24`。
     - **HW `VK_EXT_mesh_shader` 体素砖（`brick_mesh.slang`）**：`brick_px > 11.5 px` → 每 8 砖打包 1 组写入 `brick_vis_unsorted_buf`（`args[32..35]` / `args[36..39]`），同样打入 `depth_bucket << 24`。
   - **对数深度桶公式（`depthToBucket`）**：
     $$b = \text{clamp}\!\left(\left\lfloor 64 \cdot \frac{\log_2(\text{clamp}(z_{\text{view}},\, 2.0,\, 2500.0)) - \log_2(2.0)}{\log_2(2500.0) - \log_2(2.0)} \right\rfloor,\; 0,\; 63\right)$$
     并在直方图缓冲区 `depth_buckets_buf[block * 64 + b]` 累加计数。

### 5.4 Stage 2B：64 深度桶前向后排序（`brick_depth_prefix` & `brick_depth_scatter`）

为最大化深森林重叠树冠的光栅 Early-Z 拒绝率，在 HW/SW 体素砖光栅化之前执行两步极轻量排序：

1. **单 Workgroup Blelloch 排他前缀和（`brick_depth_prefix.slang`）**：仅派发 `[2, 1, 1]`（Group 0 处理 SW 砖、Group 1 处理 HW 砖），64 线程在 `groupshared s_scan[64]` 内完成 6 轮上扫 + 6 轮下扫，将计数数组原地转为桶 `0`（最近）到桶 `63`（最远）的排他起始偏移。
2. **Wave 标量化散布（`brick_depth_scatter.slang`）与 UE 5.7 波级工作重分配（`brick_soft_rast.slang`）**：
   - `brick_depth_scatter.slang` 复刻 UE `ScalarizeForEachMatching` 循环——每个 Wave 内相同 `depth_bucket` 的线程自动归组，仅由首 Lane 对 `offsets[block + bucket]` 执行 **1 次 `InterlockedAdd`**，剥离 `job.z` 高 8 位桶标后写入严格由近到远排好序的 `brick_soft_pass1/2_buf`（容量 `MAX_SOFT_BRICKS = 3,932,160`，`61,440` 个 64-砖 WG 严格低于 Vulkan 最小 `65,535` 派发上限且完整装入 `packVisBrick` 22-bit 索引）与 `brick_vis_pass1/2_buf`。
   - `brick_soft_rast.slang` 完整移植 UE 5.7 `NaniteRasterizer.usf::ClusterTraceBricks` 的 **`BRICK_TRACE_WORK_REDISTRIBUTION` + `BRICK_TRACE_APPROXIMATE_DIVIDE`**：
     1. **`[numthreads(32, 1, 1)]` 单波双半批（64 砖/WG）**：每波顺序处理 2 批 32 砖，既与现有 64-砖间接派发步幅零改动兼容，又保证 `GroupMemoryBarrierWithGroupSync()` 在 Wave32/Wave64 显卡上 100% 无死锁；
     2. **精确像素中心砖包围盒（`NaniteRasterizer.usf:1646-1647`）**：以 `floor(px_lo + 0.5) .. floor(px_hi - 0.5)`（闭区间）取代 `floor/ceil`，彻底消除每块远景微砖外圈 1 像素冗余裙边，对不覆盖任何像素中心的亚像素微砖直接 0 开销剔除；
     3. **微砖前置 Early-Z 拒算 + 3 KiB LDS 参数表**：对 `<= 4 px` 微砖在求 `invert3x3` 之前先查 `vis64_buf` 直接拒算，存活砖将 96B 光线追踪参数写入 `groupshared sBrick[32]`，显著降低 DDA 循环 VGPR 压力；
     4. **UE `GroupWorkEnd` 区间扫描 + 64 槽环形队列批刷**：通过 `scan32` 展开全波像素总数，按 1 周期位精确倒数乘法 `(brick_thread * inv_rw) >> 15`（`rw, rh <= 31`）定位砖像素坐标并执行逐像素 `OcclusionTestPixel` Early-Z 过滤，将存活像素紧致压入 `sQueue[64]`，每满 32 像素以 100% SIMD 占用同步冲刷 DDA（彻底消除大砖/小砖混编造成的 Warp 尾部长拖发散）。实测 Kovir 森林在 `2.81M` SW 砖/帧重负载下 Early-Z 拒绝率仍达 **83.9%**。

### 5.5 Pass 1 → Mid-Hi-Z → Pass 2 完整恢复闭环

1. **Pass 1 光栅化**：依次执行 `ClusterSoftRastPass1`（SW 微三角）、`BrickSoftRastPass1`（已按深度桶排序的 SW 砖）以及 `GeometryVisPass1`（传统地形/水面 + HW `cluster_mesh` + HW `brick_mesh`），全部原子写入同一张 64-bit `vis64_buf`（高 32 位 `asuint(rev_z)`，低 32 位 4 类 `vis_id`）。
2. **Mid-Frame Hi-Z 构建（`hiz_build.slang`）**：Mip 0 直接从 `vis64_buf` 右移 32 位提取 **HW + SW 混合后的完整当帧深度**，逐级做 $2 \times 2$ `min` 保守降采样，最终 $1 \times 1$ Mip 将当帧 `view_proj`、`camera_world_pos` 与有效标志写入 Hi-Z Footer。
3. **Pass 2 零漏画恢复**：
   - 运行 `ClusterBvhRecover0/1/2`（`pass_mode = 1`），用当帧 Mid-Hi-Z 复测 `bvh_deferred_buf` 并展开所有新露出的子树，叶簇追加至 `cluster_deferred_buf`（`args[20..23]`）。
   - 运行 `ClusterOcclusionPass2_Recover`（`pass_mode = 1`），复测全部延迟簇并分流至 Pass 2 四路队列。
   - 执行 `BrickDepthPrefixPass2` + `BrickDepthScatterPass2` + Pass 2 SW/HW 补画。
4. **Final Hi-Z 构建**：从完整的双趟 `vis64_buf` 构建最终当帧 Hi-Z，一方面作为下一帧 Pass 1 的遮挡基线，另一方面直接供本帧半分辨率 HZB GTAO 与 4 步屏幕空间接触阴影消费。

---

## 六、Kovir 53.4 亿源面实战中的五个关键算法调优复盘

在将 3.2 km Kovir 峡湾森林从 ~180 面程序化锥树升级为 9 变体 Poly Haven CC0 摄影测量 3D 针叶树（单树最高 **685,046 面**、主视角 **53.39 亿源三角面/帧**）的过程中，我们通过实测基准、逐帧闪烁热力图审图与对照 UE 5.7 源码，定位并解决了五类极具代表性的工程瓶颈：

| 痛点现象 | 根因定位 | 算法与架构级修复 | 实测收益（RTX 5070 · 1080p） |
| :--- | :--- | :--- | :--- |
| **1. 685k 面树离线烘焙极慢** | 离散 3D 松针簇几乎无共享边，`group_tri_clusters` 无邻接回退退化为 $O(N^2)$ 全表扫描 | 利用 Morton 排序后局部有序性，增加 `(start+1)..(start+192)` $O(N)$ 滑窗优先搜索 + 单格超 64 面步长抽样 | 全三场景 **178 个 DAG** 离线总烘焙耗时压至 **8.53 秒** |
| **2. 高精树远景队列溢出裁掉帆船船体** | ① 初始体素误差取 `1.35×voxel_size` 过高，导致 685k 树 229m 内都留在 LOD 0（5,442 簇/树）；② 纯空间 BVH 混入粗级 `∞` 误差破坏剪枝 | ① 改为符合 Nyquist 半体素半径的 `0.38×voxel_size` 误差梯度；② `build_bvh8` 升级为**单层根部 LOD 分桶 BVH8**；③ 自适应 BVH 遍历扩展至 **1–8 层** | BVH8 访问量骤降 **3.6×**，DAG 组降 **3.5×**，船体与密林完整渲染 |
| **3. 高精树近景阴影三角形爆炸** | `has_voxel_root` 植被近级联（±100m）沿三角路径吐出全部 LOD 0 针叶（单树 5,442 簇） | 在 `cluster_instances` + `brick_shadow_mesh` 落地 UE 5.7 **近/远双级联体素砖阴影**（共享缓冲双半区，独立 `args[128..132]` 避免与 BVH 恢复槽位冲突） | 近景植被阴影工作量降 **360×**，Vulkan Validation Layer **0 错误** |
| **4. 中距离体素砖硬件光栅开销偏高** | 6.5–11.5 px 细体素砖落入 HW `brick_mesh` 触发 2×2 Quad 辅助像素开销 | 将 SW/HW 体素砖分流阈值由 `6.5 px` 调优至 `11.5 px`，充分发挥 64 深度桶早停优势 | 深度桶 Early-Z 拒绝率 **86.7%–88.6%**，Hi-Z 净剔除 **55.7%** |
| **5. Kovir 森林几何逐帧闪烁、三角↔体素断层、SW 波级发散与体素蓬松大一圈** | ① 植被体素 DDA 多余白噪声 + 宽幅抖动 LOD 带；② 重负载队列原子溢出；③ `Bloom`/`CAS` 在 Pre-TAA 采样；④ 贴图体素假 `vox_ao`、跨 UV 岛平均与 SGGX/IBL 能量不匹配；⑤ 原始 1-brick/lane SW 光栅器存在 Warp 尾发散与 `floor/ceil` 1px 裙边；⑥ 体素光追射线越界伸出立方体 `0.366v`、零命中空气格伪造覆盖率、粗 LOD 盒叠乘膨胀及 `0.62v` 误差导致体素比叶片“明显大一圈” | 全面对齐 UE 5.7 源码重构：① 取消植被抖动带与白噪声，补齐 `0.04` 掠射偏置；② 扩容零溢出队列（`2M/524k/524k/3.93M`）；③ 按 `PostProcessing.cpp` 重排为 **`TAA(LinearToGCS) → Exposure → Bloom → Post-TAA CAS → ACES`**；④ 统一三角↔SGGX 双面 BRDF/IBL 能量并移除假 `vox_ao`；⑤ 移植 `NaniteRasterizer.usf::ClusterTraceBricks` **`BRICK_TRACE_WORK_REDISTRIBUTION` + 像素中心包围盒 + 1 周期倒数除法**；⑥ 升级 **`NDAG` v8 反膨胀体素化**：13 轴 SAT 分箱 + LOD-0 `MeshRayGrid` 全层直追原叶片 + 盒内裁剪 `GenerateRay` + 零命中剔除 + Crofton `CoverageHeap` 面积守恒收敛 + `0.95×voxel_size` 亚像素误差（运行期 `1.35 px` → 单格 `<= 1.42 px` / 中位 `0.98 px`） | 体素总单元降 **20%**、林冠剪影收紧 **11.3%** 彻底消除“大一圈”膨胀感；1080p `valdrest_steady_sun` 严重闪烁创历史新低 **`0.00%`（仅 11 px）**、`Peak osc` 降至 **`53.8/255`**；**Kovir 1080p 首次突破 60.8 FPS（16.44 ms/f，+6.3 FPS）** / Skybridge **125.4 FPS** / Citadel **119.1 FPS**，Vulkan 校验 **0 错误** |

---

## 七、P2 更新：NDAG v10 簇页级按需流式与 GPU 零展平装配体

本章汇总几何 P2 对运行时筛选流水线的改动（实现细节与实测见 [refactor_progress.md](refactor_progress.md) P2-1 ~ P2-4）。

### 7.1 簇寻址：从全局 `meshlet_idx` 到物理页打包索引

- 所有簇队列（候选、可见、软光栅、体素砖、阴影）的 `job.y` 不再是资产内全局簇号，而是 32-bit 打包值：`bit31 = 是否根页`、`bits 9..30 = 物理槽位`、`bits 0..8 = 页内簇号`。根页步长 64 KiB，流式页步长 128 KiB。
- `fetchPagedCluster(cam, packed)` 先由打包值算出页基址，再读 64 B 页头取得各段偏移，最后读 `GpuMeshlet`；顶点、三角、体素砖、体素单元与骨骼影响都相对于同一页基址寻址，不存在任何跨页间接查表。
- `VisBuffer64` 位布局完全不变：可见性 ID 仍只存队列槽位，材质解析时回读队列 `job` 即可得到打包簇地址。

### 7.2 叶组选择与流式反馈

`cluster_bvh.slang` 的叶节点处理变为：

1. 组 `resident_page_cluster == 0xFFFFFFFF`（所在页未驻留）则整组跳过——其祖先中必有携带 `STREAMING_LEAF` 的簇正在代替它绘制。
2. 对组内每个簇计算 `self_px`：
   - `self_px <= T`：正常选中（原无裂缝切割条件）。
   - `self_px > T` 且簇带 `MESHLET_FLAG_STREAMING_LEAF`：它想细化但子页不在显存，于是**仍然选中自己**作为水密回退，同时调用 `emitGeomPageRequest(runtime_asset_id, flags >> 16, self_px)`。
   - 其余 `self_px > T` 的簇跳过（更细一层会负责）。
3. 有簇被选中时 `markGeomPageUsed` 置位该页的保活位。

页请求在 GPU 侧用 1024 槽开放寻址哈希（`InterlockedCompareExchange`，最多 8 次线性探测）去重，唯一请求连同优先级 `clamp(self_px * 16)` 写入压缩列表；CPU 在 `N - 2` 帧回读列表与 2,048-bit 保活位图。阴影 BVH8 遍历使用同样的 `STREAMING_LEAF` 回退规则，保证主视图与阴影切到同一水密截面。

### 7.3 CPU 流式状态机（`geometry_streaming.rs`）

```mermaid
stateDiagram-v2
    [*] --> OnDisk
    OnDisk --> Pending: GPU 请求 / 子页依赖\n(在途+就绪 < MAX_PENDING_PAGES)
    Pending --> Ready: DiskIoService 读完 + CRC32 通过
    Ready --> Resident: 父依赖页已驻留 且 有空闲槽或可淘汰页\n-> 上传页体 + FFixupChunk 安装
    Ready --> OnDisk: 连续 6 帧未再被请求 (老化)
    Resident --> Resident: 保活位置位 -> LRU 触碰自身与全部祖先
    Resident --> OnDisk: 无子页驻留 且 最近使用帧已完成 -> LRU 淘汰\n-> FFixupChunk 卸载
```

- **去重**：页面从提交读请求到安装（或老化丢弃）期间始终处于 pending，绝不重复读盘。
- **有界在途**：`MAX_PENDING_PAGES = 128`（CPU 侧 ≤ 16 MiB），请求按优先级降序处理，超出预算的请求直接丢弃，由下一帧 GPU 反馈重新发出。
- **拓扑顺序**：请求时先递归提交缺失的父依赖页（优先级 +1，对应 UE `AddParentRequests`）；安装时校验全部父依赖已驻留；淘汰只选 `child_resident_count == 0` 的页。
- **LRU 键**：`(last_used_timeline << 8) | lod_level`，同一时间戳下优先淘汰最细 LOD；`last_used_timeline > completed_timeline` 的页仍被在途 GPU 帧引用，不可淘汰。
- **零 WAW 修补**：同一帧中，落在本帧正在上传页体内的 4 字节修补直接改写页体字节，其余修补经 `BTreeMap<(buffer, offset)>` 去重，因此 Transfer 队列内不存在重叠写入。

### 7.4 GPU 零展平 Nanite Assemblies

- `GpuDrawInstance.assembly_transform_count > 0` 的实例在 `cluster_instances.slang` 中先用实例包围球做视锥与两级阴影粗剔除，再对每个部件槽 `part_slot = offset + p` 独立执行“根组早停 / BVH 播种 / 阴影遍历”。BVH 队列扩为 `uint4(inst, node, part_slot, 0)`，候选与光栅队列把 `part_slot` 放在 `job.w`。
- `resolveAssemblyEffective` 为每个部件给出两套矩阵：
  - **LOD 矩阵** `instModel * part_local`（不含骨骼），用于全部 `projectErrorPixels`，保证风摆时 DAG 截面不随骨骼抖动；
  - **几何矩阵** `instModel * Orthogonalize(bone_cur * part_local)`，用于包围体剔除与 HW/SW 光栅化。`Orthogonalize` 为 Modified Gram-Schmidt：保留各轴长度与平移，去除父骨非均匀缩放带来的剪切。
- 材质分桶与解析通过 `decodeVisInstanceAndPart` 取得 `(inst_idx, part_slot)`，使用部件自身材质（树干 PBR、枝叶 Foliage 分别进入各自分桶），并用 `bone_prev` 计算上帧几何矩阵得到精确运动矢量。
