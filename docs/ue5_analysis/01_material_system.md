# 01. Unreal Engine 5.7+ 材质系统源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 五大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）材质系统源码架构

Unreal Engine 的材质系统核心设计原则是**彻底分离三层生命周期**：游戏线程的资产编辑层（`UMaterialInterface` 体系）、离线/异步编译的着色器与内存布局层（`FMaterial` / `FMaterialShaderMap` / `FUniformExpressionSet`），以及渲染线程零锁消费的参数代理层（`FMaterialRenderProxy`）。在 `ue5-main`（5.10.0）中，该体系进一步演化出 **MIR 中间表示翻译器**、**Substrate 物理 BSDF 代数层**、**Nanite 像素/Quad 双模分桶** 以及 **MaterialCache UV 空间虚拟纹理烘焙** 四大前沿模块。

### 1.1 对象分层与跨线程生命周期

| 层次 | 核心类 / 结构 | 源码路径 | 核心职责 |
| :--- | :--- | :--- | :--- |
| **资产基类 (GT)** | `UMaterialInterface`、`FAtomicCachedMaterialRelevance` | `Engine/Source/Runtime/Engine/Public/Materials/MaterialInterface.h` | 抽象材质句柄；持有 `SubsurfaceProfiles` / `SpecularProfiles` / `ToonProfiles` / `NeuralProfile`、`TextureStreamingData`，并在 Cooked 构建中提供无锁工作线程相关性缓存。 |
| **主材质 (GT)** | `UMaterial`、`UMaterialEditorOnlyData` | `Engine/Source/Runtime/Engine/Public/Materials/Material.h` | 持有可视化表达式 DAG（`FMaterialExpressionCollection`）、根引脚（`BaseColor`、`FrontMaterial`、`WorldPositionOffset`、`Displacement`、`CustomizedUVs[8]`）、`StateId`（`FGuid`）及按 Feature/Quality 划分的 `TArray<FMaterialResource*>`。 |
| **材质实例 (GT)** | `UMaterialInstance`、`UMaterialInstanceConstant` (MIC)、`UMaterialInstanceDynamic` (MID) | `Engine/Source/Runtime/Engine/Public/Materials/MaterialInstance*.h` | 沿 `Parent` 链覆写标量、向量、双精度向量、贴图、贴图集、ToonProfile 参数，**无需重编 Shader**；仅当修改 `StaticParametersRuntime`（静态开关/层）时才置 `bHasStaticPermutationResource = 1` 派生新 `FMaterialResource`。MID 支持索引化高速热改（`SetScalarParameterByIndex`）。 |
| **全局参数集 (GT/RT)** | `UMaterialParameterCollection` (MPC) | `Engine/Source/Runtime/Engine/Public/Materials/MaterialParameterCollection.h` | 跨材质共享 `UniformBufferStruct`（按 `FGuid` 绑定至 `FUniformExpressionSet::ParameterCollections`），一次更新即可同步驱动成千上万种材质的天气/湿度/时间状态。 |
| **编译载体 (GT/RT)** | `FMaterial`、`FMaterialResource` | `Engine/Source/Runtime/Engine/Public/MaterialShared.h` | 桥接 `UMaterial` 与渲染器，独立维护 `GameThreadShaderMap` 与 `RenderingThreadShaderMap`（`TRefCountPtr<FMaterialShaderMap>`），通过 `FMaterial::DeferredDelete` 保证渲染线程安全回收。 |
| **渲染代理 (RT)** | `FMaterialRenderProxy`、`FUniformExpressionCache`、`FUniformExpressionCacheAsyncUpdater` | `Engine/Source/Runtime/Engine/Public/Materials/MaterialRenderProxy.h` | 缓存已求值的 GPU `UniformBuffer`、VS 专用压缩 `UniformBufferVS`、`AllocatedVTs` 与各类 RT Profile 指针；支持 `r.DeferUniformExpressionCaching=1` 延迟合并与 TaskGraph 并行异步求值（`FUniformExpressionCacheAsyncUpdateScope`）。 |

### 1.2 材质翻译（旧翻译器 + 新一代 MIR）、Preshader VM 与着色器缓存

