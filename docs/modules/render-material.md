# `render-material` 模块技术文档

## 1. 模块定位与核心职责

`render-material` 位于渲染特性层中紧接 `render-geometry` 之后的**材质分类与 GBuffer 解析阶段**，是 Visibility-Buffer 架构实现“几何解耦与零着色发散（Zero Shading Divergence）”的核心枢纽。传统延迟渲染在光栅化阶段执行复杂材质像素着色，不仅会因 $2\times 2$ Helper Lane 浪费大量微三角形算力，还会导致同一波前内混杂不同材质产生严重分支发散。`render-material` 彻底将材质求值延迟至全屏纯计算阶段，完成三项关键职责：

1. **每像素材质分桶与紧凑重排（Per-Pixel Shading Binning）**：扫描 `vis64_buf`，在 $8\times 8$ 莫顿（Morton Z-Order）瓦片内将每个可见像素分类至 **7 个专用材质分桶**，并生成每像素仅占 `0.5 B` 的 4-bit `shading_mask_buf`，随后经前缀和与波前标量化散射将像素坐标紧凑打包至 `mat_pixel_list_buf`，保证下游每个材质计算分派均以 **100% SIMD 满载波前**运行同质着色器代码。
2. **解析重心坐标、屏幕空间偏导数与 SVT 虚拟纹理反馈**：针对三角形（传统索引与 DAG Meshlet）解析计算透视校正重心坐标及其精确屏幕偏导数 $\partial \mathbf{u}/\partial x, \partial \mathbf{u}/\partial y$（并叠加超分梯度缩放系数 `gradient_scale`），直接驱动 8× 各向异性压缩流式虚拟纹理（SVT `SampleGrad`）、解析切线空间法线扰动与 Toksvig/几何曲率高光抗锯齿；针对体素砖按 `ReverseBrickBits` 秩解包 `GpuVoxelCell`（含烘焙材质直通路径与 SGGX 法线分布）。
3. **精简 16 B/px 延迟 GBuffer、双帧运动矢量与有界材质图求值**：执行受控 SSA 材质字节码解释器、6 层三平面地形混合、6 倍频海浪水面、植被调色板与方向性覆盖率滤波，输出精简 `GBuf_Albedo`（8 B）、`GBuf_Normal`（8 B）、去抖动 `motion_vectors`（8 B）、辅助 `surface_buf`（4 B）及统一 SVT/RVT 缺页反馈哈希表 `svt_feedback_buf`。
4. **系统性 RVT GPU 瓦片烘焙器（`RvtBakeStage`）**：零开销按需激活（无待烘瓦片时 `is_enabled() == false`），于 `InstancePatches` 之后、`HardwareRaster`、`TessClusters` 与 `RecoveryHardwareRaster` 之前执行两阶段烘焙——`RvtRasterTile_{i}` 将 `MAT_FLAG_RVT_WRITER` 网格（含携带 `MeshFlags::RETAIN_BASE_BUFFERS` 保留轻量基础缓冲的 NDAG 地形）顶视 Reverse-Z 光栅至 `136×136` 暂存 MRT（直接调用共享 `evaluateSurface()`），随后 `RvtFinalizeTile_{i}` 叠合 4 类 `GpuRvtStamp` 世界印章并写入持久 RVT 物理图集（详见 [系统性 RVT 技术手册](../rvt.md)）。
5. **Nanite Tessellation 位移重心反解与高度法线扰动**：对携带 `MAT_FLAG_TESSELLATE_DISPLACE | MAT_FLAG_TESSELLATE_PN` 的 `VIS_KIND_DAG_TRI` 像素，在不增加 `VisBuffer64` 位宽的前提下运行对标 UE6 `Barycentrics.ush` 的 2 次迭代法向投影反解器 `computeDisplacedBary`，从位移后的 3D 命中点精确还原 `(u, v, w)`、解析屏幕偏导数 `(ddx, ddy)`、局部命中点零抖动 TAA 运动矢量以及 `perturbDisplacedHeightNormal` 有限差分法线（同时为大图 SVT 高度贴图发射缺页反馈）。

