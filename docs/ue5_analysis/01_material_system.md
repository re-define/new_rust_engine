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

## 2. `new_rust_engine` 材质系统源码现状

- **资产与 CPU 布局**（[types.rs](../../crates/engine-assets/src/types.rs)、[sggx.rs](../../crates/engine-assets/src/sggx.rs)）：
  - 固定 6 枚举 `ShadingModel::{ Pbr, Toon, Foliage, Water, Emitter, Terrain }` + `OutlineMode::{ Off, Hull, Image }`。
  - 扁平结构 `MaterialAsset` 含 `base_color`、`metallic`、`roughness`、`emissive`、`alpha_cutoff`、`double_sided`、场景特化开关 `alpine_biome` 与 7 个固定贴图句柄槽位（`albedo`、`surface_palette`、`normal`、`orm`、`detail_a/b/c`）。无节点图、无实例继承、无全局参数集。
  - SGGX 微表面 NDF（[sggx.rs](../../crates/engine-assets/src/sggx.rs)）完整移植了 UE `TSGGX<float>`（16 轮 Jacobi 特征值求解 + 各向同性拟合 `fit_isotropic`），与体素单元打包精度对齐。
- **GPU BDA ABI 与编译流程**（[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs)、[gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs)、[build.rs](../../crates/engine-render-core/build.rs)）：
  - 80 字节 `GpuMaterial` POD 经每帧遍历 `RenderSnapshot::items` + 临时 `HashMap<AssetId, u32>` 重建上传至 `CpuToGpu` `materials_buf`（硬上限 `MAX_MATERIALS = 1024`）。
  - 全部 30 个 `.slang` 着色器在 `cargo build` 阶段由 `build.rs` 静态编译为 SPIR-V 并 `include_bytes!` 内嵌，无运行时材质编译、无排列组合管理、无磁盘管线缓存。