```mermaid
flowchart LR
    Graph["UMaterialExpression DAG\n(Static Switches / Layers / Functions)"] --> Switch{"r.Material.Translator.EnableNew"}
    Switch -->|"0 (Legacy)"| HLSLTr["FHLSLMaterialTranslator\n(FShaderCodeChunk + 有限差分/解析导数)"]
    Switch -->|"1 (New MIR)"| MIR["MIR::FModule (SSA / Block IR)\n+ MIRPreshader + MaterialIRTranslation DDC"]
    MIR --> MIR2HLSL["MIRToHLSLTranslator.cpp"]
    HLSLTr --> Out["FMaterialCompilationOutput\n(UniformExpressionSet + SubstrateOutput)"]
    MIR2HLSL --> Out
    Out --> Preshader["UE::Shader::FPreshaderData\n(CPU 字节码 VM + 1:1 直拷 + VS 紧凑 UB)"]
    Out --> SM["FMaterialShaderMap (Key: FMaterialShaderMapId)\n+ FMeshMaterialShaderMap (按 VertexFactory 索引)"]
    SM --> SCM["FShaderCompilingManager\n(ShaderCompileWorker / XGE / 二级 DDC / ODSC)"]
    SM --> PSO["IPSOCollector / PrecacheMaterialPSOs\n(异步 PSO 预编译与 Draw 优先级提升)"]
```

1. **双翻译器并行演进**：
   - **传统翻译器**：`FHLSLMaterialTranslator`（`Engine/Source/Runtime/Engine/Private/Materials/HLSLMaterialTranslator.h`）生成去重的 `FShaderCodeChunk` 序列，同时维护有限差分（`DefinitionFinite`）与解析偏导（`DefinitionAnalytic`，`FMaterialDerivativeAutogen`）双套代码，以便在无硬件 `ddx/ddy` 的 Compute/RayTracing 阶段求取精确贴图梯度。
   - **新一代 MIR 翻译器**：在 `ue5-main` 中由 `r.Material.Translator.EnableNew` 启用（`Engine/Source/Runtime/Engine/Private/Materials/MaterialTranslator.cpp`、`Public/Materials/MIR/MIRModule.h`），先将节点图降维至与后端无关的 SSA/基本块中间表示 `MIR::FModule`（含独立 VS/PS/CS `FEntryPoint` 与 `MIRPreshader`），再经 `MIRToHLSLTranslator.cpp` 输出目标着色器代码，并将翻译结果独立缓存在 `MaterialIRTranslation` DDC 桶中。
2. **CPU Preshader 字节码虚拟机与紧凑 Uniform Buffer**：
   - 仅依赖材质参数的常量/标量子图会被提升出 GPU 着色器，编译为 `UE::Shader::FPreshaderData` 字节码（`Engine/Source/Runtime/Engine/Public/Shader/Preshader.h`，支持算术、三角、向量、`TextureSize`、`RuntimeVirtualTextureUniform` 等操作码）。
   - `FUniformExpressionSet::FillUniformBuffer`（`MaterialShared.h`）对简单 1:1 参数映射直接走 `FMaterialUniformParameterEvaluation` 快速拷贝，仅对复合表达式执行 `FMaterialUniformPreshaderHeader` 字节码；同时支持 FP16/FP32 混合区（`UniformPreshaderHalfHead/Tail`）及仅含顶点/网格阶段的 `FCompactUniformExpressionSet`（`UniformBufferVS`），避免将像素贴图/常量错误绑定到几何阶段。
3. **两级 DDC 缓存、ODSC 与异步 PSO 预编译**：
   - `FMaterialShaderMapId` 对基础材质 GUID、质量/特性等级、静态参数、地形层权重、材质层、引用的函数与 MPC、VertexFactory 及 Substrate 配置做确定性哈希（Cooked 构建折叠为 64-bit `RuntimeShaderMapIdHash`）。
   - `FShaderCompilingManager`（`Engine/Source/Runtime/Engine/Public/ShaderCompiler.h`）通过多进程 `ShaderCompileWorker` 异步编译，命中两级缓存（完整 `FMaterialShaderMap` DDC + 单任务 RAM/DDC `ShaderCompilerJobCache.cpp`）并支持按需编译（ODSC）；渲染前经 `IPSOCollector` / `PrecacheMaterialPSOs`（`PSOPrecacheMaterial.h`）提前枚举所有 Pass × VertexFactory 组合预编译 PSO。

### 1.3 Substrate 物理 BSDF 树与自适应可变长 GBuffer

Substrate 彻底取代了 UE4 固定枚举式 `ShadingModel`，将任意复杂材质表达为**物理能量守恒的 BSDF 节点 + 拓扑算子树**：