> **架构设计边界**：`render-material` 通过 `MaterialPassRegistry` 与开放式 `MaterialBinId` 实现可扩展分桶注册；在 CI 规则（`module_boundaries.rs`）强制约束下**零依赖** `engine-rhi-vulkan` / `ash` 及任何兄弟 `render-*` crate。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-material/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-material/Cargo.toml`](../../crates/render-material/Cargo.toml) | 生产依赖 `anyhow`、`bytemuck`、`engine-assets`（引入 `ShadingModel` 枚举）、`engine-render-core`、`engine-rhi`；构建依赖 `engine-shader-build`。 |
| [`crates/render-material/build.rs`](../../crates/render-material/build.rs) | 编译 12 个 Compute 着色器入口（含 `rvt_finalize`）+ 2 个 RVT 光栅着色器入口（`vs_rvt_bake` / `fs_rvt_bake`）：分桶计数（常规 + `cs_audit` 审计）、偏移预留、像素散射、7 个特化材质解析入口以及 RVT 瓦片烘焙器。 |
| [`crates/render-material/src/lib.rs`](../../crates/render-material/src/lib.rs) | 定义 4 个 `#[repr(C)]` Push Constant ABI、`MaterialBinId`、`MaterialBinDesc`、`MaterialPassRegistry::builtin()`、`MaterialStage` 及公开注册接口 [`add_material_systems`](../../crates/render-material/src/lib.rs#L159-L161) / [`add_material_systems_with`](../../crates/render-material/src/lib.rs#L163-L202)（含 `RvtBake` 产出 `prod::RvtPages` 与全分桶读取 `prod::RvtPages`）；通过黑板私有缓存 `VisibilityInputs([RdgBufferId; 12])` 避免重复追踪。 |
| [`crates/render-material/src/rvt_bake.rs`](../../crates/render-material/src/rvt_bake.rs) | 实现 `RvtBakeStage`（`RenderSystem`）：为每个预算内 `RvtScheduledBake`（常规上限 16，脏刷新突发上限 32）录制 `RvtRasterTile_{i}`（`GraphicsSecondary`）与 `RvtFinalizeTile_{i}`（`Compute`），零 `engine-rhi-vulkan` 依赖。 |
| [`crates/render-material/src/pipelines.rs`](../../crates/render-material/src/pipelines.rs) | 定义 `MaterialPipelines`（12 个 Compute 管线 + 1 个 `rvt_raster` 3-MRT Reverse-Z 图形管线句柄），由 `FeatureStorage::get_or_init` 借助 `WorkerPool` 一次性并行编译。 |

#### Push Constant ABI 尺寸契约（`crates/render-material/src/lib.rs`）

| 结构体 | 大小 | 绑定着色器 | 核心负载 |
| :--- | :---: | :--- | :--- |
| `MaterialBinPush` | 40 B | `material_bin_count.slang` | `vis_frame_bda`、`width`/`height`、`max_shaded_pixels`、GBuffer/Motion 存储槽、`tiles_x` |
| `MaterialReservePush` | 16 B | `material_bin_reserve.slang` | `vis_frame_bda`、`max_shaded_pixels` |
| `MaterialBinScatterPush` | 24 B | `material_bin_scatter.slang` | `vis_frame_bda`、`width`/`height`、`max_shaded_pixels`、`tiles_x` |
| `MaterialResolvePush` | 40 B | `material_resolve.slang`（7 入口） | `vis_frame_bda`、`width`/`height`、`max_shaded_pixels`、输出存储槽、`gradient_scale: [f32; 2]` |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 入口 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/material_bin_count.slang`](../../shaders/material_bin_count.slang) | `cs_main`, `cs_audit` `(64,1,1)` | $8\times 8$ 莫顿瓦片扫描 `vis64_buf`、即时清理天空像素、写入 4-bit `shading_mask_buf`（3 位分桶 + 1 位投影标记）、波前标量化累加 7 桶直方图（审计模式额外统计字节码指令数与波前程序发散度）。 |
| [`shaders/material_bin_reserve.slang`](../../shaders/material_bin_reserve.slang) | `cs_main` `(64,1,1)` 1 WG | 单线程计算 7 个分桶的独占前缀和 `range_start` 与遵守 65535 单轴上限的 2D 间接分派尺寸 `(columns, rows, active)`。 |
| [`shaders/material_bin_scatter.slang`](../../shaders/material_bin_scatter.slang) | `cs_main` `(64,1,1)` | 仅以 8 字 LDS 突读 `shading_mask_buf`（零 BDA 指针追踪），波前标量化将像素坐标 `(px.y << 16) \| px.x` 散射进 `mat_pixel_list_buf`。 |
| [`shaders/material_resolve.slang`](../../shaders/material_resolve.slang) | `cs_pbr` / `cs_pbr_extended` / `cs_toon` / `cs_foliage` / `cs_water` / `cs_emitter` / `cs_terrain` `(64,1,1)` | 泛型模板 `resolveMaterial<BIN>`：解包 4 类 `vis64` 图元、解析重心坐标与偏导数、双帧蒙皮/水面变形运动矢量、SGGX 体素直通、调用 `evaluateSurface<BIN>`、高光抗锯齿滤波与精简 GBuffer 打包。 |
| [`shaders/material_eval.slang`](../../shaders/material_eval.slang) | 共享头文件 | 编译期特化 `evaluateSurface<MODEL>`（同时被二次光追命中路径复用）：包含 6 层三平面地形、植被调色板、6 倍频波浪水面、UV LUT 调色板、双面法线翻转、海拔/坡度霜雪顶层覆盖、字节码执行与潮湿物理调制。 |
| [`shaders/material_ops.slang`](../../shaders/material_ops.slang) | 共享模块 | 有界 SSA 材质图字节码解释器 `runMaterial`（最多 16 条 SSA 指令、7 种操作码、4 路打包输出）。 |
| [`shaders/surface.slang`](../../shaders/surface.slang) | 共享模块 | 逻辑表面 `SurfaceData`、潮湿与自发光收尾 `finishSurface`、27 向立方体面双线性方向覆盖率 `directionalCoverage` 与发光修边解析滤波 `filterCoverage`。 |
| [`shaders/rvt_bake.slang`](../../shaders/rvt_bake.slang) | `vs_rvt_bake` / `fs_rvt_bake` + `cs_rvt_finalize` `(8,8,1)` | 顶视 Reverse-Z 正交光栅 `MAT_FLAG_RVT_WRITER` 网格（`#define RVT_BAKE_PASS 1` 复用 `evaluateSurface()`）与 Compute 叠合 `SnowFootprint` / `ColorDecal` / `TrackGroove` / `HeightSculpt` 写入持久 RVT 物理图集。 |
| [`shaders/virtual_texture.slang`](../../shaders/virtual_texture.slang) | 共享模块 | 统一 SVT/直接 Bindless 采样器 `vtSampleGradEx<MASK>` 与系统性 RVT 采样器（`rvtResolvePhysicalUv`、`rvtSampleSurface`、`rvtSampleHeight`、`rvtSampleDisplacementDelta`、`rvtApplyHeightDetail`），共享 `136×136` 带边界物理映射与 8×8 抖动统一缺页反馈。 |

