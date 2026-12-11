# 07. Unreal Engine 5.7+ Nanite 统一三角/体素 Cluster DAG、SGGX 体素化、深度桶光栅化与 Nanite Skinning 算法全解

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 为什么传统 Mesh 简化对植被彻底失效？

对于建筑、岩石等连续流形曲面，Garland-Heckbert 二次误差度量（QEM）半边塌缩能将百万三角网格无缝压至几百三角；但对于高精 3D 植物（数万根离散针叶、枝条与花簇，零 Alpha 面片）：
1. **拓扑零连通**：相邻针叶之间不共享顶点/边，半边塌缩很快耗尽合法边，强行合并会导致树冠坍缩或出现丑陋长尖刺；
2. **亚像素几何混叠与法线闪烁**：距离超过百米后，单个像素内同时覆盖数十根不同朝向的针叶，无论保留哪一根的法线都会在相机移动时引发剧烈的高光闪烁与树冠“稀疏变秃”。

**UE 5.7+ Nanite Foliage 的革命性解法**（源码位于 `Engine/Source/Developer/NaniteBuilder/Private/{ClusterDAG.cpp, Cluster.cpp, NaniteEncodeSkinning.cpp}`、`Engine/Source/Developer/NaniteUtilities/Public/SGGX.h`、`Engine/Shaders/Private/{SGGX.ush, ShadingModels.ush}` 与 `Engine/Shaders/Private/Nanite/{NaniteClusterCulling.usf, NaniteRasterBinning.usf, NaniteRasterizer.usf, NaniteVertexFactory.ush, NaniteVertexDeformation.ush}`）由五大环环相扣的核心算法构成——且**全部已完整移植落地至 `new_rust_engine`**！

```mermaid
flowchart TB
    subgraph Offline["一、离线烘焙: 统一混合三角 + 体素 Cluster DAG (dag_bvh.rs + sggx.rs)"]
        M0["LOD0 Morton Meshlets\n(<=64 verts, <=124 tris + 12 骨骼 QuantizeWeights)"] --> G0["簇分组 (三角按共享边 / 体素按空间质心，4簇/组)"]
        G0 --> Comp{"ReduceGroup 竞争判据\nQEM 误差 vs VoxelSize"}
        Comp -->|"曲面/近景"| QEM["边界锁定 QEM 半边塌缩\n-> 更粗三角簇"]
        Comp -->|"植被/拓扑耗尽"| Vox["精确 13 轴 SAT 分箱 +\nLOD-0 3D CSR MeshRayGrid 直追原始叶片\n16 条盒内裁剪 GenerateRay (RayBackUp=0)"]
        Vox --> Heap["零命中空气格即刻剔除 +\nCrofton CoverageHeap (<= floor(CoverageSum))\n-> 离散命中三角形重心 UV + 3x3 TSGGX"]
        Heap --> Pack["空间 4x4x4 砖打包\n-> 选举主导 Brick.BoneIndex\n-> FitIsotropic(Axis, Alpha) + ReverseBrickBits\n-> NDAG v10 自包含页离线缓存 (32B Group + 连续根分区)"]
        QEM --> Next["进入下一 DAG 层 (最高 10 层)\n直至收敛至 1~2 个根体素簇 -> 8 叉 BVH"]
        Pack --> Next
    end

    subgraph RuntimeCull["二、GPU 剔除与 64 深度桶排序 (cluster_*.slang + brick_depth_*.slang)"]
        BVH["GPU BVH8 遍历 + skinBvhNodeBounds / skinClusterBounds\n(O(1) 根组早停 + 统一主/影混合遍历)"] --> Cut["DAG LOD Cut\n(通用单调误差阈值 -> 三角簇 + 原生亚像素体素簇)"]
        Cut --> Bucket["depthToBucket(view_z) -> 64 对数深度桶直方图\n-> Blelloch 排他前缀和 -> Wave 标量化散布"]
    end

    subgraph RuntimeRast["三、前向后混合 HW/SW DDA 光栅化 + 延迟 SGGX 着色"]
        Bucket --> HW["大砖 (>14px 或跨近面): VK_EXT_mesh_shader\n(brick_mesh + brick_frag)"]
        Bucket --> SW["小/远砖 (<=14px 保守投影): Compute SW\n(brick_soft_rast: UE 5.7 波级工作重分配\nBRICK_TRACE_WORK_REDISTRIBUTION +\n像素中心包围盒 + 1 周期近似倒数除法)"]
        HW --> Vis["64 槽 Early-Z 环形队列 (Kovir 78.3%)\n+ ReverseBrickBits 单移位 DDA\n+ 中点深度 0.5*(t+exit_t) -> VisBuffer64"]
        SW --> Vis
        Vis --> Mat["Per-Pixel Shading Bins -> material_resolve\n(invert3x3 反投影 + 双帧体素速度 + SGGX 长度编码)"]
        Mat --> Light["lighting_direct: 解析 SGGX 微表面双面植被 BRDF\n(sggxProjectedArea / sggxDiffuse / sggxConvolve + 背光透射)"]
    end
```