- **节点与算子**（`Engine/Source/Runtime/Engine/Public/Materials/MaterialExpressionSubstrate.h`、`Engine/Shaders/Shared/SubstrateDefinitions.h`）：
  - **BSDF 叶子**：通用物理 `SlabBSDF`（`DiffuseAlbedo`、`F0`/`F90`、`Roughness`、`Anisotropy`、`Normal`/`Tangent`、次表面 `SSSMFP`/`SSSPhaseAnisotropy`、双波瓣 `SecondRoughness/Weight`、织物绒毛 `Fuzz*`、微闪点 `Glint*`、`SubsurfaceProfile`/`SpecularProfile`），以及专用 `SimpleClearCoatBSDF`、`HairBSDF`、`EyeBSDF`、`SingleLayerWaterBSDF`、`VolumetricFogCloudBSDF`、`UnlitBSDF` 与**新加入的 `ToonBSDF`**（`Engine/Shaders/Private/Substrate/SubstrateToonBSDF.ush`，支持 `UToonProfile` 漫反射/高光色阶坡道与阴影排线纹理）。
  - **拓扑算子**：`HorizontalMixing`（水平混合）、`VerticalLayering`（垂直叠层，自动处理折射/吸收与统计粗糙度传播 `SubstrateStatisticalOperators.ush`）、`Add`、`Weight`、`Select`，辅以物理换算节点（`MetalnessToDiffuseAlbedoF0`、`ThinFilm` 等）。
- **编译期预算裁剪与运行时自适应打包**（`SubstrateMaterialShared.h`、`Substrate.cpp`、`Substrate.ush`、`SubstrateExport.ush`）：
  - 编译期分析算子树（上限 `SUBSTRATE_COMPILATION_OUTPUT_MAX_OPERATOR = 24`，运行时上限 15 个算子 / 8 个 Closure / 4 组共享切空间），静态归类为 `SIMPLE`、`SINGLE`、`COMPLEX`、`COMPLEX_SPECIAL`，超出预算时自动简化（`bMaterialOutOfBudgetHasBeenSimplified`）。
  - 运行时 `PackSubstrateOut` 将变长字节流写入 `MaterialTextureArray`（`Texture2DArray<uint>`，前 3 层走硬件 MRT，超出层走 `MaterialTextureArrayUAVWithoutRTs`，尾 2 层存 SSS 数据），配合 `TopLayerTexture`（高质量法线+粗糙度供 SSR/SSAO/Lumen 直读）、`ClosureOffsetTexture`（8×4-bit 偏移）与 `SampledMaterialTexture`（供 MegaLights/Lumen 随机采样）：
    - **Simple (Layout 0)**：仅 **8 字节/像素**（1 uint 头 + 1 uint 打包 F0/Diffuse，法线/粗糙度复用 `TopLayerTexture`）。
    - **Single (Layout 1)**：30-bit 头 + 自适应单瓣载荷（支持 SSS/清漆/绒毛，无各向异性）。
    - **Complex / ComplexSpecial (Layout 2)**：28-bit 头 + 显式共享切空间（Oct 16:16 法线 + 11:11:10 切线）+ 多 Closure 载荷。
- **Tile 分类与多 Closure 分桶**（`Engine/Shaders/Private/Substrate/SubstrateMaterialClassification.usf`）：
  - `TileMainCS`（支持异步计算 `r.Substrate.AsyncClassification=1`）经 `WaveActiveBitOr` 与 CMask 快速路径将屏幕划分为 9 类 `ESubstrateTileType` 间接绘制/派发队列（及可选 Stencil 掩码），`ClosureTileMainCS` 单独为第 `1..N-1` 个叠加 Closure 生成独立间接队列，确保单层像素零额外光照开销。

### 1.4 Nanite 材质分桶与 MaterialCache

- **Nanite Per-Pipeline 7 模式分桶**（`Engine/Source/Runtime/Renderer/Private/Nanite/NaniteShading.cpp`、`Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf`、`ComputeShaderOutputCommon.ush`）：
  - `FNaniteShadingPipelines::Register` 对每个唯一编译材质管线分配独立 `BinIndex`（最多 65,535 桶），Bindless 下按相同 Shader 聚合成 `FNaniteShadingPipelineGroup`。
  - 根据材质是否含硬件偏导（`FNaniteMaterialFlags.bNoDerivativeOps`）自动分流：**无偏导材质走 100% 活跃像素队列（`FCountPixelsTask`/`FScatterPixelsTask`）；含 `ddx/ddy` 材质走 2×2 Quad 队列（`FCountQuadsTask`/`FScatterQuadsTask` + 4×4-bit `OutputWriteMask`）**。
  - 利用 `IsFullTile` 将满覆盖瓦片从队列前端正序打包、边缘散像素从队列尾部逆序打包，并原生编码 VRS（1×1/1×2/2×1/2×2）；执行阶段为每个可见材质独立派发其**专属特化 Compute Shader / DX12 WorkGraph Shader Bundle**，直接导出 Substrate MRT + `OutTopLayerTarget` + `OutSGGX`。
