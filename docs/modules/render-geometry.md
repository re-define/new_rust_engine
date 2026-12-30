# `render-geometry` — 双遍 Hi-Z、8 叉 BVH、软硬混合光栅、Nanite 曲面细分与 SGGX 体素 DDA

- **所属层级**：Layer 3 — 去中心化渲染特性层（Visibility, Nanite Cluster/Voxel Rasterization & GPU Tessellation Feature Crate）
- **Crate 路径**：`crates/render-geometry`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-geometry` 统一驱动全引擎主可见性管线（共编译 **27 个着色器目标**：16 Compute + 11 Raster），将四类几何表示汇聚至单一 64 位原子可见性缓冲 `VisBuffer64`：

1. **GPUScene 脏补丁散射与双遍无误剔除 Reverse-Z Hi-Z（`Phase::Main` & `Phase::Recovery`）**：Pass 1 利用上一帧 Hi-Z 剔除并将被遮挡实例/BVH 节点/集群暂存至延迟队列，构建中间 `HiZMid` 后在 Pass 2 复测补画新暴露几何并生成最终 `HiZFinal`（含可选 `closest` 最大值金字塔）。
2. **8 叉 BVH 64 线程双层融合遍历（`cluster_bvh`）**：在烘焙 `frontier` 位掩码引导下将单根节点一步寄存器展开至 $8 \times 8 = 64$ 个孙节点，结合抗剪切最大奇异值与轮廓切线锥误差选择水密 DAG 割集。
3. **硬件 Mesh Shader 三分箱 + 统一 24.8 定点软件微三角形混合光栅化**：硬件路径按单面不透明、双面不透明、Alpha Cutout/HLOD 抖动三分箱并由 RDG `MergeRenderPasses` 融合进单个 `vkCmdBeginRendering`（`vis_tri_frag` 将 `ddx/ddy` 外提至 `discard` 之前确保辅助通道梯度合法，`cluster_mesh` / `cluster_soft_rast` 将 `hasClusterRvtFoliageTrample` 外提至工作组级）；亚像素微三角形与曲面细分微三角形共享 `shaders/geometry/soft_rast_24_8.slang` 24.8 定点光栅化器（对扫描线整型边界强制钳制防止远距特大三角形溢出），并通过 `shaders/core/common.slang` 的显式 FMA 变换（`preciseDot4`/`preciseMul4`/`preciseMul4x4`，同步覆盖 `resolveAssemblyEffective`、`skinning.slang` 与全部 5 个 `.precise()` 软光栅/细分着色器）弥补 Slang `-fp-mode precise` 不对 SPIR-V `OpMatrixTimesMatrix`/`OpVectorTimesMatrix`/`OpDot` 附带 `NoContraction` 的缺口，避免驱动在不同编译优化层级间切换 FMUL+FADD 与 FFMA 造成 1 ULP 跨帧/跨变体深度抖动；32 线程工作重分配由 `shaders/geometry/work_distribute_32.slang` 提供 Wave32 2 屏障/0 屏障快路径，剔除与间接发布（`cull_frustum`、`cluster_occlusion`、`tess_patch_split`、`ndag_abi::publish*`）均采用波前原子聚合与松弛 `requestPage` 预检。
4. **UE6 风格双路径 Nanite Tessellation**：低倍细分（$\max(\text{tf}) \le 8$）直接走 `ClusterTessRast` 滑动缓存 Immediate Dice（八面体法线打包为 `uint` 并与 `sPrevVert` 别名复用，单工作组节省 **1.5 KiB LDS**）；高倍特写走 6 层递归 `TessPatchSplit`（Nießner & Loop 法线锥位移包围盒双遍 Hi-Z 剔除、`[32,1,1]` `cs_init_args` 与遮挡队列溢出上报）+ `TessPatchRasterize`，零额外 ID 位开销写回基底三角形 `VisBuffer64`。
5. **64 对数深度桶 SGGX `4×4×4` 稀疏体素砖块 3D DDA 与按需瞬态队列**：Subgroup 前缀和（`brick_depth_prefix` `s_wave[8]`）从前向后排序，按 $14\text{ px}$ 投影跨度分流硬件 Mesh Shader（近裁剪保守扩张、`vis_id` 与 `hlod` 紧致打包进 `rev_occ_bounds_vis` 将 `PerPrimitiveEXT` 从 8 槽压至 **7 槽 `LOC0..=6`**，每工作组省 **192 B**）与软件 32 路锁步存活环队列 12 步 DDA（循环尾加 `px_base` WAR 屏障）；全部 13 条帧内中间队列（`VIS_DEFERRED_OCC`、`VIS_BVH_NODES_A/B`、`VIS_BVH_DEFERRED`、`VIS_CLUSTER_CANDIDATES/DEFERRED`、`VIS_BRICK_VIS_UNSORTED` 和 `VIS_BRICK_SOFT_UNSORTED`、5 条 `TESS_*`）统一经 `env.transient_buffer_typed(...)` 接入 `TransientBufferPool` 与下游 Lighting/GI/Post 物理别名复用，且体素砖块（`Prefix / Scatter* / SoftBricks / brick_mesh`）与曲面细分 Pass 分别由 `scene.has_voxel_bricks()` / `scene.has_tessellation()` 按需门控跳过。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-geometry/
├── build.rs            # 27 个 Slang 目标 (5 个软光栅和细分 Compute 目标启用 .precise()，包含审计入口；BRICK_FRAG_FRAG 注入 7 槽 PerPrimitiveEXT LOC0..=6)
└── src/
    ├── lib.rs          # Phase::{Main, Recovery}, RasterLists, 深度桶前缀和与散射发射器
    ├── pipelines.rs    # GeometryPipelines 核心管线 + 惰性子束 TessPipelines / BrickPipelines / AuditPipelines (不支持 Mesh Shader 时 7 条网格管线优雅回退 null，无细分/体素场景零编译)
    ├── push.rs         # 15 个 #[repr(C)] Push Constant 结构体 (16 B ~ 128 B 静态断言锁定)
    ├── culling.rs      # 实例剔除、ClusterSeed、8-Way BVH 遍历与集群遮挡/分流切割
    ├── raster.rs       # 硬件 Dynamic Rendering 批次录制、软件微三角形与软件体素砖块光栅化
    ├── tessellation.rs # TessClusters Immediate Dice + 6 层递归 TessPatchSplit + TessPatchRasterize
    └── schedule.rs     # add_visibility_systems 双遍 RenderSystemGraph 节点注册
```