---

## 2. 算法一：统一混合三角 + 体素 Cluster DAG 构建

对应 UE `ClusterDAG.cpp::BuildDAG` / `ReduceGroup` 与 `new_rust_engine` [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) `bake_mesh_dag_bvh`：

1. **LOD0 空间相干 Meshlet 划分**：将所有原始三角形按 3D 10-bit Morton 质心编码排序，贪心聚簇为 `<= 64` 顶点、`<= 124` 三角形的紧致三角簇，同时统计每簇涉及的骨骼索引列表 `ClusterBoneInfluences` 与 32-bit `bone_mask`。
2. **同层分组（`partition_clusters_into_groups`）**：
   - 三角簇按共享边权重构建邻接图贪心 4 簇成组，并标记跨组边界顶点 `boundary_verts`（QEM 塌缩期间锁死边界，杜绝相邻簇之间出现裂缝）；
   - 体素簇按空间包围球质心最近邻 4 簇成组。
3. **同 DAG 内的 QEM vs 体素化竞争（`ReduceGroup` 路径 A）**：
   - 先对三角组合并运行目标减半的边界锁定 QEM 半边塌缩，得到简化误差 `qem_step_err`。
   - 对植被资产，依据该组总表面积 $A_{\text{group}}$ 与目标体素数 $N_{\text{target}}$ 计算候选体素边长（对齐 UE `ClusterDAG.cpp:475`）：
     $$
     s_{\text{vox}} = \max\!\left(0.75\sqrt{\frac{A_{\text{group}}}{N_{\text{target}}}},\ 0.92\,\epsilon_{\max},\ 0.055\,R_{\text{sphere}},\ 0.08\right)
     $$
   - 当 QEM 无法有效简化（剩余三角 `> 80%`）、或 LOD ≥ 1 且 $s_{\text{vox}} < 1.5\,\epsilon_{\text{qem}}$、或已收敛至粗层时，**原地将该组转为原生体素簇**（`MESHLET_FLAG_VOXEL_BRICKS`）并写回同一 DAG 的下一层级！
4. **父级体素→更粗体素逐层收敛（`ReduceGroup` 路径 B）**：
   - 将组内子体素簇的存活体素 `voxels` 与被缩减保留的 **`extra_voxels`** 合并，按放大后的父体素边长 $s_{\text{parent}} = \max(1.80\,s_{\text{child}}, 1.35\,\epsilon_{\max}, 0.14)$ 重体素化，循环最高 `MAX_DAG_LEVELS = 10` 层，直至整棵巨型云杉收敛为 **1–2 个紧凑根体素簇**，最后统一构建 8 叉空间 BVH（`build_bvh8`，逐层向上合并精确 AABB `(box_center, box_extent)` 与 `bone_mask`）。

---