- **MaterialCache（UV 空间按需虚拟纹理烘焙）**（`Engine/Source/Runtime/Renderer/Private/MaterialCache/`、`Engine/Shaders/Private/MaterialCache/`）：
  - 通过 `FMaterialCacheVirtualProducer` 接入虚拟纹理页请求管线，将昂贵的程序化/多层材质按 UV 瓦片缓存至最多 8 层 A-Buffer 再回写物理 VT 页，支持 3 条路径（`MaterialCacheRenderer.cpp`）：
    1. `HardwareRaster`：UV 空间硬件光栅展开；
    2. `NaniteRaster`：UV 空间 Nanite Vis64 光栅化 + `FindNearestInfillVisPixel` 边缘外扩填缝；
    3. `VertexInvariant`：纯 UV 依赖材质跳过几何光栅化直接 Compute 着色。

---

## 2. `new_rust_engine` 材质系统源码现状（通用数据驱动重构态）

- **资产与 CPU 布局**（[types.rs](../../crates/engine-assets/src/types.rs)、[sggx.rs](../../crates/engine-assets/src/sggx.rs)）：
  - 6 类通用着色模型 `ShadingModel::{ Pbr, Toon, Foliage, Water, Emitter, Terrain }` + 场景无关显式位掩码 `MaterialFlags`（`DOUBLE_SIDED`、`TOP_COAT`、`VERTEX_PALETTE`、`TRIPLANAR_LAYERS`、`UV_LUT`），彻底清除了旧版 `alpine_biome`、瀑布硬编码 WPO、`OutlineMode` 死轮廓管线与核心层硬编码关卡色板（`citadel_surface_palette()` 归位至场景层，核心仅保留通用 `primitives::build_uv_lut_texture`）。
  - 通用 `MaterialAsset` 承载 `base_color`、`metallic`、`roughness`、`emissive`（线性 HDR 辐亮度，零静默倍增）、`alpha_cutoff`、`coat_strength`、多部件顶点色板参数（`vertex_palette_secondary` / `vertex_palette_tip` / `vertex_palette_tip_blend` / `vertex_palette_variation`）、水体波纹/流向参数（`water_foam_color` / `water_foam_strength` / `water_wave_params`）及 7 个不透明贴图槽（`albedo_tex`、`uv_lut_tex`、`normal_tex`、`orm_tex`、`detail_tex_a/b/c`）。
  - SGGX 微表面 NDF（[sggx.rs](../../crates/engine-assets/src/sggx.rs)）完整移植了 UE `TSGGX<float>`（16 轮 Jacobi 特征值求解 + 各向同性拟合 `fit_isotropic`），与体素单元打包精度严格对齐。
- **持久化 `GpuOnly` ABI 与每帧双缓冲全局表面参数**（[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs)、[gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs)、[build.rs](../../crates/engine-render-core/build.rs)）：
  - **112 字节 `GpuMaterial`**（含 `extra_slots.w = MaterialFlags` 与通用 `custom_vec0/1`）存储在 `MemoryLocation::GpuOnly` `materials_buf` 中，按 `AssetId` 脏追踪 + `BTreeMap` 槽位合并经专用 Transfer 队列增量上传（彻底消除每帧全量重建与同偏移 WAW 冒险）。
  - 每帧双缓冲 **128 字节 `GpuWorldSurfaceParams`** 位于 `DynamicFrameBuffers[frame_slot]`（零 Frame N-1 覆写竞态），由各场景自行配置三平面尺度、海拔覆层阈值、陡坡岩层与平地混合参数；同样配置双缓冲 **64 字节 `GpuAtmosphereParams`** 驱动通用高度雾与大气散射。
  - `build.rs` 通过 Slang 编译期特化（`SHADING_BIN` 常量折叠）将 [material_resolve.slang](../../shaders/material_resolve.slang) 静态生成 **6 个独立低 VGPR SPIR-V PSO**（`cs_pbr` / `cs_toon` / `cs_foliage` / `cs_water` / `cs_emitter` / `cs_terrain`），彻底消除 Uber-Shader 寄存器溢出。
