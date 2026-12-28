# `render-material` — 8×8 Morton 材质着色分箱、位移重心逆解、SSA 材质 VM 与 RVT 烘焙

- **所属层级**：Layer 3 — 去中心化渲染特性层（Deferred Shading Binning, Analytic/Displaced Barycentrics & RVT Bake Feature Crate）
- **Crate 路径**：`crates/render-material`
- **工作区依赖**：仅 `engine-assets`、`engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-material` 承接 `VisBuffer64`，负责将全屏异构图元解码为紧凑的 **16 B/px Slim GBuffer** 并维护运行时地形虚拟纹理（共编译 **14 个着色器目标**：12 Compute + 2 Raster）：

1. **`RvtBakeStage` 增量运行时虚拟纹理烘焙（`rvt_bake.rs`）**：在主可见性光栅与曲面细分之前，对脏页执行俯视正交硬件光栅化（`normalMatrix` 正确变换非均匀缩放法线、不钳制 `0.001..0.999` 深度、`RVT_BAKE_PASS` 强制 `0.0` 静态湿度并复用公共 `octEncode` 消除编解码往返）写入共享 `136×136`（含 4 px 环绕边框）Scratch MRT，并由 `cs_rvt_finalize` 融合动态 `GpuRvtStamp`（3D 雪地脚印、磨损步道贴花、车辙沟槽、高度雕刻）写入三层持久 RVT 物理图集；采样端 `rvt.slang` 持直接 `GpuRvtVolumeTable*` 指针（去除均匀 `NonUniformResourceIndex`）并对 4-tap 高度/梯度模板执行边界钳制与 `.w >= 0.25` 覆盖率守卫。
2. **8×8 Morton Z 序 7 分箱管线（`MaterialCount -> MaterialReserve -> MaterialScatter`）**：按局部空间相关性聚合相同着色模型的像素，消除延迟材质求值中的 Warp 分支发散，并以 2D 间接网格绕过 4K 分辨率下 Vulkan 65535 维调度上限。
3. **解析重心微分 + 位移微三角形 2 次迭代重心逆解**：对常规三角形直接由屏幕边矩阵解析求导（含精确符号 `grad_u/grad_v` 与计算的 `lod`）；对 Nanite 曲面细分位移表面（经 `!is_dag_tri` 门控与世界空间 `invert3x3` 浮雕梯度）从 `VisBuffer64` 深度反推真实位移前基底重心坐标 `(u, v, w)` 与 `ddx/ddy`，无需在 `VisBuffer64` 中耗费任何额外比特存储微三角形号；对蒙皮角色由 `skinVertexDual<BIN>` 与 `prev_off` 守卫同步重建前后帧位置，对 SGGX 体素砖块结合 `inst_scale` 与解析 `ddx/ddy` 及 `ASSEMBLY_PART_NONE` 守卫完成一致着色。
4. **16 寄存器 SSA 材质虚拟机、Schüler 余切空间法线与 7 路并发 GBuffer 写出**：`material_eval` 采用带手性符号 `s` 的 Schüler 余切空间（正确适配 OpenGL/glTF 法线贴图）、`svt.slang` 采用 Ben Golus Whiteout `planarNormal` 混合，并在命中 `rvt_cached_terrain` 时跳过重复 `MAT_FLAG_BASE_SCALE` 与 SSA VM 求值；7 个 `MaterialShadeBin_*` 通过 `ComputeStorageOverlap` 零屏障并行写入不相交像素集，输出 `GBuf_Albedo` (`RGBA16F`)、`GBuf_Normal` (`RGBA16F`)、`surface_buf` (`u32`)、`MotionVectors` (`RGBA16F`) 与 SVT 页请求反馈。

---

## 2. 真实源码目录结构与开放注册表契约

```text
crates/render-material/
├── build.rs         # 14 个 Slang 目标 (含 7 个独立特化 material_resolve_* 计算入口与 RVT_BAKE 顶点/片元)
└── src/
    ├── lib.rs       # MaterialBinId(u8), 开放式 MaterialPassRegistry, 分箱计数/预留/散射与并发 ShadeBin 调度
    ├── pipelines.rs # MaterialPipelines 核心延迟材质管线 + 惰性 RvtPipelines 子束（非 RVT 场景跳过烘焙管线编译，经 FeatureStorage 托管）
    └── rvt_bake.rs  # RvtBakeStage 俯视正交光栅化与 GpuRvtStamp 终态合成
```