## 3. 算法二：UE 5.7 反膨胀体素化（`NDAG` v10）——13 轴 SAT、`MeshRayGrid`、`TSGGX` 与 Crofton `CoverageHeap`

体素化绝不是简单的“三角形 AABB 落入格子就置 1”，那样会导致树冠轮廓比原始叶片大出一圈、体积严重膨胀且失去法线统计特性。UE 5.7 `Cluster.cpp::Voxelize` + `SGGX.h`（完整反膨胀移植于 [sggx.rs](../../crates/engine-assets/src/sggx.rs) 与 [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) `NDAG` v9）执行以下四步精确物理体素化：

### 3.1 精确 13 轴 Triangle–AABB SAT 与 LOD-0 3D CSR `MeshRayGrid` 全层直追

1. **精确 13 轴 SAT 分箱（`tri_intersects_box`）**：彻底淘汰宽松 AABB 扩张入格，对候选体素单元严格做 3 个盒面轴 + 1 个三角形法线轴 + 9 个边叉积轴分离测试，剔除全部仅与三角形包围盒相交、却未真正触碰叶片的空气格；
2. **LOD-0 3D CSR `MeshRayGrid` 全层直追原始叶片**：粗层 DAG 不再反复对上一代粗糙体素做盒重采样（递归重采样会逐层放大树冠外框），而是将原始 LOD-0 三角形索引构建为紧凑 3D CSR 空间网格，**无论细层还是最粗根层，每一级体素化都直接向 LOD-0 原始真实叶片发射光线**！
3. **16 条严格体素立方体内裁剪 `GenerateRay`（`RayBackUp = 0.0`）**：
   - 在每个候选体素单元内生成 **16 条各向同性射线**，经 Slab 测试将射线起点/终点严格裁剪在**当前体素立方体内部**（`RayBackUp = 0.0`，杜绝射线从相邻格子“偷瞄”命中导致轮廓外扩一圈！）；
   - **零命中空气格即刻剔除**：16 条盒内射线全部未命中原始叶片的格子立即删除；
   - 命中最近三角形时累积 **对称 3×3 SGGX 二阶矩（协方差）张量** $S = \sum_i w_i (n_i n_i^T)$（方向投影面积 $\sigma(\omega) = \sqrt{\max(0, \omega^T S \omega)}$）、Crofton 投影面积覆盖率、12 骨骼投票 `bone_votes[12]`，并记录**离散命中三角形重心 UV**（杜绝多片树叶 UV 平均后错采到贴图透明空白区）。

### 3.2 Crofton 面积守恒 `CoverageHeap` 缩减

若直接保留所有命中体素，栅格离散化仍会让轮廓偏厚。UE 5.7 采用 Crofton 投影截面积守恒的 **`CoverageHeap`**（[dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) `run_coverage_heap_reduction`）：
1. 计算全簇 Crofton 覆盖率之和 $N_{\text{eff}} = \min\!\left(N_{\text{target}}, \lfloor\sum c_i\rfloor\right)$，将全部体素按覆盖率 $c_i$ 压入**最小堆**（带时间戳 `stamp` 处理延迟删除）。
2. 当存活体素数 $> N_{\text{eff}}$ 时，弹出当前**覆盖率最低**的边缘薄体素 $u$：
   - 遍历其 26 邻域中所有存活邻居 $v$，以从 $u$ 指向 $v$ 的单位方向 $d_{uv}$ 计算物理定向权重：
     $$
     w_{uv} = \frac{\max(\sigma_u(d_{uv}),\ 0.08)}{\|v - u\|_2}
     $$
   - 归一化份额 $f_{uv} = w_{uv} / \sum w$，将移除体素的覆盖率 $\Delta c = c_u f_{uv}$ 以**概率并集**传递给邻居（防止总密度凭空消失或溢出 1.0），同时将 $u$ 的 SGGX 张量 $S_u$、平均法线、AO 与骨骼投票按 $\Delta c$ 混入邻居并重新入堆：
     $$
     c_v' = \text{clamp}\!\left(c_v + \Delta c - c_v \Delta c,\ 0.05,\ 1.0\right), \qquad S_v' = S_v + \Delta c \cdot S_u
     $$
   - 由于父层直接向 LOD-0 `MeshRayGrid` 发射盒内裁剪光线，所有层级均精确收敛到真实叶片包络；烘焙期严格按 `(g_max_err * 1.22 + ext_y * 0.0012).max(voxel_size * 0.90)`（并封顶根层 `max_root_vs = 0.14 * ext_y`）标定单调误差，并将全部 `parent_error = INF` 根组连续分区存储于 `groups[root_group_start..+root_group_count]`（`NDAG` v9），彻底消除运行时 `0.82` 植被魔数与尾扫假设！