- **VisBuffer64 + 4-bit `ShadingMask` + 3-Pass 像素级分桶与 16 B/px 瘦身 GBuffer**（[render-material/src/lib.rs](../../crates/render-material/src/lib.rs)、[material_bin_count.slang](../../shaders/material_bin_count.slang)、[material_bin_reserve.slang](../../shaders/material_bin_reserve.slang)、[material_bin_scatter.slang](../../shaders/material_bin_scatter.slang)、[material_resolve.slang](../../shaders/material_resolve.slang)、[lighting_direct.slang](../../shaders/lighting_direct.slang)）：
  - **已完整落地的 UE 5.7 核心优化**：
    1. **16 B/px 瘦身 GBuffer（较旧版 32 B/px 直降 50% 带宽，且删去 8 B/px 死 `Visibility_RG32UI` 与 16 B/px `GBuf_WorldPos`）**：仅写出 `GBuf_Albedo`（8B）与 `GBuf_Normal`（8B，八面体法线 + 粗糙度 + 向量长度编码 SGGX `ndf_alpha`），下游 `shadow_mask`、`lighting_direct`、`gtao`、`sky_effects` 均直接由 64-bit `vis64_buf` Reverse-Z 深度解析重建相机相对坐标。
    2. **4-bit/px 缓存 `ShadingMask`（0.5 B/px）**：`material_bin_count` 写出每 8×8 瓦片 8 uint 的紧凑 `ShadingMask`，`material_bin_scatter` O(1) 直读桶号，砍掉 75% 随机 BDA 指针追踪；`ClearMatBinMetaBuf` 归位 `render-material`，无冗余图像槽或 push 字段。
    3. **6× 编译期特化低 VGPR PSO + 精确解析偏导**：每个可见材质桶仅执行自身分支（100% 活跃 SIMD 通道）；`material_resolve.slang` 具备透视重心解析 `ddx/ddy`、双时刻动态水体/双帧骨骼运动矢量、体素 `ReverseBrickBits` 逆矩阵反投影、位精确整数格点噪声 `vnoise2`（全象限零方格跳变）与地形三平面 ORM 真实采样；[lighting_direct.slang](../../shaders/lighting_direct.slang) 使用通用表面 `albedo` 推导演算次表面透射与 L2 SH 解析 DC 项，零场景特化魔数。
  - **与 UE5 的剩余代际差异**：仍使用编译期 Slang 静态 6 着色模型与固定 `MaterialAsset`，尚无可视化节点图编译器 / `MIR` / Preshader VM、无多 Closure 叠层 Substrate 算子树、无 8×8 光照 Tile 分桶及 UV 空间 `MaterialCache`。

---

## 2.5 材质的数学计算链路与视觉表现机理（UE5 Substrate vs `new_rust_engine`）

材质系统最终决定像素“**如何响应光线、呈现出金属/冰雪/岩石/水面/针叶/卡通的真实或风格化视觉质感**”。以下从数学公式与着色器执行逐层剖析：

### A. 微表面 PBR 物理渲染核心方程（Cook-Torrance GGX + 法线方差抗锯齿）

对任意不透明表面，反射率方程 $L_o(V) = \int_\Omega f_r(L, V) L_i(L) (N \cdot L)\, d\omega_i$ 的微表面 BRDF 拆分为能量守恒的漫反射项与镜面项（对应 `new_rust_engine` [lighting_direct.slang](../../shaders/lighting_direct.slang) 与 UE `BRDF.ush`）：

$$
f_r(L, V) = k_D \frac{\text{albedo}}{\pi} + \frac{D(N\cdot H, \alpha)\, G(N\cdot V, N\cdot L, \alpha)\, F(V\cdot H, F_0)}{4\,(N\cdot V)(N\cdot L)}
$$

1. **法线分布函数 NDF（Trowbridge-Reitz GGX，决定高光形状与长尾光晕）**：令 $\alpha = \text{roughness}^2$，半程向量 $H = \frac{V+L}{\|V+L\|}$：
   $$
   D(N\cdot H, \alpha) = \frac{\alpha^2}{\pi \left[(N\cdot H)^2(\alpha^2 - 1) + 1\right]^2}
   $$
   - **视觉表现**：$\alpha$ 越小（如积雪 `0.32`、水面 `0.07`），高光越锐利集中；GGX 的长尾特性使粗糙金属/岩石在边缘仍有自然的渐隐辉光。
2. **几何遮蔽项（Smith-Schlick GGX，决定掠射角微表面自阴影）**：$k = \frac{(r+1)^2}{8}$，$G_1(x) = \frac{x}{x(1-k)+k}$，$G = G_1(N\cdot V)\,G_1(N\cdot L)$（UE5 高阶路径采用高度相关 Smith 可见性函数 $V_{\text{SmithJoint}}$ 直接吸收分母 $4(N\cdot V)(N\cdot L)$）。
3. **菲涅尔项（Schlick 近似，决定掠射角镜面反射激增与金属着色）**：
   $$
   F_0 = \text{lerp}(0.04,\ \text{albedo},\ \text{metallic}), \qquad F(V\cdot H, F_0) = F_0 + (1 - F_0)(1 - V\cdot H)^5
   $$
   - 能量守恒漫反射系数 $k_D = (1 - F)(1 - \text{metallic})$：纯金属（`metallic = 1`）漫反射归零、所有反射带本色高光；绝缘体（岩石/雪/水 `metallic ≈ 0`）正视时约 4% 白高光、掠射角反射趋近 100%。