- **开放分箱注册表 `MaterialPassRegistry`**：默认注册 7 个内置分箱（`0 = PBR`, `1 = Toon`, `2 = Foliage`, `3 = Water`, `4 = Emitter`, `5 = Terrain`, `6 = PBR_Extended` [当启用 SSA `SurfaceProgram`、Alpha Cutout、`COVERAGE_PAIR` 或 `UV_LUT` 时自动从 Bin 0 分流至 Bin 6，使纯标准 PBR 保持极致寄存器占用]），并通过开放构造 `MaterialBinDesc::custom` + `MaterialPassRegistry::register` + `add_material_systems_with(g, &registry)` 真正支持外部插件扩展自定义材质分箱（可见性列表追踪统一复用 `engine_render_core::track_visibility_lists`）。
- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`MaterialReservePush` (16 B)、`MaterialBinScatterPush` (24 B)、`MaterialBinPush` (32 B)、`MaterialResolvePush` (40 B)、`RvtRasterPush` (40 B)、`RvtFinalizePush` (64 B)。

---

## 3. 核心算法与数学公式

### 3.1 解析透视重心偏导与 2 次迭代位移重心逆解（`shaders/material/material_resolve.slang`, `shaders/geometry/tessellation.slang`）
1. **解析重心与屏幕梯度（`computeAnalyticBary`）**：设裁剪空间三顶点逆 $w$ 为 $w_i^{-1} = 1 / c_{i,w}$，由 2D NDC 边矩阵求逆得线性斜率向量 $\mathbf{D}, \mathbf{E}$，透视权重 $\boldsymbol{\lambda} = \frac{\mathbf{w}_{\text{num}}}{\sum w_{\text{num}}}$ 的精确解析屏幕偏导为：
   $$\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum D_w}{\sum w_{\text{num}}}\cdot \frac{2}{W}, \qquad \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum E_w}{\sum w_{\text{num}}}\cdot \left(-\frac{2}{H}\right)$$
2. **位移微表面逆投影重心求解（`computeDisplacedBary`）**：从像素 `(px, py)` 与 `VisBuffer64` 位移后深度 $z_{\text{rev}}$ 反投影得到模型局部 3D 点 $\mathbf{p}_{\text{px}}$，执行 2 次不动点迭代：
   - 沿基底面法线投影求当前 $\mathbf{uvw}$ 并插值法线 $\mathbf{n}_{\text{interp}} = \sum \mathbf{n}_i\,uvw_i$；
   - 估算标量位移高度 $h = \frac{(\mathbf{p}_{\text{px}} - \sum \mathbf{p}_i\,uvw_i)\cdot\mathbf{n}_{\text{interp}}}{\|\mathbf{n}_{\text{interp}}\|^2}$；
   - 沿各自顶点法线平移虚拟基底三角形 $\tilde{\mathbf{p}}_i = \mathbf{p}_i + h\,\mathbf{n}_i$ 更新投影，最终将右/下相邻像素视线与收敛切平面求交获得无接缝各向异性纹理梯度 `ddx, ddy`。

### 3.2 16 B/px Slim GBuffer 紧凑布局（`shaders/core/common.slang`）
- **`GBuf_Albedo`（`RGBA16F`，8 B/px）**：`.rgb` 存储反照率（`Emitter` 存 HDR 自发光），`.a` 紧凑打包着色模型与金属度：`float(shading_model) + saturate(metallic) * 0.95`。
- **`GBuf_Normal`（`RGBA16F`，8 B/px）**：`.xy` 为八面体编码世界法线 `octEncode(N)`，`.z` 为经法线方差（Toksvig / SGGX）滤波后的粗糙度 `clamp(roughness, 0.08, 0.99)`，`.w` 区分天空哨兵（`-1.0`）、普通网格（`0.0`）与体素 SGGX 各向异性因子（`> 0`）。
- 世界空间位置完全由 `VisBuffer64` 高 32 位深度按需重建，较传统 40 B/px GBuffer 降低 **60% 显存带宽**。

---

## 4. 相关文档

- 上游 `VisBuffer64` 与 Nanite 曲面细分：[render-geometry.md](render-geometry.md)
- SVT / RVT 页表与脏页旋转管理：[engine-render-core.md](engine-render-core.md)
- 下游直接光与全局光照消费端：[render-lighting.md](render-lighting.md)