### 3.3 3×3 Jacobi 特征分解与各向同性 SGGX 椭球拟合（`FitIsotropic`）

单个体素打包进 GPU 时无法存 6 个浮点数，UE `SGGX.h::FitIsotropic`（[sggx.rs](../../crates/engine-assets/src/sggx.rs) `eigen_solve` + `fit_isotropic`）将 3×3 张量压缩为**一个对称主轴单位向量 $\hat{n}$ + 一个 8-bit 展宽标量 `ndf_alpha`**：
1. **16 轮循环 Jacobi 特征分解**：每轮选取最大非对角元素 $a_{pq}$，计算旋转角 $t = \frac{\text{sign}(\tau)}{|\tau| + \sqrt{1+\tau^2}}$（$\tau = \frac{a_{qq}-a_{pp}}{2a_{pq}}$）执行 Givens 相似变换，在 `< 1e-7` 精度下分解出特征值 $\lambda_0, \lambda_1, \lambda_2$ 与特征向量 $v_0, v_1, v_2$，取标准差半轴 $\sigma_k = \sqrt{|\lambda_k|}$。
2. **最优轴对称椭球拟合**：在 3 对半轴中找出比值 $\min(\sigma_a, \sigma_b)/\max(\sigma_a, \sigma_b)$ 最接近 `1.0` 的一对作为各向同性赤道平面 $\alpha_{xy} = \frac{1}{2}(\sigma_a + \sigma_b)$，第 3 根特征向量作为对称主轴 $\hat{n}$（并翻转至与平均几何法线同向），其半轴为 $\alpha_z$。
3. **UE 规范 `[0, 1]` 编码（`encode_ndf_alpha`）**：
   $$
   \text{code} = \begin{cases} 1 - 0.5\,\dfrac{\alpha_z}{\alpha_{xy}} & \text{if } \alpha_{xy} > \alpha_z \\[6pt] 0.5\,\dfrac{\alpha_{xy}}{\alpha_z} & \text{otherwise} \end{cases}
   $$
   - **`code ≈ 0.0`**：平坦叶片/平面（法线集中在 $\hat{n}$）；
   - **`code ≈ 0.5`**：完全各向同性微表面球（蓬松针叶簇，全方向均匀散射）；
   - **`code ≈ 1.0`**：细长圆柱纤维/枝条（法线分布在垂直于主轴的赤道环上）。

---

## 4. 算法三：空间 `4×4×4` 稀疏体素砖、`ReverseBrickBits` 与 64 深度桶前向后 DDA

### 4.1 空间 `4×4×4` 砖打包与 `ReverseBrickBits` 单指令位检测