4. **法线方差高光抗锯齿（Specular AA，[material_resolve.slang](../../shaders/material_resolve.slang)）**：
   远景高频法线贴图或细碎几何在单像素内剧烈变化会引发刺眼高光闪烁。通过屏幕空间解析法线导数估算像素内法线方差，并折算入等效粗糙度：
   $$
   \sigma_n^2 = \frac{1}{4}\left(\|\partial_x N\|^2 + \|\partial_y N\|^2\right), \qquad r_{\text{filtered}} = \sqrt{\text{saturate}\!\left(r^2 + \min(2\sigma_n^2,\ 0.18)\right)}
   $$
   - **视觉表现**：近看锐利反光、拉远后自动平滑柔化为柔和缎面高光，彻底消除远景像素噪点闪烁。

### B. UE5 Substrate 物理叠层与多瓣统计光学（Belcour 2018）

UE5 Substrate（`Engine/Shaders/Private/Substrate/SubstrateStatisticalOperators.ush`）不再用经验参数拼凑车漆/湿岩/丝绸，而是将每一层界面建模为含**方向均值 $\mu$、能量 $E$、角方差 $\sigma$** 的光瓣 `FSubstrateLobeStatistic`，经精确统计变换自顶向下复合：

1. **粗糙度与角方差互换（Eq. 6）**：
   $$
   \sigma(r) = \frac{r^{1.1}}{1 - r^{1.1}}, \qquad r(\sigma) = \left(\frac{\sigma}{1 + \sigma}\right)^{1/1.1}
   $$
2. **垂直叠层三大物理算子**（如湿润岩石 = 水膜清漆层 + 底层岩石；车漆 = 清漆 + 金属漆）：
   - **顶层镜面反射**（`SubstrateGetReflectedLobe`）：$E_o = E_i F_{DG}$，$\mu_o = (-\mu_x, -\mu_y, \mu_z)$，$\sigma_o = \sigma_i + \sigma(r_{\text{top}})$ → 产生锐利的第一高光。
   - **透射折射进入底层**（`SubstrateGetRefractedLobe`）：能量按 $E_o = E_i (1 - F_{DG})$ 衰减，折射方向缩放 $\mu_{o,xy} = -\eta_{12} \mu_{i,xy}$，角方差按 $\sigma_o = \frac{\sigma_i}{\eta_{12}} + \sigma(r_{\text{top}})$ 展宽 → 穿过磨砂清漆后底层金属高光自然变模糊（`RoughRefraction`）。
   - **介质吸收（Beer-Lambert 定律，`SubstrateGetTransmittedLobe`）**：按光学厚度 $\tau = \sigma_t \cdot d$（即厚度 / 次表面平均自由程 MFP）衰减 $E_o = E_i e^{-\tau}$ → 形成玉石/树叶/水体的厚度染色与深邃感。
3. **特殊物理视觉表现**：
   - **各向异性 GGX**：将标量 $\alpha$ 沿切线/副切线拆分为 $(\alpha_x, \alpha_y)$，拉丝金属/头发呈现垂直于纹理方向的长条状高光带。
   - **织物绒毛（Fuzz / Sheen）**：叠加倒置分布的微纤维背向散射光瓣，在织物/苔藓边缘产生柔和绒感泛白。
   - **双波瓣（Haziness）**：按 `SecondRoughnessWeight` 混合尖锐核与宽晕尾两个 GGX 波瓣，消除单波瓣的“塑料感”。

### C. VisBuffer64 解析透视重心与解析偏导算法（无 2×2 Quad Helper Lanes）

在 Compute Shader（如 [material_resolve.slang](../../shaders/material_resolve.slang) `computeAnalyticBary`）中无法使用像素着色器的硬件 `ddx/ddy`，但可通过 3 个裁剪空间顶点 $c_0, c_1, c_2$ 精确解析求出透视校正重心 $\lambda$ 及屏幕微分 $\partial_x \lambda, \partial_y \lambda$：