- **15 个 Push Constant 精确字节尺寸（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：
  `DepthPrefixPush` (16 B)、`ScatterPush` (24 B)、`DepthScatterPush` (48 B)、`BrickMeshPush` (56 B)、`SoftRasterPush` (56 B)、`GeometryPush` (72 B)、`ClusterMeshPush` (72 B)、`HiZPush` (80 B)、`CullPush` (88 B)、`ClusterTessPush` (88 B)、`ClusterInstPush` (96 B)、`PatchRastPush` (96 B)、`ClusterBvhPush` (104 B)、`PatchSplitPush` (112 B)、`ClusterOccPush` (128 B)。

---

### 2.1 可见性与 RDG 资源依赖

- 上述 13 个临时队列的 [缓冲键](../../crates/engine-render-api/src/products.rs) 按可见性 8 项和细分 5 项划分。最终可见列表由帧槽保存，材质解析与 [DebugViewPass](render-post.md) 通过 `track_visibility_lists` 共享同一组 RDG 句柄。
- [剔除阶段](../../crates/render-geometry/src/culling.rs)通过 `ComputeStorageRead` 读取 `camera_buf`。簇实例播种、BVH 遍历和最终遮挡测试共享 `cluster_accesses` 的七项访问声明。每遍只在进入层循环前解析一次共享句柄，各层追加输入、输出及延迟队列。
- [Hi-Z 构建](../../shaders/geometry/hiz_build.slang)每次派发最多生成 5 级 mip。`HiZMid` 和 `HiZFinal` 各自只有 `write_footer != 0` 的末次派发读取相机，写入本帧投影视图矩阵、世界位置和有效位。第一个分组读取 `VisBuffer64`，后续分组读取并更新同一个深度金字塔。
- `raster::indexed_draws` 和 `cluster_draws` 分别录制传统索引与网格着色器命令。`hardware` 负责深度附件的首次清零与后续加载，只有实际绘制时才登记 `GraphicsStorageRead` 相机读取、材质、VT/SVT 页表和 RVT 图集。空场景仍保留深度清零。硬件与软件簇三角形在开启 `raster_audit` 时，还登记经 `cam.vis_frame_bda` 间接读取的反馈表描述符。
- 软件三角形和体素砖块均以计算着色器读取相机。`SoftTriangles` 与 `RecoverySoftTriangles` 额外声明读取 `Materials` 和 `RvtPages`。植被踩踏通过相机描述符间接读取当前帧的 RVT 表、各卷页表与图集。软件体素没有这条依赖。
- 曲面细分通过 `tess_inputs` 共享相机、实例、蒙皮和两张细分查找表的读取声明。仅初始化分裂参数或播种遮挡补丁的派发不读取相机。直接细分和叶片光栅读取材质及 VT/SVT/RVT 数据，递归分裂额外登记历史模型矩阵，六层复用同一组 RDG 资源编号。恢复播种只提交遮挡补丁、分裂队列和计数器所需地址，保持 `PatchSplitPush` 布局不变。