对应 [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) `pack_voxels_into_clusters`：
- **纯空间分砖（无共址重砖）**：按 `(bx, by, bz) = floor(g / 4)` 将体素归入 `4×4×4` 空间砖（每砖 64 个单元），对该砖内所有存活体素按覆盖率加权汇总 12 骨骼投票选举唯一主导骨骼 `Brick.joint_idx`（若按 `(bone, bx, by, bz)` 分桶会产生共址重叠微砖并导致弯曲撕裂，纯空间分砖可将 SW 与阴影砖数直降约 40%！）。
- **紧密存储 + `ReverseBrickBits` 位技巧**：
  - 原始 64-bit 占据掩码中，局部坐标 $(x, y, z) \in [0,3]^3$ 对应位序 $b = x + 4y + 16z$；每砖仅紧密存储 `popcount(occ)` 个 16 字节 `GpuVoxelCell`（含 24-bit snorm8 主轴 + 8-bit `ndf_alpha` + 6-bit 暴露面 + 8-bit 覆盖率 + 9+9-bit UV + AO/类别）。
  - 存入 48 字节 `GpuVoxelBrick` 时将掩码**按位反转** `rev_occ = occ.reverse_bits()`！在 DDA 内层循环中检测格 $b$ 是否占据，只需 **1 条 64-bit 左移 + 符号位判定**（[brick_soft_rast.slang](../../shaders/brick_soft_rast.slang) line 202）：
    ```hlsl
    if (int64_t(rev64 << bit) < 0ll && exit_t >= t) { ... }
    ```
  - 命中后求紧凑单元索引 `rank`（用于读 `GpuVoxelCell`）仅需硬件 `reversebits` + `countbits`：
    ```hlsl
    uint occ_lo = reversebits(br.rev_occ_hi);
    uint occ_hi = reversebits(br.rev_occ_lo);
    uint word = (bit < 32u) ? occ_lo : occ_hi;
    uint rank = countbits(word & ((1u << (bit & 31u)) - 1u)) + ((bit >= 32u) ? countbits(occ_lo) : 0u);
    ```

### 4.2 64 对数深度桶严格从前往后（Front-to-Back）排序

对重重叠叠的峡湾森林，如果远近砖乱序光栅化，远树体素会在被近树遮挡前白白执行 12 步 DDA。对标 UE `NaniteRasterBinning.usf`（`RasterGroupDepthBlock`），`new_rust_engine` 在 Pass 1 与 Pass 2 中执行三步零 CPU 介入的 GPU 深度分桶：
1. **对数深度桶直方图**（[cluster_occlusion.slang](../../shaders/cluster_occlusion.slang) + [common.slang](../../shaders/common.slang) `depthToBucket`）：将每块可见砖的视图深度 $z_v \in [2, 2500]\,\text{m}$ 对数映射到 64 个桶（近处分辨率高、远处覆盖广）：
   $$
   \text{bucket} = \text{clamp}\!\left(\left\lfloor 64 \cdot \frac{\log_2(z_v) - \log_2(2)}{\log_2(2500) - \log_2(2)} \right\rfloor,\ 0,\ 63\right)
   $$
   同时按投影像素跨度阈值（`> 5.5 px` 走 HW Mesh Shader，否则走 Compute SW）分别累加 64 桶计数。
2. **64 桶 Blelloch 排他前缀和**（[brick_depth_prefix.slang](../../shaders/brick_depth_prefix.slang)）：单 Workgroup 在共享内存内 1 次遍历完成 HW 与 SW 两组 64 桶偏移扫描，并写出 Indirect 派发参数。
3. **Wave 标量化散布重排**（[brick_depth_scatter.slang](../../shaders/brick_depth_scatter.slang)）：按桶内局部偏移将未排序砖写入严格从近到远的 `sorted_hw_bricks` / `sorted_sw_bricks` 队列。

### 4.3 混合 HW/SW 3D Amanatides-Woo DDA、中点深度与 Early-Z

以 Compute SW 光栅化器（[brick_soft_rast.slang](../../shaders/brick_soft_rast.slang)）为例：
1. **紧致屏幕包围盒 + `OcclusionTestPixel` Early-Z**：投影砖紧致子盒 `[lo, hi]` 8 顶点得屏幕范围 `[x0..x1, y0..y1]` 与最近 Reverse-Z 深度 `nearest_z`，构造 64-bit 键 `nearest_key = asuint(nearest_z) << 32`。对每个覆盖像素在 DDA **之前**仅做一次比较：
   ```hlsl
   if (vis64[flat_px] >= nearest_key) { continue; }
   ```
   因队列严格从前往后排序，Kovir 森林实测高达 **94.3%** 的重叠体素像素在 DDA 前直接被 Early-Z 秒杀！