1. 令 $w_i^{-1} = 1/c_{i,w}$，NDC 坐标 $p_i = c_{i,xy} \cdot w_i^{-1}$，面积行列式 $\det = (p_1 - p_0) \times (p_2 - p_0)$。
2. 屏幕空间仿射边函数梯度 $D_i = (p_{j,y} - p_{k,y})/\det$，$E_i = (p_{k,x} - p_{j,x})/\det$，乘以透视倒数得 $D_w = D \odot w^{-1}$，$E_w = E \odot w^{-1}$。
3. 在像素中心 $\Delta = p_{\text{pixel}} - p_0$ 处，齐次分子 $n = (w_0^{-1}, 0, 0) + D_w \Delta_x + E_w \Delta_y$，分母 $S = n_x + n_y + n_z$，由商法则一步得精确透视重心与每像素偏导：
   $$
   \lambda = \frac{n}{S}, \qquad \frac{\partial \lambda}{\partial x} = \frac{D_w - \lambda \sum D_w}{S} \cdot \frac{2}{W}, \qquad \frac{\partial \lambda}{\partial y} = \frac{E_w - \lambda \sum E_w}{S} \cdot \frac{2}{H}
   $$
4. 由此直接导出任意顶点属性（UV、世界坐标、法线）的精确梯度：$\partial_x u = \sum u_i \partial_x \lambda_i$，驱动 `SampleGrad` 各向异性 Mip 选择与无切线缓冲的解析切空间法线贴图（`perturbNormalAnalytic`），**彻底免除硬件 2×2 Quad 边缘辅助像素的 20%–60% 算力浪费**。

### D. `new_rust_engine` 六大材质的计算与视觉表现对照