- **VisBuffer64 + 3-Pass 像素级分桶 + 单一 Uber-Shader 解析**（[render-material/src/lib.rs](../../crates/render-material/src/lib.rs)、[material_bin_count.slang](../../shaders/material_bin_count.slang)、[material_bin_reserve.slang](../../shaders/material_bin_reserve.slang)、[material_bin_scatter.slang](../../shaders/material_bin_scatter.slang)、[material_resolve.slang](../../shaders/material_resolve.slang)、[lighting_direct.slang](../../shaders/lighting_direct.slang)）：
  - **已对齐 UE5 的核心亮点**：几何层彻底剥离材质代码仅输出 64-bit `vis64_buf`；材质层采用 `Count`（8×8 Morton Z-Order + Wave 标量化 + 天空清理）→ `Reserve`（6 桶前缀和 + Indirect 参数）→ `Scatter`（紧凑 1D 像素表）三阶段像素级分桶，100% 活跃 SIMD 通道；`material_resolve.slang` 具备精确透视重心解析 `ddx/ddy` 导数、双帧骨骼运动矢量、体素 `ReverseBrickBits` 逆矩阵反投影及 SGGX 展宽向量长度编码；[lighting_direct.slang](../../shaders/lighting_direct.slang) 落地了 UE5 解析 SGGX 双面植被微表面 BRDF。
  - **源码暴露的真实瓶颈**：
    1. **6 次 Indirect 派发均绑定同一巨型 `pipelines.material_resolve`**：简单 PBR 像素被迫背负 4 贴图三平面 FBM 地形 + 6 波 Gerstner 水面 + 调色板 + 体素砖的全部 VGPR 寄存器开销，且内部仍有大量 `alpine_biome` / `is_voxel_brick` 运行时分支。
    2. **GBuffer 带宽偏重且存在死目标**：`FrameRenderTargets`（[gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs)）分配了 **32 B/px** GBuffer（`Albedo` RGBA16F 8B + `Normal` RGBA16F 8B + `WorldPos` RGBA32F **16B**），外加 4B Motion、8B `vis64_buf`、4B D32 以及一个**完全未使用的 8B/px `Visibility_RG32UI` 纹理**（合计 56 B/px，其中 `WorldPos` + `Visibility_RG32UI` 净浪费 24 B/px）。
    3. **`material_bin_scatter` 二次指针追踪**：因缺少类似 UE5 的 16-bit `ShadingMask`，Scatter 阶段重复执行 `vis64 → job → instance → material` 的随机 BDA 读取。
    4. **光照单 Pass 无分块分类**：`lighting_direct.slang` 以单一全屏 `[8,8,1]` Compute Pass 线性遍历所有 `GpuLight`，不同着色模型在同一 Wave 内分歧。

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
| **PBR + 高山积雪** | 采样 Albedo（`srgbToLinear`）、ORM（AO×0.65 / Roughness / Metallic）、解析 TBN 法线贴图；高山模式下按法线朝上度与海拔 `smoothstep(0.64,0.88,N.y) * smoothstep(2,20,y)` 混入高反照率低粗糙（`0.32`）积雪层 | 建筑屋顶/岩石顶面自然覆盖薄雪并具柔和冰晶高光，背风立面保留木石原质 |
| **高山三平面地形** | 按 $\|N\|^4$ 归一化三平面权重采样玄武岩、雪、红铁矿、林地 4 套贴图 + 三平面法线；叠加宏/微双频 `fbm2` 与正弦岩层 `sin(0.085y + 5.2·macro)`，陡坡高海拔析出红铁矿脉，平缓低海拔铺林地苔藓，高海拔/河谷平地按曲率噪声覆雪 | 悬崖峭壁零 UV 拉伸，呈现红铁矿断层脉络与层次分明的雪线过渡 |
| **峡湾水面 / 瀑布** | 峡湾模式叠加 6 组不同方向/频率/相速的 Gerstner 正弦波求解析梯度扰动法线，波峰超过阈值 `smoothstep(0.045,0.095,crest)` 混出白沫并提高粗糙度（`0.07→0.24`）；瀑布模式按纵向相位条纹生成高速流水泡沫 | 深蓝绿镜面低糙峡湾波光粼粼、动态涌浪带细碎泡沫 |
| **双面植被 + SGGX 体素** | 近景三角采用双面漫反射 + 背光透射 `saturate(-N·L)*0.45`；远景稀疏体素由 `GBuf_Normal.xyz` 长度还原 `ndf_alpha`，执行 UE5 解析 **SGGX 微表面 BRDF**（`sggxProjectedArea` + `sggxDiffuse` + `sggxConvolve` 高光卷积 + 逆光 GGX 透射，详见 [07 篇体素化与 SGGX 算法全解](07_nanite_voxelization_and_skinning.md)） | 近景 3D 针叶清晰锐利，远景体素林呈毛茸茸体散射质感，与近景无缝衔接无方块感 |
| **卡通 Toon** | 2 段硬边缘台阶 `smoothstep(0.02,0.14,N·L)*shadow`（暗部 0.28 / 亮部 1.0）、锐利高光块 `smoothstep(0.86,0.94,N·H)`、菲涅尔边缘光 `pow(1-N·V, 3.2)`，配合独立 `VIS_KIND_OUTLINE` 背面外扩描边 | 角色层次鲜明，在大世界写实光影下仍具清晰的轮廓识别度 |
| **自发光 Emitter** | `max(albedo, emissive) * 3.2` 跳过直接光照直通写入 HDR 缓冲 | 窗灯/符文灯塔在暮色与夜晚形成高动态范围视觉锚点 |

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`） | `new_rust_engine`（当前实现） |
| :--- | :--- | :--- |
| **材质创作与继承** | 任意节点图（`UMaterialExpression` + Function + Layer + Substrate 算子树）+ `UMaterial → MIC → MID` 继承 + 全局 `MPC` | 固定扁平 `MaterialAsset`（6 枚举 + 7 槽位 + `alpine_biome` 布尔），无图、无继承、无全局参数集 |
| **编译与缓存体系** | 双翻译器（`FHLSLMaterialTranslator` + `MIR::FModule`）+ 按 VF/Pass 排列的 `FMaterialShaderMap` + 分布式编译 + 二级 DDC/ODSC + 异步 `IPSOCollector` 预缓存 | `build.rs` 构建期静态编译 30 个 `.slang` 并内嵌二进制；零排列、零运行时编译、零 PSO 磁盘缓存 |
| **运行时代理与参数** | GT/RT 严格分离（`FMaterialRenderProxy`），CPU **Preshader VM** 延迟/异步求值并填充独立 UB + VS 紧凑 `UniformBufferVS` | 每帧全量扫描 `snapshot.items` + 临时 `HashMap` 重建 80B `GpuMaterial` 表（上限 1,024）；无脏标记、无 Preshader |
| **BRDF 与着色表达** | 物理组合式 **Substrate** 多瓣 BSDF 代数（最多 8 Closure/px：清漆/双波瓣/各向异性/绒毛/微闪点/SSS-MFP/薄片干涉/Hair/Eye/SLW/ToonProfile）+ 解析 SGGX | 单瓣 Cook-Torrance GGX + 2 段 Toon + 双面植被 & **UE5 解析 SGGX 微表面 BRDF** + 自发光；无清漆/各向异性/SSS/多层 |
| **VisBuffer 分桶与 GBuffer** | 7 模式分桶（自动区分 Pixel / 2×2 Quad、Full-Tile/Loose 打包、VRS、Per-Pipeline 独立 Shader Bundle）→ 自适应 `MaterialTextureArray`（Simple 仅 **8B+4B TopLayer = 12B/px**）+ Tile/Closure 分类 + **MaterialCache** | 3-Pass Morton 像素分桶（解析导数、100% SIMD）→ 6 次 Indirect 全部执行单一 Uber `material_resolve.slang` → 固定 **32B/px** GBuffer（含可重建的 16B `WorldPos`）+ 8B 废弃 `Visibility_RG32UI` |
| **业务与核心解耦** | 编译层（`Engine`）、RHI（`RenderCore`）、渲染扩展（`Renderer`）通过抽象接口与 Uniform 协议彻底解耦 | Crate 物理分层清晰，但关卡特定逻辑（`alpine_biome` 海拔积雪/红铁矿脉、瀑布 WPO `inst.flags & 2u`、网格名启发式）直接耦合在核心着色器内 |

---

## 4. `new_rust_engine` 演进路线建议

1. **P0 — 瘦身 GBuffer（-24 B/px）+ 消除二次追踪 + Slang 管线特化**：
   - 删除死目标 `Visibility_RG32UI` 与 `GBuf_WorldPos`，改为在 `lighting_direct.slang` / `shadow_mask.slang` 中由 Reverse-Z 深度重建相机相对坐标；GBuffer 压缩至 12–16 B/px（Oct 16:16 法线 + 8-bit 粗糙度 + 8-bit SGGX `ndf_alpha` + 打包元数据）。
   - 在 `material_bin_count` 写出 `R16_UINT` `ShadingMask`，让 `material_bin_scatter` O(1) 读取 Bin ID，砍掉 75% 随机 BDA 指针追踪。
   - 利用 Slang 编译期特化/泛型（`IMaterialSurface`）将 `material_resolve.slang` 拆分为 6–8 个独立低 VGPR 管线（如 `PbrTri`、`FoliageSggxVoxel`、`Terrain`、`Water`、`Toon` 等），真正释放按桶分派的寄存器与 Occupancy 红利。
2. **P1 — 持久脏跟踪材质表 + 材质实例 + 参数块 ABI**：
   - 将 `GpuMaterial` 演进为 `16B 头 { pipeline_id, flags, param_offset, vt_offset } + 变长 BDA 参数池`，引入 `MaterialInstanceAsset` 与全局 `MaterialParameterCollection` BDA，彻底移除 `alpine_biome` 硬编码与每帧全量重建。
3. **P2 — Substrate-Lite 统一 Slab + 8×8 光照 Tile 分类 + 地形 MaterialCache**：
   - 以统一双瓣 Slab + 可选 ToonRamp 解耦表面材质求值与光照积分，增加 8×8 Tile 分类与分簇光源网格（Clustered Lighting）；对当前每像素 15 次采样的三平面地形引入 UE5 **MaterialCache** 式按需 UV/世界瓦片烘焙至物理 VT 池。
4. **P3 — 轻量材质图编译器与持久化缓存**：
   - 构建 `material-compiler` crate（JSON/RON 材质图 → IR → Slang 模块），以内容哈希磁盘缓存 SPIR-V 与 `VkPipelineCache`，支持异步 Worker 编译。