---

## 3. 核心算法原理与数学公式

### 3.1 Per-Pixel Shading Bins 屏幕分桶直方图、前缀和与压缩

分桶流水线将全屏 $W \times H$ 划分为 $\lceil W/8 \rceil \times \lceil H/8 \rceil$ 个 $8\times 8$ 瓦片，每个 64 线程工作组按 2D Morton Z-Order 曲线解码像素偏移（[`shaders/common.slang`](../../shaders/common.slang#L1025-L1054)），显著提升相邻通道在 L1 缓存中的 `vis64_buf` 与纹理命中率。

1. **阶段 1 — 计数与 `ShadingMask` 缓存（`material_bin_count.slang`）**：
   - 天空像素（`vis64 == 0`）直接写出 `GBuf_Normal.w = -1.0` 哨兵并置 `bin = 15`，不进入任何材质分桶。
   - 非空像素解出实例、装配体部件及材质后确定基础模型 $m = \min(\operatorname{round}(\text{mat.pbr\_params.w}), 5)$；若基础模型为 `SHADING_PBR`（0）且材质启用了字节码图、Alpha 截断、方向覆盖对或 UV LUT，则提升至扩展分桶 `MATERIAL_PBR_EXTENDED = 6`：

   $$b = \begin{cases} 6, & m = 0 \;\land\; \big(\text{program} \neq 0 \;\lor\; \alpha_{\text{cut}} > 0 \;\lor\; (\text{flags} \mathbin{\&} (\text{COVERAGE\_PAIR} \mid \text{UV\_LUT})) \neq 0\big) \\ m, & \text{其他} \end{cases}$$

   - 每个像素将 3 位分桶号与 1 位阴影投射标志编码为半字节 `code = b | (casts << 3)`（保留分桶 7 确保天空码 `0xF` 永不与有效材质或投影体冲突），在 `groupshared sTileBins[8]` 中按 `InterlockedOr` 聚合为 8 个 `uint32`（`0.5 B/px`）写回 `shading_mask_buf`（同时供下游阴影过滤快速查询像素材质与投影属性）。
   - 对当前波前内所有活跃像素执行 `BinScalarization` 循环，每轮仅对一种唯一 `uniform_bin` 发起单次 `InterlockedAdd(meta[uniform_bin].pixel_count, wave_cnt)`。

2. **阶段 2 — 独占前缀和与 2D 间接分派规划（`material_bin_reserve.slang`）**：
   设 $c_b$ 为第 $b \in \{0,\dots,6\}$ 桶裁剪到 `max_shaded_pixels` 后的像素数，独占前缀偏移与 2D 间接分派网格为：

   $$S_b = \sum_{k=0}^{b-1} c_k, \qquad G_b = \left\lceil \frac{c_b}{64} \right\rceil, \qquad R_b = \left\lceil \frac{G_b}{65535} \right\rceil, \qquad C_b = \left\lceil \frac{G_b}{\max(1, R_b)} \right\rceil$$

   该 2D 折叠策略保证 4K 全屏单材质（$G_b \approx 129{,}600 > 65{,}535$）既不越过 Vulkan 单轴 `maxComputeWorkGroupCount` 下限，又避免整行填充浪费空线程组。

3. **阶段 3 — 零指针追踪像素压缩散射（`material_bin_scatter.slang`）**：
   每工作组仅通过 8 次连续 32 位读取将 `shading_mask_buf` 载入 `sTileBins[8]`，无需再访问 `vis64`、实例表或材质表；随后再次通过波前标量化申请区间 `base`，将紧凑坐标 `(py << 16) | px` 写入 `mat_pixel_list[S_b + base + lane_off]`。下游 7 个材质分派直接按 `elem_idx = (groupID.y * groups_per_row + groupID.x) * 64 + gtid.x` 读取满载像素流，实现接近 **100% SIMD 占用率**。

---

### 3.2 从 `VisBuffer64` 重建透视校正重心坐标与解析屏幕偏导数

在计算着色器中硬件 `ddx`/`ddy` 不可用（且分桶重排后相邻通道不再对应 $2\times 2$ 屏幕象限）。[`shaders/material_resolve.slang`](../../shaders/material_resolve.slang#L27-L60) 中的 `computeAnalyticBary` 直接由三角形 3 个裁剪空间顶点 $\mathbf{c}_0, \mathbf{c}_1, \mathbf{c}_2 \in \mathbb{R}^4$ 推导透视校正重心坐标 $\boldsymbol{\lambda} = (\lambda_0, \lambda_1, \lambda_2)$ 及其关于屏幕像素坐标 $(x, y)$ 的**精确解析一阶偏导数**。

令 $w_i^{-1} = 1 / c_{i,w}$（带极小值保护 $|c_{i,w}| \ge 10^{-5}$ 并保留符号），顶点 NDC 坐标为 $\mathbf{p}_i = (c_{i,x} w_i^{-1},\; c_{i,y} w_i^{-1})$。计算三角形在 NDC 下的有向面积 2 倍行列式：

$$\Delta = (p_{1x} - p_{0x})(p_{2y} - p_{0y}) - (p_{2x} - p_{0x})(p_{1y} - p_{0y})$$

（当 $|\Delta| < 10^{-12}$ 退化时安全回退至 $\boldsymbol{\lambda} = (\frac{1}{3}, \frac{1}{3}, \frac{1}{3})$、零梯度）。定义屏幕空间重心坐标关于 NDC 坐标 $(X, Y)$ 的梯度向量 $\mathbf{D}, \mathbf{E}$ 及其透视加权形式：

$$\mathbf{D} = \frac{1}{\Delta}\begin{pmatrix} p_{1y} - p_{2y} \\ p_{2y} - p_{0y} \\ p_{0y} - p_{1y} \end{pmatrix}, \qquad \mathbf{E} = \frac{1}{\Delta}\begin{pmatrix} p_{2x} - p_{1x} \\ p_{0x} - p_{2x} \\ p_{1x} - p_{0x} \end{pmatrix}, \qquad \mathbf{D}_w = \mathbf{D} \odot \mathbf{w}^{-1}, \qquad \mathbf{E}_w = \mathbf{E} \odot \mathbf{w}^{-1}$$

对于像素中心 NDC 偏移 $\boldsymbol{\delta} = \mathbf{p}_{\text{ndc}} - \mathbf{p}_0$，透视分子向量与归一化分母分别为：

$$\mathbf{n}(\boldsymbol{\delta}) = \begin{pmatrix} w_0^{-1} \\ 0 \\ 0 \end{pmatrix} + \mathbf{D}_w \delta_x + \mathbf{E}_w \delta_y, \qquad S(\boldsymbol{\delta}) = \sum_{i=0}^{2} n_i(\boldsymbol{\delta}), \qquad \boldsymbol{\lambda} = \frac{\mathbf{n}}{S}$$

对商式 $\boldsymbol{\lambda} = \mathbf{n} / S$ 应用商法则并乘以像素步长 $\frac{\partial \text{ndc}_x}{\partial x} = \frac{2}{W}$、$\frac{\partial \text{ndc}_y}{\partial y} = \frac{2}{H}$，直接得到无近似的解析屏幕偏导数：

$$\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} D_{w,i}}{S} \cdot \frac{2}{W}, \qquad \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} E_{w,i}}{S} \cdot \frac{2}{H}$$