| 材质分桶 | 着色器核心算法（[material_resolve.slang](../../shaders/material_resolve.slang) + [lighting_direct.slang](../../shaders/lighting_direct.slang)） | 最终视觉表现 |
| :--- | :--- | :--- |
| **PBR + 通用环境覆层** | 硬件 `BC7_SRGB` 采样 Albedo、线性 ORM（AO×0.65 / Roughness / Metallic）、`BC5_UNORM` 解析 TBN 法线贴图、可选动态宽度 `UV_LUT` 调色板与双面法线翻转；携带 `MAT_FLAG_TOP_COAT` 时按 `GpuWorldSurfaceParams` 海拔与法线朝上度叠加通用环境顶层覆层（积雪/霜/灰尘） | 建筑屋顶/岩石顶面自然覆盖薄雪并具柔和冰晶高光，背风立面保留木石原质，且不污染未标记 `TOP_COAT` 的热带/室内资产 |
| **三平面多层地形** | 携带 `MAT_FLAG_TRIPLANAR_LAYERS` 时按 $\|N\|^4$ 归一化三平面权重经 SVT 采样 `base / coat / strata / ground` 4 套贴图、三平面 `BC5` 法线与三平面 `ORM`；结合位精确整数格点 `fbm2` 与正弦岩层 `sin(0.085y + 5.2·macro)` 按 `GpuWorldSurfaceParams` 参数混合陡坡岩脉、平地地表与高/低海拔覆层 | 悬崖峭壁零 UV 拉伸、全象限负坐标零接缝/零方格，呈现清晰断层脉络与自然覆层过渡 |
| **通用数据驱动水体 / 流体** | 由 `custom_vec0`（泡沫色与强度）和 `custom_vec1`（`[wave_speed, world_wave_amp, uv_flow_speed, uv_disp_amp]`）统一驱动：既可叠加 6 组多方向 Gerstner 正弦波求解析梯度与波峰泡沫，也可驱动 UV 纵向流向波纹与双时刻速度场（无需任何瀑布特化位） | 镜面低糙峡湾涌浪波光粼粼、瀑布/急流具连贯高速泡沫与准确 TAA 运动矢量 |
| **双面植被 + SGGX 体素** | 支持纹理模式与通用 `MAT_FLAG_VERTEX_PALETTE`（`custom_vec0/1` 控制次色/叶梢色/空间变化）；近景三角采用由表面 `albedo` 推导的通用双面漫反射 + 次表面背光透射；远景稀疏体素由 `GBuf_Normal.xyz` 长度还原 `ndf_alpha`，执行 UE5 解析 **SGGX 微表面 BRDF**（配合 L2 SH 精确 DC 项，详见 [07 篇](07_nanite_voxelization_and_skinning.md)） | 近景 3D 针叶清晰锐利，远景体素林呈毛茸茸体散射质感，与近景无缝衔接无方块感或压暗跳变 |
| **卡通 Toon** | 2 段硬边缘台阶 `smoothstep(0.02,0.14,N·L)*shadow`（暗部 0.28 / 亮部 1.0）、锐利高光块 `smoothstep(0.86,0.94,N·H)`、菲涅尔边缘光 `pow(1-N·V, 3.2)`，支持双面法线与动态 `UV_LUT` 色板 | 角色层次鲜明，在大世界写实光影下保持清晰轮廓识别度 |
| **自发光 Emitter** | 直接输出作者线性 HDR `emissive`（无全局硬编码倍率）并直通写入 HDR 缓冲；所有其他着色模型亦尊重 `mat.emissive` 叠加 | 窗灯/火盆/符文灯塔在暮色与夜晚形成物理可控的高动态范围视觉锚点 |

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`） | `new_rust_engine`（当前重构落地态） |
| :--- | :--- | :--- |
| **材质创作与继承** | 任意节点图（`UMaterialExpression` + Function + Layer + Substrate 算子树）+ `UMaterial → MIC → MID` 继承 + 全局 `MPC` | 6 通用着色模型 + 场景无关 `MaterialFlags` + `custom_vec0/1` + 每帧双缓冲 128B `GpuWorldSurfaceParams`（零关卡硬编码）；尚无节点图与 MIC/MID 继承 |
| **编译与缓存体系** | 双翻译器（`FHLSLMaterialTranslator` + `MIR::FModule`）+ 按 VF/Pass 排列的 `FMaterialShaderMap` + 分布式编译 + 二级 DDC/ODSC + 异步 `IPSOCollector` 预缓存 | `build.rs` 编译期静态特化 6 个低 VGPR 材质分桶 PSO（共 40 个 `.slang` 着色器）并内嵌 SPIR-V；零运行时图编译与磁盘 `VkPipelineCache` |
| **运行时代理与参数** | GT/RT 严格分离（`FMaterialRenderProxy`），CPU **Preshader VM** 延迟/异步求值并填充独立 UB + VS 紧凑 `UniformBufferVS` | 持久化 `GpuOnly` 112B `GpuMaterial` 表 + 按 `AssetId` 脏追踪 + `BTreeMap` 合并经专用 Transfer DMA 增量上传 + 双缓冲 `GpuWorldSurfaceParams`（零帧间竞态） |
| **BRDF 与着色表达** | 物理组合式 **Substrate** 多瓣 BSDF 代数（最多 8 Closure/px：清漆/双波瓣/各向异性/绒毛/微闪点/SSS-MFP/薄片干涉/Hair/Eye/SLW/ToonProfile）+ 解析 SGGX | 单瓣 Cook-Torrance GGX + 2 段 Toon + 通用双面植被/次表面透射 & **UE5 解析 SGGX 微表面 BRDF** + 通用流体水体 + HDR 自发光；无多层 Substrate 算子树 |
| **VisBuffer 分桶与 GBuffer** | 7 模式分桶（自动区分 Pixel / 2×2 Quad、Full-Tile/Loose 打包、VRS、Per-Pipeline 独立 Shader Bundle）→ 自适应 `MaterialTextureArray`（Simple 仅 **12B/px**）+ Tile/Closure 分类 + **MaterialCache** | 3-Pass Morton 像素分桶 + **4-bit `ShadingMask`（0.5 B/px）** + **6× 特化低 VGPR PSO**（解析偏导、100% SIMD）→ **16 B/px 瘦身 GBuffer**（删除 `GBuf_WorldPos` 与死 `Visibility_RG32UI`） |
| **业务与核心解耦** | 编译层（`Engine`）、RHI（`RenderCore`）、渲染扩展（`Renderer`）通过抽象接口与 Uniform 协议彻底解耦 | **核心层 100% 场景无关**：彻底清除 `alpine_biome`、瀑布特化、色板硬编码与死轮廓管线，全部差异通过 `MaterialFlags`、`custom_vec0/1`、`GpuWorldSurfaceParams` 与 `GpuAtmosphereParams` 数据驱动 |

---

## 4. `new_rust_engine` 演进路线（现状与下一阶段）

- **已完成（P0 + P1）**：16 B/px 瘦身 GBuffer（删去 `GBuf_WorldPos` 与死 `Visibility_RG32UI`）、4-bit `ShadingMask` O(1) Scatter、6× 编译期特化低 VGPR PSO、持久化 `GpuOnly` 脏追踪 112B `GpuMaterial`、每帧双缓冲 128B `GpuWorldSurfaceParams`、全仓场景特化清零与全象限位精确 `vnoise2`。
1. **P2 — Substrate-Lite 双瓣 Slab + 8×8 光照 Tile 分类 + 地形 MaterialCache**：
   - 引入 `MaterialInstanceAsset` 覆写链，以统一双瓣 Slab + 可选 ToonRamp 解耦表面材质求值与光照积分，增加 8×8 Tile 分类避免多模型同 Wave 分歧；对三平面地形引入 UE5 **MaterialCache** 式按需 UV/世界瓦片烘焙至物理 VT 池。
2. **P3 — 轻量材质图编译器与持久化缓存**：
   - 构建 `material-compiler` crate（JSON/RON 材质图 → IR → Slang 模块），以内容哈希磁盘缓存 SPIR-V 与 `VkPipelineCache`，支持异步 Worker 编译。