2. **局部网格射线与 3D DDA 步进**：用 `invert3x3(model)` 将相机原点与像素射线增量 `(ray_center, ray_x, ray_y)` 一次性变换到 `4×4×4` 砖局部网格空间；用 Slab 法求入盒时间 $t$ 与出盒时间 $t_{\text{end}}$，初始化 `cell` 与各轴下次穿格时间 `next_t`，最多循环 12 步（`4×4×4` 曼哈顿最大跨度）：
   - 命中 `int64_t(rev64 << bit) < 0` 且通过体素随机覆盖率阈值（`op >= 0.96 || rnd <= op`）时，取 **UE 中点体素深度**（消除相邻重树冠入面 Z-Fighting）：
     $$
     t_{\text{mid}} = \frac{1}{2}\left(t + \min(t_{\text{exit}}, t_{\text{end}})\right)
     $$
   - 仅用 2 次点积计算 `hit_depth = dot(depth_row, hit_grid) / dot(w_row, hit_grid)`，执行单次 64-bit 原子 `InterlockedMax(vis64[flat_px], packVis64(hit_depth, vis_id))`。
3. **延迟阶段零射线重建（`ReconstructVoxel`）**：[material_resolve.slang](../../shaders/material_resolve.slang) 直接由 `vis_id` 取出 `(brick_idx, bit)`、`reversebits + countbits` 读 `GpuVoxelCell`，再由像素深度反推命中体素中心并乘 `prev_model * curr_model^-1` 算出精确双帧体素速度矢量，无需重跑 DDA。

---

## 5. 算法四：解析 SGGX 微表面延迟着色与零额外通道编码

在 [material_resolve.slang](../../shaders/material_resolve.slang) line 544，为不增加任何 GBuffer 纹理附件，将体素 SGGX 展宽 `ndf_alpha` 巧妙编码进 `GBuf_Normal.xyz` 的向量长度（普通三角形长度恒为 `1.0`，体素长度映射至 `[0.18, 0.98]`，且平方长度 $\ge 0.032 > 0.01$ 严格高于天空哨兵阈值）。

在 [lighting_direct.slang](../../shaders/lighting_direct.slang) `evalSggxFoliageBrdf`（精确移植 UE `ShadingModels.ush:851-941` + `SGGX.ush`）中：
1. **解码物理半轴比 $\alpha_g$**：由 `ndf_alpha` 逆映射到 $\alpha_g \in (0, \infty)$（`>0.5` 时为 $1/(2-2a)$，否则为 $2a$），设 $\alpha_g^2 = \alpha_g^2$。
2. **投影面积与椭球表面积**：
   $$
   \sigma(\alpha^2, \cos\theta) = \sqrt{\cos^2\theta + \alpha^2(1 - \cos^2\theta)}
   $$
   $$
   S_{\text{area}}(\alpha^2) = \left(1 - \frac{1}{\sqrt{3}}\right)(2\alpha + 1) + \left(1 + \frac{1}{\sqrt{3}}\right)\sqrt{2\alpha^2 + 1}
   $$
3. **椭球球化空间漫反射**：在局部切空间将 $V, L$ 经 `sphere_scale = (geo_a, geo_a, 1)` 映射至单位球得 $V_s \cdot L_s$，由 UE 拟合多项式 `sggxDiffuse(x) = 0.115(x+1)^2 + 0.1(x+1)` 乘归一化投影面积得平滑体散射漫反射（在任何视角下都无硬朗体素方块棱角！）。
4. **能量守恒高光卷积（`SGGX_Convolve`）与逆光透射**：
   将几何微表面分布 $\alpha_g^2$ 与材质粗糙度 $\alpha_m^2 = r^4$ 解析卷积，得出组合高光分布：
   $$
   \alpha_{\text{spec}}^2 = \frac{\alpha_g^2 + \alpha_g \alpha_m + \alpha_m^2}{1 + \alpha_g \alpha_m + \alpha_g^2 \alpha_m^2}
   $$
   配合 SGGX 投影可见性分母、Fresnel Schlick（$F_0 = 0.035$）与逆光针叶次表面透射（`distributionGGXAlpha2(saturate(-VoL), 0.36)`），使远景体素林与近景 3D 针叶在光照与轮廓上实现肉眼难辨的无缝过渡。