## 3. 核心算法与数学公式

### 3.1 `VisBuffer64` 64 位原子编码（`shaders/core/common.slang`）
$$\text{vis64} = \big(\operatorname{uint64}(\operatorname{asuint}(z_{\text{rev}})) \ll 32\big) \mid \text{vis\_id}$$
单条 `InterlockedMax` 同时完成 Reverse-Z 深度竞争与图元身份落盘；`vis_id >> 30` 区分四类几何：`0b00` DAG/细分三角形（`pass:1 | slot:22 [bit21=SOFT] | tri:7`）、`0b01` SGGX 体素砖块（`pass:1 | soft:1 | job:19 | brick:3 | cell_bit:6`）、`0b10` 传统间接网格、`0b11` 直接传统网格。

### 3.2 轮廓切线锥屏幕误差与 64 线程双层融合 BVH 遍历（`shaders/geometry/ndag.slang`）
- **抗剪切奇异值上界**：$s(M) = \sqrt{\max_i\left(\|\mathbf{c}_i\|^2 + \sum_{j \neq i}|\mathbf{c}_i\cdot\mathbf{c}_j|\right)}$。
- **切线锥有效投影距离**：对视空间中心距 $d = \|\mathbf{c}\|$、深度 $z$、横向偏移 $l = \sqrt{\max(d^2 - z^2, 0)}$、切线长 $t = \sqrt{\max(d^2 - r^2, 0)}$：
  $$\cos\theta_{\mp} = \frac{z t \mp l r}{d^2}, \qquad d_{\text{eff}} = \operatorname{saturate}(\cos\theta_{\mp})\cdot \max([z - r,\ z + r],\ z_{\text{near}}), \qquad S = \frac{\text{lodScale}\cdot f_{\text{px}}}{d_{\text{eff}}}$$
  水密 DAG 切割判据：`parent.max_error * S.x > threshold >= cluster_error * S.x`。
- **双层融合预算**：给定队列节点数 $N$ 与工作组预算 $E$（$c = \min(N, E)$），自动将 $G_{\text{fused}} = \lfloor(8c - \min(N, 8c))/7\rfloor$ 个工作组升级为单次展开 64 孙节点的双层模式，省去整层全局队列读写往返。

### 3.3 Nießner & Loop 法线锥位移包围盒与递归曲面细分（`shaders/geometry/tess_patch_split.slang`）
在 6 层递归 `PatchSplit` 中，为严密包围法线锥半角 $\alpha$（$\cos\alpha$）与最大位移量 $D$ 下的任意弯曲微表面，沿各轴计算球冠极值：
$$A = \cos\alpha \cdot |c_n|, \quad B = \sqrt{(1 - \cos^2\alpha)(1 - c_n^2)}, \quad [\text{cap}_{\min}, \text{cap}_{\max}] = \big[A - B,\ |c_n| \ge \cos\alpha\ ?\ 1 : A + B\big]$$
据此扩张子补丁 AABB 执行 5 平面视锥与双遍 Hi-Z 遮挡剔除（Pass 1 用 `prev_model` 重投影并将被遮挡补丁暂存至 `OccludedPatches` 供 Pass 2 恢复），直至三边对称细分因子 $\max(\text{tf}) \le 14$ 送入 `[64, 1, 1]` `TessPatchRasterize` 求值 PN 曲面、RVT 高度图与纹理位移并执行 24.8 定点光栅化。

### 3.4 64 桶体素排序与反转掩码 3D DDA（`shaders/geometry/brick_soft_rast.slang`）
- 对数深度桶 $b = \operatorname{clamp}\!\left(\left\lfloor \frac{\log_2(\operatorname{clamp}(z, 2, 2500)) - 1}{\log_2(2500) - 1}\times 64 \right\rfloor, 0, 63\right)$ 实现从前向后派发；
- 12 步 Amanatides-Woo DDA 利用烘焙时预先 `reverse_bits()` 的 64 位砖块占据字，以单条移位符号判定 `int64_t(rev64 << (x + 4*y + 16*z)) < 0` 测试体素命中，并通过 SGGX 微片卷积修正等效粗糙度：
  $$\alpha_{\text{eff}}^2 = \frac{\alpha_g^2 + \alpha_g\alpha_m + \alpha_m^2}{1 + \alpha_g\alpha_m + \alpha_g^2\alpha_m^2}$$

---

## 4. 相关文档

- `.ndag` v13 几何与 SGGX 体素离线烘焙：[engine-assets.md](engine-assets.md)
- 无裂缝 `TessellationTable` 与流式页安装：[engine-render-core.md](engine-render-core.md)
- 下游材质分箱与位移重心逆解：[render-material.md](render-material.md)