任意顶点属性 $\phi \in \{\mathbf{u}, \mathbf{p}_w, \mathbf{n}_w\}$ 的屏幕梯度即为其线性组合（UV 偏导数夹紧在 $[-0.5, 0.5]$ 防止掠射发散）：

$$\frac{\partial \mathbf{u}}{\partial x} = \sum_{i=0}^{2} \mathbf{u}_i \frac{\partial \lambda_i}{\partial x}, \qquad \frac{\partial \mathbf{u}}{\partial y} = \sum_{i=0}^{2} \mathbf{u}_i \frac{\partial \lambda_i}{\partial y}$$

#### 下游高精度消费

1. **SVT 8× 各向异性 Mip 选择与超分梯度补偿（`virtual_texture.slang::vtLod`）**：在启用超分辨率（DLSS/内部降分辨率渲染）时，纹理采样偏导数乘以显示分辨率比例 $\mathbf{s}_{\text{grad}} = (W_{\text{in}}/W_{\text{out}}, H_{\text{in}}/H_{\text{out}})$（[`crates/render-material/src/lib.rs`](../../crates/render-material/src/lib.rs#L346)），从而保持目标显示分辨率下的锐利纹理足迹。对尺寸 $(W_t, H_t)$ 的虚拟纹理，记 $a = \|(\frac{\partial \mathbf{u}}{\partial x}) \odot (W_t, H_t)\|$、$b = \|(\frac{\partial \mathbf{u}}{\partial y}) \odot (W_t, H_t)\|$，各向异性比率上限 $8$ 对应的连续 LOD 为：

   $$\text{LOD} = \log_2\!\Big(\max\!\big(1.0,\; \max(\min(a,b),\; 0.125 \cdot \max(a,b))\big)\Big)$$

   物理图集采样梯度同时夹紧在 $3.5 / D_{\text{atlas}}$（`4 px` 瓦片边界内）防止跨砖渗色，并在新瓦片渐进上传期由 `vtReadPage` 对当前层与祖先层执行 8 步 `smoothstep` 平滑过渡。
2. **无切线顶点缓冲的解析法线扰动（`material_eval.slang::perturbNormalAnalytic`）**：利用 $(\frac{\partial \mathbf{p}_w}{\partial x}, \frac{\partial \mathbf{p}_w}{\partial y})$ 与 $(\frac{\partial \mathbf{u}}{\partial x}, \frac{\partial \mathbf{u}}{\partial y})$ 按余切框架现场构造正交切线 $\mathbf{T}, \mathbf{B}$ 并归一化最大轴长，彻底省去 16 B/顶点的切线流存储。
3. **几何曲率 + 法线方差高光抗锯齿（Specular AA）**：合并法线屏幕梯度方差 $\sigma_{\text{geo}}^2 = \frac{1}{4}\big(\|\frac{\partial \mathbf{n}}{\partial x}\|^2 + \|\frac{\partial \mathbf{n}}{\partial y}\|^2\big)$、法线贴图预计算 Mip 方差 `tex.variance`、以及非植被体素砖的 SGGX 坡度方差 $\alpha_{\text{sggx}}^2$：

   $$r_{\text{filtered}} = \sqrt{\operatorname{sat}\!\Big(r^2 + \min\big(2\sigma_{\text{geo}}^2 + \sigma_{\text{cell}}^2 + \sigma_{\text{sggx}}^2,\; 0.18\big)\Big)}$$

4. **深度锚定零漂移双帧运动矢量与位移重心反解（`material_resolve.slang` + `tessellation.slang`）**：
   - **常规三角形/体素砖**：直接由 `vis64` 获胜深度反投影锚定当前世界点 $\mathbf{p}_w$（避免细长掠射三角形重心重建微小误差在静止画面产生假速度），仅用重心坐标插值**位姿位移差** $\Delta\mathbf{p} = \mathbf{M}_{\text{prev}}\mathbf{p}_{\text{local,prev}} - \mathbf{M}_{\text{curr}}\mathbf{p}_{\text{local,curr}}$ 得 $\mathbf{p}_{\text{prev}} = \mathbf{p}_w + \Delta\mathbf{p}$；对体素砖则以当前骨骼逆矩阵回推刚体局部点再经上帧骨骼矩阵变换。
   - **Nanite Tessellation 位移三角形（UE6 `Barycentrics.ush` 2 次迭代反解）**：令当前像素及右/下邻像素从 `vis64` 深度反投影至对象局部空间的点为 $\mathbf{p}_{\text{hit}}, \mathbf{p}_{x}, \mathbf{p}_{y}$；从原始未位移基三角形 $(\mathbf{p}_0,\mathbf{p}_1,\mathbf{p}_2)$ 与线性顶点法线 $(\mathbf{n}_0,\mathbf{n}_1,\mathbf{n}_2)$ 出发迭代 2 轮：每轮先将 $\mathbf{p}_{\text{hit}}$ 沿当前面法线投影并夹紧到单形得 $\boldsymbol{\lambda}^{(k)}$，沿线性插值法线 $\mathbf{n}_c = \sum \lambda_i^{(k)}\mathbf{n}_i$ 计算法向位移量 $d^{(k)} = \frac{(\mathbf{p}_{\text{hit}} - \mathbf{p}_c)\cdot\mathbf{n}_c}{\|\mathbf{n}_c\|^2}$，并将三顶点沿各自法线推进 $\mathbf{p}_i \gets \mathbf{p}_i + d^{(k)}\mathbf{n}_i$；收敛后通过相射线与收敛位移平面求交恢复解析梯度 $(\partial\boldsymbol{\lambda}/\partial x, \partial\boldsymbol{\lambda}/\partial y)$，并以位移局部命中点 $\mathbf{p}_{\text{hit}} + \Delta\mathbf{p}_{\text{skin}}$ 经 $\mathbf{M}_{\text{prev}}$ 计算零抖动运动矢量。随后消除当前帧亚像素抖动输出去抖动 UV 位移、上帧视图深度 $p_w$（无效/越界归零以拒绝历史）及 11 位无冲突 `fp16` 表面签名（范围 $1..2048$，与流式页号/图元槽解耦）。

---

### 3.3 7 个材质分桶与有界 SSA 材质图字节码解释器

#### 1. 7 个特化材质分桶特性对比

| Bin ID | 入口名称 | 适用表面与特化算法 |
| :---: | :--- | :--- |
| `0` | `cs_pbr` | **精简通用 PBR 快路径**：编译期剔除字节码解释器、UV LUT 与覆盖率对分支，仅采样 Albedo/ORM/Normal、支持双面法线与海拔/坡度霜雪顶层覆盖（`MAT_FLAG_TOP_COAT`），支持单乘常数快路径 `MAT_FLAG_BASE_SCALE`。 |
| `1` | `cs_toon` | **风格化 Toon**：支持双面法线与 `MAT_FLAG_UV_LUT` 离散 1D 调色板（每顶点色板槽按重心线性插值 `pal_albedo`/`pal_rm`）。 |
| `2` | `cs_foliage` | **植被专用**：支持 `MAT_FLAG_VERTEX_PALETTE`（将 UV 或体素属性映射为 AO 与主/次/叶梢三级混色 + 世界 XZ 噪声变化）、基于几何法线的海拔霜雪涂覆，并保留 SGGX $\alpha$ 供光照阶段执行微面元卷积。 |
| `3` | `cs_water` | **物理/程序化水面**：在 `material_eval.slang` 中叠加 6 组不同方向、频率 $[0.075..1.38]$、相速 $[0.85..3.25]$ 与振幅 $[0.032..0.008]$ 的余弦梯度波浪法线及波峰泡沫，并叠加 UV 流向条纹泡沫；在 `skinVertexDual` 中对 $t$ 与 $t - \Delta t$ 双时刻求波高，输出精确水面运动矢量。 |
| `4` | `cs_emitter` | **线性 HDR 自发光**：`GBuf_Albedo.rgb` 直接输出自发光辐射率；若设置 `MAT_FLAG_COVERAGE_PAIR`，利用 `filterCoverage` 对远处次像素发光修边按 27 向立方体面双线性方向覆盖率平滑融合至面积加权 PBR+发射响应，并将发射比例编码进 `surface_buf` 高 16 位。 |
| `5` | `cs_terrain` | **6 层三平面地形（Triplanar）**：对 Base/Coat/Strata/Ground/Normal/ORM 共 6 层执行三轴投影，混合权重 $w_a = |n_a|^4 / \sum_k |n_k|^4$（跳过 $w_a \le 0.01$ 的轴向采样），结合多倍频 FBM 岩层/海拔/坡度掩码与三平面法线方差累加，且复用同一 `sampleTerrainMaps` 循环覆盖主光栅与二次光追命中。 |
| `6` | `cs_pbr_extended` | **扩展 PBR（含材质图 VM）**：承接所有携带 SSA 材质图字节码、Alpha-Cutout、UV LUT 或 `MAT_FLAG_COVERAGE_PAIR` 的 PBR 材质，避免污染 Bin 0 主路径寄存器压力；写入 GBuffer 时模型编号仍保持为 `SHADING_PBR`（0）。 |

#### 2. 有界 SSA 材质图字节码解释器（`shaders/material_ops.slang`）

引擎在 `engine-assets` 中将声明式材质节点图编译为定长、无跳转、无循环的有界 SSA 字节码流（常驻 GPU BDA 缓冲 `mat.program`）：
- **内存布局**：头部为 1 个 `uint4`（`x` = 指令条数 $N \le 16$，`y` = 4 个 8 位输出寄存器索引 `base/properties/emission/coverage`，`z` = 纹理需求位掩码，`w` = 可见性 Alpha 切片偏移 `visibility_offset`）；后续每条指令占 2 个 `uint4`（32 B），首个 `uint4` 存 `(opcode, a, b, c)`，第二个 `uint4` 存立即数。
- **固定寄存器堆与 7 种指令**：使用 17 个 `float4` 局部寄存器 `r[0..16]`（`r[0] = 0`），顺序执行 $i = 1 \dots \min(16, N)$：

| Opcode | 语义 | 操作公式 |
| :---: | :--- | :--- |
| `0` | `Literal` | $r_i \leftarrow \operatorname{asfloat}(\text{program}[2i])$ |
| `1` | `LoadInput(slot)` | 加载 `0:base`、`1:properties`、`2:emission`、`3:uv`、`4:albedo`、`5:orm`、`6:detail`、`7:parameter`、`8:coverage` |
| `2` | `Add` | $r_i \leftarrow r_a + r_b$ |
| `3` | `Mul` | $r_i \leftarrow r_a \odot r_b$ |
| `4` | `Lerp` | $r_i \leftarrow \operatorname{lerp}(r_a, r_b, r_c)$ |
| `5` | `SwizzleScalar` | $r_i \leftarrow (r_a[b], r_a[b], r_a[b], r_a[b])$ |
| `6` | `Saturate` | $r_i \leftarrow \operatorname{sat}(r_a)$ |

当材质包含 Alpha-Cutout 时，可见性光栅阶段（`geometry_vis.slang` / `vis_tri_frag.slang`）与阴影/光追阶段通过 `virtual_texture.slang::coverage()` 在 `mat.program + 16 * mat.visibility_offset` 上运行同一段轻量不透明度切片，保证主画面、阴影与光线追踪的镂空轮廓完全一致。

#### 3. 精简 16 B/px GBuffer 编码协议（`shaders/common.slang`）

- **`GBuf_Albedo`（`RGBA16F`，8 B/px）**：`rgb` 为线性反照率（或自发光辐射率），`a = float(shading) + saturate(metallic) * 0.95`（解包时以 `floor(a)` 还原 0..5 着色模型，以 `frac(a)/0.95` 还原金属度）。
- **`GBuf_Normal`（`RGBA16F`，8 B/px）**：`xy` 为八面体编码单位法线 $\operatorname{octEncode}(\mathbf{n}) \in [-1, 1]^2$，`z` 为抗锯齿后粗糙度 $r \in [0.08, 0.99]$，`w` 为类型标签（`-1.0` 天空哨兵、`0.0` 三角形表面、$[0.02, 0.98]$ 体素砖 SGGX $\alpha$）。

---

## 4. 运行时逻辑与执行流程

`add_material_systems` 注册了 1 个清零阶段、3 个分桶阶段与 7 个材质解析阶段（全部调度在 `RdgQueue::Graphics`）。其中 `MaterialCount` 通过 `.after(&["HiZFinal"])` 严格等待 `render-geometry` 完成两趟可见性缓冲，而 7 个 `MaterialShadeBin_*` 节点各自使用 `DispatchSize::Indirect` 读取 `mat_args_buf` 中对应偏移 `bin_id * 16` 字节的 2D 间接参数——当场景中某类材质像素数为 0 时，其间接分派维度的 `z = 0`，硬件瞬时跳过零开销。

```mermaid
flowchart TD
    Geo["上游: render-geometry (HiZFinal / vis64_buf)"] --> Count
    Clear["MaterialClear (清零 mat_bin_meta_buf 与 svt_feedback_buf)"] --> Count

    Count["MaterialCount (8x8 莫顿瓦片扫描 + 清天空 + 写 ShadingMask + 波前直方图)"] --> Reserve["MaterialReserve (单WG 7桶前缀和 + 2D 65535 折叠间接参数)"]
    Reserve --> Scatter["MaterialScatter (仅读 ShadingMask + 波前标量化压紧 mat_pixel_list)"]

    Scatter --> B0["MaterialShadeBin_Pbr (Indirect Bin 0: 精简快速 PBR)"]
    Scatter --> B1["MaterialShadeBin_Toon (Indirect Bin 1: Toon + UV LUT)"]
    Scatter --> B2["MaterialShadeBin_Foliage (Indirect Bin 2: 植被调色板 + SGGX)"]
    Scatter --> B3["MaterialShadeBin_Water (Indirect Bin 3: 6倍频波浪 + 泡沫)"]
    Scatter --> B4["MaterialShadeBin_Emitter (Indirect Bin 4: HDR 自发光)"]
    Scatter --> B5["MaterialShadeBin_Terrain (Indirect Bin 5: 6层三平面地形)"]
    Scatter --> B6["MaterialShadeBin_PbrExtended (Indirect Bin 6: SSA字节码VM + 覆盖对)"]

    B0 --> Out["共享输出: GBuf_Albedo / GBuf_Normal / MotionVectors / surface_buf / svt_feedback_buf"]
    B1 --> Out
    B2 --> Out
    B3 --> Out
    B4 --> Out
    B5 --> Out
    B6 --> Out
```

### 同步与瞬态资源协作

- **零重复缓冲追踪**：`VisibilityInputs` 结构体首次于 `MaterialCount` 写入 `RenderBlackboard::custom`，缓存 `vis64_buf`、`instances_gpu_buf` 及两趟共 10 个可见图元队列的 `RdgBufferId`，供后续 7 个 `Shade` 节点直接复用。
- **SVT 反馈原子重叠**：7 个 `MaterialShadeBin_*` 写入 `svt_feedback_buf` 时声明 `RdgBufferUsage::ComputeAtomicOverlap`，使 RDG 无需在相邻无冲突材质分桶间插入多余的反馈缓冲屏障；帧末由 `FrameOutput` 回读至下帧 `TextureStreaming` 异步解码上传缺失的 BC5/BC7 物理瓦片。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 物理资源 | 生产者 | 消费方式 |
| :--- | :--- | :--- |
| `Visibility`（`vis64_buf` + 10 个 Pass1/Pass2 可见图元队列） | `render-geometry` | `MaterialCount` 解码实例与材质分桶；`MaterialShadeBin_*` 解码三角形顶点/体素砖体素单元并锚定世界坐标。 |
| `Instances` / `Materials` / `SkinBuffer` / `TexturePages` | `engine-render-core` | 提供实例双帧模型矩阵、240 B `GpuMaterial`（含 8 槽贴图与细分参数）、骨骼调色板、材质字节码程序及 SVT 页表/物理图集（通过 `scene.material_reads` 统一声明）。 |
| `scene.reconstruction.gradient_scale()` | `engine-render-core` / `render-ngx` | 为超分辨率模式传入显示分辨率等效纹理偏导数缩放系数。 |

### 5.2 下游输出

| 逻辑产品 / 物理资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `GBuffer`（`bb.gbuf_albedo`、`bb.gbuf_normal`） | `render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post` | 16 B/px 精简延迟材质表面（八面体法线、滤波粗糙度、SGGX $\alpha$ 与着色模型）。 |
| `MotionVectors`（`bb.motion_vectors`） | `render-lighting`、`render-denoise`、`render-effects`、`render-post`、`render-ngx` | `RGBA16F`：去抖动 UV 位移、上帧视图深度（0 为无效）、11 位稳定表面签名。 |
| `ShadingMask`（`targets.shading_mask_buf`） | `render-denoise`、`render-shadow` | 每像素 4-bit（分桶号 + 投影标记），便于阴影/降噪阶段快速按材质与投影属性分类。 |
| `surface_buf`（`targets.surface_buf`） | `render-lighting`、`render-effects`、`render-post` | 每像素 32 位扩展表面索引（10 位材质槽 + 16 位方向覆盖发射率或 22 位各向异性八面体切线）。 |
| `SvtFeedback`（`fb.svt_feedback_buf`） | `engine-render-core` (`FrameOutput` -> 下帧 `TextureStreaming`) | 8×8 帧间抖动采样的 SVT 缺页哈希表（`vt_id`, `mip`, `tx`, `ty`）。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L55-L68)：
- **零兄弟特性互依**：禁止依赖任何 `render-*` 或 `scene-*` crate；
- **零 Vulkan / `ash` 依赖（CI 显式强断言）**：`module_boundaries.rs` 明确将 `render-material` 列入禁止依赖 `engine-rhi-vulkan` 与 `ash` 的特性包集合，其生产依赖仅包含 `engine-assets`、`engine-render-core` 与 `engine-rhi`。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-material（含 build.rs 全部 11 个 Slang -> SPIR-V 入口编译）
cargo check -p render-material --offline --locked

# 2. 运行 CI 模块依赖边界测试（验证 render-material 零 engine-rhi-vulkan/ash/render-* 依赖）
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证材质字节码图编译与 ShadingModel 契约测试（engine-assets）
cargo test -p engine-assets material --offline --locked

# 4. 验证 SVT 页表编码、物理瓦片池与反馈回读测试（engine-render-core）
cargo test -p engine-render-core virtual_texture --offline --locked
```