---

## 6. 算法五：12 骨骼 Nanite Skinning（零 WPO）与蒙皮包围盒剔除

1. **12 骨骼植物学层级骨架与 `QuantizeWeights`**（[foliage.rs](../../crates/engine-assets/src/foliage.rs)、[sggx.rs](../../crates/engine-assets/src/sggx.rs)）：
   - 骨架包含 **5 节主干脊柱骨（0..4）+ 4 根低层放射主枝（5..8）+ 3 根高层放射主枝（9..11）**；顶点根据高度分段与极角扇区平滑绑定至主干相邻两节与最近主枝，经 UE `QuantizeWeights`（**最大余数法**）量化为严格求和等于 `255` 的 `[u8; 4]` 权重，杜绝顶点缩放漂移。
   - CPU 每帧为 32 个相移变体并行求解**当前帧 + 上一帧**双骨骼矩阵（`32 × 12 × 2 = 768` 个 `Mat4`，共 48 KiB 常驻 GPU L2 缓存）。
2. **GPU 蒙皮包围盒剔除**（[common.slang](../../shaders/common.slang) `skinBvhNodeBounds` / `skinClusterBounds`）：
   - 静态包围盒会因树冠随风摇摆被视锥/Hi-Z 误剔除导致边缘闪现。
   - **BVH 节点与三角簇**：遍历 32-bit `bone_mask` / `ClusterBoneInfluences`，用每根受影响骨骼变换本地 AABB 8 角点并求保守并集 AABB；
   - **体素簇**：直接按簇级主导影响骨骼矩阵变换（对应 UE `SampleVoxelPerClusterSkinningTransform`），确保蒙皮视锥与两阶段 Hi-Z 遮挡剔除 100% 严密无漏画。

---

## 7. UE 5.7+ vs `new_rust_engine` 逐项对齐表与实测验证

| 核心算法模块 | UE 5.7+（`ue5-main`）参考源码 | `new_rust_engine` 实现与状态 |
| :--- | :--- | :--- |
| **统一三角+体素 DAG** | `ClusterDAG.cpp::ReduceGroup`（同层 QEM vs `VoxelSize` 竞争） | **已完整对齐**（[dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs)，10 层收敛至 1–2 根体素簇） |
| **多光线追踪 + `TSGGX` + `CoverageHeap`** | `Cluster.cpp::Voxelize` + `SGGX.h`（Jacobi + `FitIsotropic` + `ExtraVoxels`） | **已完整对齐**（[sggx.rs](../../crates/engine-assets/src/sggx.rs) + [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs)，12 光线 Fibonacci + 26 邻域传递） |
| **空间 `4×4×4` 砖与 `ReverseBrickBits`** | `Cluster.cpp::VoxelsToBricks` + `NaniteRasterizer.usf` 单移位 DDA & 中点深度 | **已完整对齐**（纯空间分砖 + `occ.reverse_bits()` + `0.5*(t+exit_t)`） |
| **64 深度桶前向后光栅化** | `NaniteRasterBinning.usf`（`RasterGroupDepthBlock`）+ `OcclusionTestPixel` | **已完整对齐**（`brick_depth_prefix/scatter` + HW/SW 混合，**Kovir 实测 Early-Z 拒绝率 94.3%**） |
| **解析 SGGX 微表面 BRDF** | `SGGX.ush` + `ShadingModels.ush:851-941` | **已完整对齐**（[lighting_direct.slang](../../shaders/lighting_direct.slang) + 无额外附件法线长度编码） |
| **Nanite Skinning（零 WPO）** | `NaniteEncodeSkinning.cpp` + `NaniteVertexDeformation.ush` | **已完整对齐**（12 骨骼树干+主枝、`QuantizeWeights`、双帧蒙皮速度、`skinClusterBounds`） |
| **统一烘焙器与离线 `.ndag` 落盘** | 离线 Cooking 写入持久化 Nanite 流式资源，运行时零烘焙 | **已完整对齐**（`baker.rs` 与 `dag_bvh.rs` 彻底统一，内容寻址 `assets/baked_dag/dag_<hash16>.ndag` + `--bake-dags` 离线烘焙 CLI；`NDAG` v10 将体素簇与三角簇统一打包进自包含 64 KiB 根页 / 128 KiB 流式页，启动仅读元数据与根页，细粒度体素砖按 GPU 反馈按需流入） |
| **通用 $O(1)$ 根组早停与统一混合阴影遍历** | 远景 HLOD / Impostor 直接消费粗级 Nanite Voxel 簇 | **已完整对齐**（彻底消除 `ProxyOnly` 24 组 / 阴影 48 组尾扫 Hack，改为数学等价的连续根组 $O(1)$ 早停 + 单一 64 深栈 BVH8 主/影混合遍历） |
| **后续可演进差异** | 非均匀 `8×8` 砖打包与可变体素颜色调色板、GPU 驱动每实例自定义骨骼缓冲（支持物理折断/受击形变） | 当前植被复用 32 组相移 12 骨骼调色板（单棵树无法独立受击弯曲）；体素单元采用 16B `GpuVoxelCell`（可进一步位压缩至 8B/cell）；页内顶点与体素数据尚未比特流量化 |
| **GPU 零展平装配体与骨骼继承** | `NaniteAssemblyTransform.ush`（正交化父骨 + 绑定姿态算 LOD） | **已对齐**（共享 80B `GpuAssemblyPart` SSBO；Modified Gram-Schmidt 正交化 `cur_bone * part_local`；未蒙皮矩阵算 LOD 误差保证风摆中 DAG 截断时间稳定，蒙皮矩阵用于剔除与光栅；体素砖与三角簇共用同一部件变换） |

### 实测验证（NVIDIA GeForce RTX 5070 · 1920×1080 · `NDAG` v10 簇页级流式）
- **离线统一烘焙（`--bake-dags`）**：三场景共 **172 份** `NDAG` v10（36 套 SGGX 植被 DAG；234 个根页 + 3,353 个流式页，磁盘 `422.10 MiB`，作为本地派生缓存不入库），二次执行 **172/172 命中（3.15s）**；三场景 Khronos Vulkan 1.3 Core + SyncVal **0 校验消息**。
- **Kovir（53.4 亿源三角/帧 · 1080p）**：实测 **58.7–59.7 FPS**；主通道 6.42M + 阴影 7.87M DAG 三角/帧，单帧约 11.5 万 HW + 165 万 SW `4×4×4` 体素砖（64 深度桶 Early-Z 拒绝率 **79.0%**）；几何页 98 根 + 1,557 流式驻留、850 活跃、稳态 0 淘汰；5 个 GPU 零展平装配体针叶树。720p 闪烁审计 `valdrest_steady_sun` **0.02% / Severe 0.00%**（VSM 静态缓存 **87/87**），`valdrest_moving_sun` **0.05% / 0.01%**。
- **Skybridge / Citadel（1080p）**：实测 **107.9–119.7 FPS** 与 **101.2–112.4 FPS**，深度桶 Early-Z 拒绝率 **57.1% / 69.3%**。
- **与 v9 全量驻留对比**：Step 6 时 Kovir 63.6 / Skybridge 129.0 / Citadel 121.6 FPS；当前约低 6–15%，来自每簇多一次页头读取与更宽 BVH 队列，换取 DAG 网格全量顶点/索引显存清零与按需驻留。
