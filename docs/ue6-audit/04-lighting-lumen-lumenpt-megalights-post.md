# 04. 光照、Lumen / LumenPT、MegaLights、体积材质与后处理深度审计（UE 6.0 vs UE 5.10）

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01 Core/World/Mass/PCG](01-core-world-streaming-crowd.md) · [02 物理/Mover/UAF](02-physics-mover-uaf.md) · [03 几何/材质/阴影/RHI](03-geometry-material-shadow-rhi.md) · [05 26模块改进方案](05-engine-gap-analysis-and-roadmap.md) · [06 《巫师 4》演示蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)

> **源码核实基线（只读参考）**
> - **`[UE6]`**：`D:\resource\code\UnrealEngine-ue6-main`（`Engine/Build/Build.version`：**6.0.0**，分支 `UE6` — 包含聚焦演进的光照核心子树 `Renderer/Private/{Lumen, LumenPT, MegaLights}` 及配套 `Engine/Shaders/Private/{Lumen, LumenPT, MegaLights}`）。
> - **`[UE5.10]`**：`D:\resource\code\UnrealEngine`（`Engine/Build/Build.version`：**5.10.0**，分支 `UE5` — 完整延迟渲染器，含 `Lumen`、`LumenPT`、`MegaLights`、`StochasticLighting`、`RayTracing`、`SkyAtmosphere`、`VolumetricFog`、`VolumetricCloud`、`HairStrands`、`SingleLayerWater`、`PostProcess`/TSR）。

> **按模块独立深读入口（5 篇独立手册）**：本篇专题涵盖的 5 大 UE 6.0 / 5.10 光照、参与介质与后处理子系统均已拆分为包含文件树、位布局、数学推导、运行流、`.Build.cs` 依赖边界与 CVar 索引的独立深度手册：

| 模块独立手册 | 核心覆盖范围 |
| :--- | :--- |
| [`LumenPT`](./modules/lumen-pt.md) | UE 6.0 硬件路径追踪光照管线、跨厂商 SER 与 `LumenPTWorldCache` |
| [`Lumen`](./modules/lumen.md) | UE 6.0 混合全局光照、ScreenProbe、RadianceCache 与解耦 `LumenWorldCache` |
| [`MegaLights`](./modules/megalights.md) | UE 6.0 随机多光源直接光照、Bloom 历史引导、分层 WRS 与时空降噪 |
| [`SkyAtmosphere`、`VolumetricFog`、`VolumetricCloud`、`HairStrands` & `SingleLayerWater`](./modules/atmosphere-volumetrics-hair-water.md) | 物理大气、参与介质、Marschner 发丝毛发与单层水体管线 |
| [`PostProcess`](./modules/postprocess-tsr-aces2.md) | TSR 11 阶段时域超分、直方图/双边网格曝光、Bloom 与 ACES 2.0 色彩管线 |

---

## 1. `[UE6]` vs `[UE5.10]` 差异总览与架构演进主线

### 1.1 源码 MD5 变更统计总览

通过对 `[UE6]` 与 `[UE5.10]` 两个代码树中重叠的渲染器 C++ 与 HLSL 着色器文件执行逐文件 MD5 比对，得到以下精确差异统计：

| 子系统模块 | C++ 文件（一致 / 修改 / `[UE6]` 新增） | Shader 文件（一致 / 修改） | `[UE6]` 核心演进主线 |
| :--- | :---: | :---: | :--- |
| **`LumenPT`** | 5 / 3 / 0 | 5 / 9 | 跨厂商 `RayTracingHitObject.ush` SER 抽象替代 `NvReorderThread`；从 `FDeferredShadingSceneRenderer` 解耦至 `FLumenSceneRenderer` 与 `LumenPT::RenderIndirectLighting`；世界缓存自发光 FP16 溢出保护 |
| **`MegaLights`** | 5 / 8 / 0 | 28 / 4 | 模块化 `FMegaLightsSceneExtension` + `FMegaLightsSceneRenderer` + `UE_DEFINE_MODULAR_SHOW_FLAGS`；`SHADER_SPECIALIZATION_*` 消除排列爆炸；`HAIR_VOLUMETRIC_SCATTERING` 体积各向异性毛发散射 |
| **`Lumen`（经典与 WorldCache）** | 8 / 55 / **4** | 70 / 35 | 新增 `LumenSceneExtension.{h,cpp}` / `LumenSceneRenderer.h` / `LumenShowFlags.h` 实现渲染器插件化；**`LumenWorldCache` 重大重构**（1M 稀疏哈希表 + 512K 紧凑数据池 + 每帧 256 项后向退碎片 + 父级剪贴图继承 + 3 反弹路径反向传播）；接入 `AmbientLightingVolume` 与 Substrate 3D 蓝噪声反射 |
| **大气 / 体积 / 毛发 / 水体 / 后处理** | 基线源自 `[UE5.10]` | 基线源自 `[UE5.10]` | Bruneton + 几何级数多散射大气；Halton(2,3,5) + Frostbite 解析积分体积雾；双瓣 HG + Wrenninge 倍频体积云；DOM/虚拟体素 + Marschner + 双散射毛发；单层水体双边折射；11 阶段 TSR + 64-bin 曝光/双边局部曝光 + Gaussian/FFT Bloom + Filmic / ACES 1.3 / **ACES 2.0**（源码核实**无 AgX**） |

### 1.2 UE 6.0 光照架构四大演进主线

1. **渲染器高度模块化（`ISceneExtension` / `ISceneExtensionRenderer`）**：UE 5 时期堆积在巨型类 `FDeferredShadingSceneRenderer` 中的 Lumen、LumenPT 与 MegaLights 成员方法被系统性剥离，分别收归 `FLumenSceneExtension` / `FLumenSceneRenderer`（`[UE6]` `LumenSceneExtension.h`、`LumenSceneRenderer.h`）与 `FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer`（`[UE6]` `MegaLights.h`），配合 `UE_DEFINE_MODULAR_SHOW_FLAGS` 与稀疏图元数据 `FScenePrimitiveData::TDataArraySparse`，降低核心渲染循环的编译耦合与跨帧状态维护复杂度。
2. **统一世界空间哈希缓存范式（World-Space Spatial Hash Radiance Cache）**：从 `LumenPTWorldCache` 的 1M 固定槽线性探测，演进至 `[UE6]` 经典 `LumenWorldCache` 的**哈希索引与数据池解耦（1M HashTable + 512K Data Pool）+ GPU FreeList + 每帧 256 项后向退碎片 + 父级剪贴图历史继承 + 3 反弹路径反向传播**，逐步打破经典 Lumen 对 Mesh Cards 代理几何（Surface Cache）的强依赖。
3. **硬件光线追踪的跨厂商标准化与着色器特化**：`LumenPT` 将 NVIDIA 私有 SER 内建函数迁移至跨厂商 `RayTracingHitObject.ush`；`MegaLights` 将 `FReferenceMode`、`FDownsampleFactorX/Y` 从 `SHADER_PERMUTATION_*` 迁移至 `SHADER_SPECIALIZATION_*`，以管线特化常量取代着色器变体膨胀。
4. **全链路随机化光照（Stochastic Lighting）与宽色域感知色彩管理**：MegaLights 与 Lumen 共享 `StochasticLighting` 基础设施（4-rooks 降采样、Tile 分类、时空重投影编码）；后处理端通过 11 阶段 TSR 吸收直接/间接光照刻意保留的残余高频噪声，并以 **ACES 2.0（Hellwig2022 CAM16 + Michaelis-Menten）** 完成面向 HDR/宽色域显示器的感知色调映射。

---

## 2. UE 6.0 `LumenPT`（路径追踪 Lumen）深度剖析

**核心源码路径**：
- `[UE6]` `Engine/Source/Runtime/Renderer/Private/LumenPT/{LumenPT.cpp, LumenPT.h, LumenPTInternal.h, LumenPTWorldCache.cpp, LumenPTWorldCache.h, LumenPTVisualize.cpp}`
- `[UE6]` `Engine/Shaders/Private/LumenPT/{LumenPT.ush, LumenPTDirectLighting.usf, LumenPTInitialSampling.usf, LumenPTPathResolve.usf, LumenPTMaterialSampling.ush, LumenPTLightSampler.ush, LumenPTLightSampling.ush, LumenPTRayTracing.ush, LumenPTWorldCache.ush, LumenPTWorldCacheUpdate.usf, LumenPTWorldCacheSampleMaterial.usf, LumenPTWorldCacheLighting.usf}`

### 2.1 模块作用与定位

`LumenPT` 是 UE 5.10 引入、并在 UE 6.0 中完成跨厂商 SER 与模块化重构的实验性**全硬件路径追踪光照管线**（`r.LumenPT.Supported`、`r.LumenPT.Allowed`，对应 `EDiffuseIndirectMethod::LumenPT` 与 `EReflectionsMethod::LumenPT`）。其核心定位是将直接光照（`r.LumenPT.DirectLighting=1`）与间接漫反射/高光反射（`r.LumenPT.IndirectLighting=1`）统一为**单路径 1-spp 全分辨率硬件路径追踪器**，通过射线锥足迹准则将高阶弹射提前终止并接入持久化世界空间哈希辐射缓存 `LumenPTWorldCache`，以取代传统 Screen-Probe + Mesh Cards 混合架构。

**硬性平台与硬件依赖**（`LumenPT::IsSupported` / `LumenPT::ShouldCompileShaders` / `LumenPT::ModifyCompilationEnvironment`，`[UE6]` `LumenPT.cpp:195-225`）：
- **Shader Model 6（`ERHIFeatureLevel::SM6`）** 与 **WaveOps**；
- **全量硬件光线追踪**（`Lumen::UseHardwareRayTracing`）；
- **Inline Ray Tracing**（`LUMEN_HARDWARE_INLINE_RAYTRACING=1`、`CFLAG_InlineRayTracing`），用于在计算着色器直接遍历 TLAS 及无需执行 CHS 即可从 `HitObject` 提取几何法线；
- **Shader Execution Reordering（SER）**（`RAY_TRACING_USE_SER=1`），用于重排高发散二次弹射的材质求值线程；
- **预计算空间填充曲线误差扩散 RNG 纹理**（`RANDSEQ_SFC_TEXTURE=1`，`FRandomSequence`）。

### 2.2 核心数据结构与位布局

#### 2.2.1 `LumenPTWorldCache` 持久化 RDG 缓冲与 32-bit 空间哈希键

`FSceneViewState::LumenPT.WorldCache` 跨帧持久化维护 5 组核心 GPU 缓冲（默认最大条目数 `WorldCacheMaxEntries = 1,048,576` 即 1M 槽位）：
1. `RWLumenPTWorldCacheHashTable`（`StructuredBuffer<uint>`）：存储 32-bit `HashKey`（`0` 表示空槽 `WORLD_CACHE_INVALID_HASH_KEY`）。
2. `RWLumenPTWorldCacheHeader`（`StructuredBuffer<uint>`）：存储条目活跃标记与累积计数。
3. `RWLumenPTWorldCacheData`（`StructuredBuffer<uint4>`）：存储条目世界空间坐标与八面体法线。
4. `RWLumenPTWorldCacheMaterial`（`StructuredBuffer<uint2>`）：存储采样后的材质反照率与自发光。
5. `RWLumenPTWorldCacheLighting`（`Buffer<float3>`）：存储时域累积后的预曝光出射辐射度。

精确位布局定义（验证自 `[UE6]` `LumenPTWorldCache.ush:99-251`、`LumenPT.ush:15-38`、`LumenPTLightSampler.ush:30-72`）：

| 数据结构 / 字段 | 总位宽 | 位段分布（LSB → MSB） | 编码规则与语义 |
| :--- | :---: | :--- | :--- |
| **`HashKey`** (`GetHashTableKey`) | 32-bit | `[0..7]` `CellCoord.x & 0xFF` (8b)<br>`[8..15]` `CellCoord.y & 0xFF` (8b)<br>`[16..23]` `CellCoord.z & 0xFF` (8b)<br>`[24..28]` `ClipmapIndex` (5b, `8..31`)<br>`[29..31]` `CubeFaceIndex` (3b, `0..5`) | 位置加偏移 `WORLD_CACHE_POSITION_BIAS = 0.01`，还原绝对世界坐标并加抖动后取模 256；法线按最大绝对分量映射到 6 面立方体索引 `0..5` |
| **`FWorldCacheHeader`** (`PackWorldCacheHeader`) | 32-bit | `[0]` `bMarked` (`0x1`)<br>`[1]` `bValidData` (`0x2`)<br>`[2..15]` 未使用 (14b)<br>`[16..23]` `LastUsed` (8b, 驱逐阈值 `> 16`)<br>`[24..31]` `NumFramesAccumulated` (8b, 上限 `12`) | 路径命中后通过 `InterlockedOr` 原子置位 `bMarked`；`UpdateCS` 逐帧递增 `LastUsed` 并清除 `bMarked` |
| **`FWorldCacheEntry`** (`PackWorldCacheEntry`) | 128-bit (`uint4`) | `.xyz`：`asuint(WorldPos.xyz)` (96b)<br>`.w[0..15]`：`OctNormal.x` (16b UNORM)<br>`.w[16..31]`：`OctNormal.y` (16b UNORM) | 坐标减去 `PrimaryView.PreViewTranslation` 存为世界坐标；八面体法线量化至 `[0, 65535]` |
| **`FWorldCacheMaterial`** (`PackWorldCacheMaterial`) | 64-bit (`uint2`) | `.x`：`PackRGBA8(float4(sqrt(BaseColor), 0))`<br>`.y`：`PackR11G11B10F(min(Emissive * CachedPreExposure, MaxHalfFloat))` | `BaseColor = Diffuse + EnvBRDFApproxFullyRough(Spec) + Subsurface`，平方根编码提升暗部精度；`[UE6]` 新增 `MaxHalfFloat` 钳制防 FP16 溢出 |
| **`FPathWorldCacheEntryAndFlags`** (`RWPathWorldCacheEntryIndexAndFlags`) | 32-bit | `[0..29]` `WorldCacheEntryIndex` (30b)<br>`[30]` `bDiffuse` (1b)<br>`[31]` `bSeparateSubsurface` (1b) | 传递首弹射是否漫反射、是否分离次表面累积以及终止的缓存槽索引至 `PathResolveCS` |
| **`FLightSampler`** (NEE 蓄水池) | 160-bit (寄存器态) | `PackedLightCandidateSample`：`[0..15]` `LightIndex` (16b, `0xFFFF` 无效)，`[16..31]` FP16 `Weight`<br>`PackedLightCandidateLighting` (`uint2`)：4×FP16 `Lighting.rgba`<br>`LightIndexRandom` (fp32)，`WeightSum` (fp32) | 单蓄水池流式 WRS 状态，寄存器高度紧凑以降低 RGS 寄存器压力 |

### 2.3 完整 Pass 链、具体算法与数学公式解析

#### 2.3.1 完整直接 + 间接 Pass 执行链

```mermaid
flowchart LR
    Init["InitFrameTemporaries\n(GBuffer/Substrate + LightGrid + SFC RNG)"] --> Direct["FLumenPTDirectLightingCS\n(Inline HWRT + 可选 HZB, WRS NEE)"]
    Direct --> SceneCol1["累加至 RWSceneColor\n(直接光照)"]
    Init --> WCInit["LumenPTWorldCache::InitFrameTemporaries\n(注册 5 组持久化 RDG 缓冲)"]
    WCInit --> InitSample["FLumenPTInitialSamplingRGS\n(RayGen + SER, 最多 MaxBounces=2\n插入/标记 WorldCache 槽位)"]
    InitSample --> WCUpdate["FLumenPTWorldCacheUpdateCS\n(递增 LastUsed, 驱逐 >16, 压缩活跃列表)"]
    WCUpdate --> WCArgs["FLumenPTWorldCacheInitIndirectArgsCS\n(生成 CS 与 DispatchRays 间接参数)"]
    WCArgs --> WCMaterial["FLumenPTWorldCacheSampleMaterialRGS\n(RayGen + SER, 法线探针采样材质)"]
    WCMaterial --> WCLight["FLumenPTWorldCacheLightingCS\n(Inline HWRT: 1次间接弹射 + 1次NEE\n12帧时域均值累积)"]
    WCLight --> Resolve["FLumenPTPathResolveCS (8x8 CS)\n(PathRadiance + Throughput * Cache\nMaxRayIntensity=40 钳制)"]
    Resolve --> SceneCol2["LightAccumulator_AddSplit\n直接写入 RWSceneColor (无降噪器)"]
```

1. **`LumenPT::InitFrameTemporaries`**（`LumenPT.cpp`）：绑定 GBuffer / Substrate、`ForwardLightData`、`LightFunctionAtlas`、`CloudShadow`、`HeightFog` 以及空间填充曲线 RNG 纹理。
2. **直接光照 Pass**（`[UE6]` `FLumenSceneRenderer::RenderPTDirectLighting` / `[UE5.10]` `FDeferredShadingSceneRenderer::RenderLumenPTDirectLighting`）：
   - 执行 **`FLumenPTDirectLightingCS`**（`LumenPTDirectLighting.usf`，Inline HWRT）。每像素先运行流式 WRS 选取 1 盏直接光源；若启用 `r.LumenPT.ScreenTraces=1`，先执行屏幕空间 HZB 追踪（最大距离 `100 cm`、最大步数 `50`、相对深度厚度 `0.005`、回拉偏置 `PullbackBias = 10 cm`、回拉最小距离 `PullbackTMin = 1 cm`），未命中再无缝切换 Inline TLAS 阴影射线，结果直接累加至 `RWSceneColor`。
3. **间接光照 Pass**（`[UE6]` `LumenPT::RenderIndirectLighting` / `[UE5.10]` `FDeferredShadingSceneRenderer::RenderLumenPT`）：
   - **`FLumenPTInitialSamplingRGS`**（`LumenPTInitialSampling.usf`，RayGen + SER）：从主视点几何出发追踪至多 `r.LumenPT.MaxBounces`（默认 `2`）次 BSDF 弹射，每弹射在命中点执行 NEE 直接光与自发光累加；一旦满足缓存终止准则即插入/标记 `LumenPTWorldCache`，并将逐像素 `RWPathRadiance`、`RWPathThroughput`、`RWPathWorldCacheEntryIndexAndFlags` 写回屏幕缓冲。
   - **`LumenPTWorldCache::Update`**（`LumenPTWorldCache.cpp`）：
     1. **`FLumenPTWorldCacheUpdateCS`**：递增 `LastUsed`，清除 `bMarked`，驱逐 `LastUsed > 16`（`WORLD_CACHE_MAX_USED = 16`）的陈旧单元格，将活跃槽位索引压缩写入 `RWWorldCacheCompactedEntryList` 与 `RWWorldCacheCompactedEntryCount`。
     2. **`FLumenPTWorldCacheInitIndirectArgsCS`**：派发两次，分别生成 Compute 与 `DispatchRaysIndirectArgs`。
     3. **`FLumenPTWorldCacheSampleMaterialRGS`**（RayGen + SER）：对每个新分配或待刷新活跃单元格发射短法线探针（$\text{Origin} = P + 5.0\,N$，$\text{Dir} = -N$，$T_{\max} = 10.0$），调用 `HitObjectReorderThread` + `HitObjectInvoke` 评估材质并打包写入 `RWLumenPTWorldCacheMaterial`。
     4. **`FLumenPTWorldCacheLightingCS`**（Inline HWRT）：对每个活跃单元格执行 1 次余弦半球间接弹射（查询上一帧 `LumenPTWorldCache` 或天空盒）+ 1 次世界光网格 WRS 直接光 NEE 阴影射线，叠加自发光后执行 **12 帧时域累积**（`r.LumenPT.WorldCache.MaxFramesAccumulated = 12.0`），并经 `QuantizeFloatColor` 随机量化存储。
   - **`FLumenPTPathResolveCS`**（`LumenPTPathResolve.usf`，`8×8` CS）：合成最终路径辐射度 $L = L_{\text{path}} + \beta_{\text{path}} \cdot L_{\text{cache}} \cdot \text{PreExposure}$，经 `MaxRayIntensity = 40.0` 抑制萤火虫噪点，按 `bDiffuse` 经 `LightAccumulator_AddSplit` 分离漫反射/高光通道直接加回 `RWSceneColor`。

#### 2.3.2 空间哈希寻址、4 步线性探测与 Akenine-Möller 射线锥终止

**Clipmap LOD 与单元格尺寸**（`LumenPTWorldCache.ush:62-74`）：设相机相对平移世界坐标为 $P_{\text{TWS}}$，默认缩放因子 $\text{CellSizeScale} = 20.0$：

$$c = \operatorname{clamp}\!\left(\left\lfloor 0.5\,\log_2\!\left(\|P_{\text{TWS}}\|^2\right) \right\rfloor,\, 8,\, 31\right), \qquad S(c) = \frac{2^c}{\text{CellSizeScale}}$$

哈希槽定位采用 `XXHash32(HashKey) % WorldCacheMaxEntries` 开放寻址，冲突时执行最多 **4 步线性探测**（`WORLD_CACHE_MAX_LINEAR_PROBING_STEPS = 4`），插入使用 `InterlockedCompareExchange` 竞争空槽，命中复用使用 `InterlockedOr` 置位 `WORLD_CACHE_HEADER_MARKED`。

**射线锥足迹终止准则**（Akenine-Möller 2021，验证自 `LumenPTInitialSampling.usf:63-68, 241-258`）：随着路径弹射，累积路径粗糙度单调递增 $\text{PathRoughness} \leftarrow \operatorname{saturate}(\text{PathRoughness} + r_{\text{hit}})$。当 `BounceIndex + 1 >= MaxBounces`，**或者**同时满足命中距离超过单元格对角线长度（$t > S(c)\sqrt{3}$）且射线锥在命中处的足迹宽度大于当前单元格尺寸时，立即终止路径并接入 `LumenPTWorldCache`：

$$\alpha^2 = \min\!\left(\text{PathRoughness}^4,\, 0.9999\right), \qquad F = t \sqrt{\frac{0.5\,\alpha^2}{1 - \alpha^2}} > S(c)$$

#### 2.3.3 BSDF 重要性采样（Bounded VNDF）

`LumenPTMaterialSampling.ush` 设定 `MIN_ROUGHNESS = 0.01`、`MIN_ANISOTROPY = 0.01`，完整覆盖 `DefaultLit`（各向同性/各向异性）、`TwoSidedFoliage` / `Subsurface`（正面漫反射、背面透射漫反射、高光 3 瓣）与 `ClearCoat`（漫反射、底层高光、清漆层高光 $F_0 = 0.04$ 与 `SimpleClearCoatTransmittance` 3 瓣）：
- **波瓣选择**：`SelectLobe2` / `SelectLobe3` 依据各波瓣能量项亮度（`ComputeGGXSpecEnergyTerms` 提供的多散射能量补偿项 `E`、`W` 与 `ComputeEnergyPreservation`）分配采样概率。
- **漫反射采样**：`CosineSampleHemisphereConcentric(E)`，吞吐量权重 $W_{\text{diff}} = \text{DiffuseColor} \cdot W_{\text{lobe}}$。
- **高光采样（Bounded VNDF，`ImportanceSampleVisibleGGX`）**：在切线空间中引入紧致有界遮蔽因子 $k$ 以剔除采样到下半球的无效微法线，显著降低低角度高光方差：

$$s = 1 + \|V_{xy}\|, \qquad k = \frac{s^2 - a^2 s^2}{s^2 + a^2 (N\!\cdot\!V)^2}, \qquad L_L = \sqrt{(N\!\cdot\!L)\bigl((N\!\cdot\!L) - (N\!\cdot\!L)a^2\bigr) + a^2}$$

$$W_{\text{spec}} = F_{\text{Schlick}}(F_0, V\!\cdot\!H) \cdot \frac{(N\!\cdot\!L)\bigl(k\,(N\!\cdot\!V) + L_V\bigr)}{(N\!\cdot\!V)\,L_L + (N\!\cdot\!L)\,L_V} \cdot W_{\text{energy}} \cdot W_{\text{lobe}}$$

#### 2.3.4 流式 WRS NEE、显式无 MIS 设计与 $\sqrt{\text{Lum}}$ 俄罗斯轮盘

- **分层步进候选迭代 + 对数感知目标 PDF**（`LumenPTLightSampler.ush:85-160`）：对 LightGrid 单元内局部光源按分层步长 $\text{Stride} = N_{\text{lights}} / \min(N_{\text{lights}}, 16)$（`r.LumenPT.MaxLocalLightCandidateSamples = 16`）遍历，候选逆概率 $\text{InvProb} = \text{Stride}$；所有方向光以 $\text{InvProb} = 1$ 全量纳入。采用对数感知权重降低被遮挡强光源导致的采样方差（截止阈值 `> 0.0001` 防 FP16 下溢）：

$$\hat{p}_i = \log_2\!\left(\operatorname{Lum}\!\left(L_i \cdot \operatorname{SmoothFalloffMask}(\operatorname{Lum}(L_i), w_{\min})\right) + 1.0\right), \qquad w_i = \hat{p}_i \cdot \text{InvProb}_i$$

- **单随机数可复用流式蓄水池更新**：设当前累积权重和为 $W_{\text{sum}}$，令 $\tau = \frac{W_{\text{sum}}}{W_{\text{sum}} + w_i}$，更新 $W_{\text{sum}} \leftarrow W_{\text{sum}} + w_i$。若 $\xi \ge \tau$ 则接受候选光源并重映射随机数 $\xi \leftarrow (\xi - \tau)/(1 - \tau)$，否则保留原样本并重映射 $\xi \leftarrow \xi / \tau$。若最终阴影射线无遮挡，无偏着色权重为 $W_{\text{NEE}} = W_{\text{sum}} / \hat{p}_{\text{selected}}$。
- **源码核实：显式无 MIS（Multiple Importance Sampling）**：源码审计确认 `LumenPT` **未实现 MIS**——解析光源（点/聚/面/方向光）**严格仅由 NEE 采样**（BSDF 光线永不与解析光源代理相交），而自发光几何体（Emissive Mesh）**严格仅由 BSDF 光线命中时通过 `Payload.GetRadiance()` 累加**。这种策略分工彻底消除了重复计能，代价是在高镜面表面观察大面积自发光几何体或小面积强解析光源时，无法通过平衡启发式互降方差。
- **$\sqrt{\text{Lum}}$ 俄罗斯轮盘**（`LumenPTInitialSampling.usf:347-358`）：

$$p_{\text{cont}} = \operatorname{saturate}\!\left(\sqrt{\operatorname{Luminance}(\text{PathThroughput})}\right)$$

若 $\xi \ge p_{\text{cont}}$ 则终止路径，否则 $\text{PathThroughput} \mathrel{/}= p_{\text{cont}}$。采用平方根而非线性亮度，可有效抑制暗色表面在首弹射阶段即被激进截断所带来的额外噪声。
- **几何法线射线偏置**（`LumenPTLightSampler.ush:10-14`）：$t_{\min} = \max(t_{\min}, b_x)$，$O \leftarrow O + N_g (1 - \operatorname{saturate}(N_g \cdot D))\, b_y$。默认 GBuffer 射线偏置 `(0.5, 0.25)`，光线命中点偏置 `(0.1, 0.05)`。
- **World Cache 12 帧时域累积**（`LumenPTWorldCacheLighting.usf`）：

$$L_n = \operatorname{lerp}\!\left(L_{n-1},\, L_{\text{cur}},\, \frac{1}{N_{\text{acc}}}\right), \qquad N_{\text{acc}} = \min\!\left(N_{\text{acc,prev}} + 1,\, 12\right)$$

#### 2.3.5 显式无降噪器设计与经典 Lumen 对比

- **源码核实：无专用屏幕空间降噪器**：验证自 `[UE5.10]` `Engine/Source/Runtime/Renderer/Private/IndirectLightRendering.cpp:1249, 1342, 2193`，当激活 `LumenPT` 时，`IScreenSpaceDenoiser` 路径为 NOP，且 `FDiffuseIndirectCompositePS` 合成通道被整体跳过。`LumenPT` 将未经时空降噪的 1-spp 直接与间接辐射度直接累加进 `RWSceneColor`，画面时域收敛完全依赖 `LumenPTWorldCache` 的 12 帧累积与下游 TSR（或离线多帧累积）。

| 维度 | 经典 Screen-Probe `Lumen` | `LumenPT`（路径追踪 Lumen） |
| :--- | :--- | :--- |
| **直接光照** | 依赖 Deferred Lighting / MegaLights | 统一内置 `FLumenPTDirectLightingCS`（WRS NEE + Inline HWRT） |
| **间接漫反射采集** | 16×16 Screen Probes + 自适应探针 + 八面体过滤 + 32-bit 短距 AO | 全分辨率 1-spp BSDF 路径追踪（Bounded VNDF + SER） |
| **高光反射** | 独立 `LumenReflections`（按粗糙度分段复用 Screen Probes 或独立追踪） | 与漫反射在同一路径内按波瓣概率统一采样，彻底消除粗糙度拼接边界 |
| **多反弹世界表达** | Surface Cache（Mesh Cards BC7/BC5/BC6H + Radiosity）+ 6 级 Radiance Cache Clipmap | 扁平 1M 空间哈希 `LumenPTWorldCache`（射线锥足迹触发终止 + 12 帧累积） |
| **专用降噪器** | Screen Probe 时空过滤 + Reflections 时空双边降噪 | **无专用降噪器**（直写 `RWSceneColor`，交由 TSR / 离线累积收敛） |
| **硬件门槛** | 支持 SWRT（SDF）与 HWRT | 硬性要求 SM6 + WaveOps + Full HWRT + Inline RT + SER |

### 2.4 与上下游交互、同步边界及 `[UE6]` 核心升级

- **上游依赖与同步边界**：消费 PrePass/BasePass/Nanite 产出的 GBuffer/Substrate、SceneDepth、HZB 以及 LightGrid / `TLAS` / `FarFieldTLAS`。所有 Pass 均编排在 RDG 中，可选通过 `r.LumenPT.AsyncCompute`（默认 `false`）切入异步计算队列；`FLumenPTInitialSamplingRGS` 与 `FLumenPTWorldCacheSampleMaterialRGS` 属于 RayGen 管线，在 Graphics/Compute 队列间通过 RDG UAV Barrier 串行同步 `HashTable` / `Header` / `CompactedEntryList` 与间接参数缓冲。跨帧状态经 `FSceneViewState::LumenPT.WorldCache` 持久化提取为 `TRefCountPtr<FRDGPooledBuffer>`。
- **`[UE6]` 相对 `[UE5.10]` 的三项实质升级**：
  1. **跨厂商 `RayTracingHitObject` 迁移**（`[UE6]` `LumenPTRayTracing.ush:6-98`）：移除 `[UE5.10]` 中 NVIDIA 专属的 `NvReorderThread` / `NvInvokeHitObject` 与 `HitObject.GetClusterID()`，全面切换至平台无关的 `RayTracingHitObject.ush` 接口（`FRayHitObject`、`HitObjectTraceRay`、`HitObjectReorderThread`、`HitObjectInvoke`、`HitObjectGetWorldGeometryNormal`），在保持 SER 线程重排收益的同时支持多 GPU 厂商硬件。
  2. **模块化渲染器解耦**：`FDeferredShadingSceneRenderer::RenderLumenPTDirectLighting` 迁移至 `FLumenSceneRenderer::RenderPTDirectLighting`；`RenderLumenPT` 迁移至独立命名空间函数 `LumenPT::RenderIndirectLighting`。
  3. **FP16 自发光溢出保护**：`PackWorldCacheMaterial` 在 `PackR11G11B10F` 前强制执行 `min(Material.Emissive * LumenPTCachedLightingPreExposure, MaxHalfFloat)`，杜绝极高曝光下世界缓存出现 `NaN`/`Inf` 传播。

---

## 3. UE 6.0 vs UE 5.10 `MegaLights` 深度剖析

**核心源码路径**：
- `[UE6]`/`[UE5.10]` `Engine/Source/Runtime/Renderer/Private/MegaLights/{MegaLights.cpp, MegaLights.h, MegaLightsSampling.cpp, MegaLightsRayTracing.cpp, MegaLightsResolve.cpp, MegaLightsDenoising.cpp, MegaLightsVolume.cpp}`
- `[UE6]`/`[UE5.10]` `Engine/Shaders/Private/MegaLights/{MegaLights.ush, MegaLights.usf, MegaLightsSampling.ush, MegaLightsSampling.usf, MegaLightsLightTargetPDF.ush, MegaLightsRayTracing.usf, MegaLightsHardwareRayTracing.usf, MegaLightsVSMTracing.usf, MegaLightsVisibleLightHash.usf, MegaLightsFilterVisibleLightHash.usf, MegaLightsVisibility.ush, MegaLightsLightPowerDelta.usf, MegaLightsShading.ush, MegaLightsShading.usf, MegaLightsDenoiser.ush, MegaLightsDenoiserTemporal.usf, MegaLightsDenoiserSpatial.usf}`

### 3.1 模块作用与定位

`MegaLights` 是 UE 的**随机直接光照引擎（Stochastic Direct Lighting）**，旨在以近乎恒定的每像素固定射线预算（默认 `2×2` 降采样 × 每降采样像素 4 样本，即等效全分辨率 **1 射线/像素**），支持场景中成百上千盏动态投射软阴影的局部光源（点光、聚光、纹理矩形面光、IES、Light Function）与方向光，并统一覆盖不透明表面（GBuffer / Substrate）、毛发（HairStrands）、前层半透明（FrontLayerTranslucency）以及体积介质（VolumetricFog + 2 级联 TranslucencyVolume）。

### 3.2 核心数据结构与位布局

以下位布局全部核实自 `[UE6]` `MegaLights.ush:175-305` 与 `MegaLightsVisibility.ush:6-72`：

| 数据结构 | 位宽 | 精确位布局（LSB → MSB） | 设计巧思与工程用途 |
| :--- | :---: | :--- | :--- |
| **`FLightSample`** (`PackLightSample`) | 32-bit (`uint`) | `[0..14]` `LocalLightIndex` (15b)<br>`[15]` `bCastVolumetricShadow` (1b)<br>`[16]` `bGuidedAsVisible` (1b)<br>`[17..30]` 无符号截断 FP16 `Weight` (14b)<br>`[31]` `bVisible` (1b) | **极限位压缩**：利用非负 `Weight` 的 FP16 符号位（bit 31）存 `bVisible`，并借用 FP16 尾数最低位（bit 16，`& 0x7FFE`）存 `bGuidedAsVisible`，单 `R32_UINT` 纹理承载完整样本状态 |
| **`FLightSampleRay`** (`PackLightSampleRay`) | 32-bit (`uint`) | `[0..14]` 无符号 FP16 `RayDistance` (15b, 最大 `65504.0f`)<br>`[15]` `bCompleted` (1b)<br>`[16..21]` `UV.x` 量化 `[0..63]` (6b)<br>`[22..27]` `UV.y` 量化 `[0..63]` (6b)<br>`[28]` `bIsFirstPerson` (1b)<br>`[29]` 保留位 (1b)<br>`[30..31]` `RayType` (2b: `0=DEFAULT, 1=HAIR, 2=TWO_SIDED, 3=TRANSMISSION`) | 在 VSM → HZB → HWRT 级联追踪之间原地传递已行进距离 `RayDistance` 与完成位 `bCompleted`，`UV` 编码面光源表面采样点 |
| **`VisibleLightHash`**（每 Tile） | 128-bit (`4×uint`) | `h = XXHash32(LightIndex)`<br>`DWORD0 = h[0..1]`，`DWORD1 = h[2..3]`<br>`Bit0 = h[4..8]`，`Bit1 = h[9..13]` | 双哈希布隆过滤器（2-hash Bloom Filter），零动态内存分配记录上帧可见光源集合，供下帧时域引导 |
| **`HiddenLightHash`**（每 Tile） | 64-bit (`2×uint`) | `h = XXHash32(LightIndex)`<br>`DWORD0 = h[0]`，`DWORD1 = h[1]`<br>`Bit0 = h[2..6]`，`Bit1 = h[7..11]` | 双哈希布隆过滤器，经 5-tap 十字空域膨胀；若同 Tile 内某光源同时命中 `Visible` 与 `Hidden`，即判定为**半影区（Penumbra）** |

### 3.3 完整 Pass 链、具体算法与数学公式解析

#### 3.3.1 端到端四阶段 Pass 链（`MegaLights.cpp`）

1. **`CreateMegaLightsFrameTemporaries`**：执行 `SetupStageOne` 与 **`ComputeLightPowerDelta`**（`MegaLightsLightPowerDelta.usf`），计算每盏光源跨帧能量比 `PrevLightPower / max(LightPower, 0.01)`，用于防止刚变亮的隐藏光源被历史引导错误压低。
2. **异步体积 Pass（可选）**：`DispatchAsyncMegaLightsVolumePasses` 在异步计算队列上统一执行 `VolumetricFog` 与 2 级联 `TranslucencyVolume` 的随机光源采样、追踪与时空滤波。
3. **`GenerateMegaLightsSamples`**：`SetupStageTwo` → `StochasticLighting` Tile 分类（区分 `Simple` / `Single` / `Complex` / `ComplexSpecial` × 普通 / `Rect` / `TexturedRect` 及 `FAST_CLEAR` 边界探测）→ 按 `EMegaLightsInput`（GBuffer、HairStrands、FrontLayerTranslucency）间接派发 **`GenerateLightSamplesCS`** → `GenerateVolumeSamples` → `VirtualShadowMapMarkLightSamples`（反标需要渲染的 VSM 虚拟阴影页）。
4. **`RenderMegaLights`**：
   - **可见性级联追踪（`MegaLightsRayTracing.cpp`）**：`CompactLightSampleTracesCS` → `VirtualShadowMapTraceLightSamplesCS` → `ScreenSpaceRayTraceLightSamplesCS` → `HardwareRayTraceLightSamplesCS`（Inline CS 或 RGS + 可选双趟 `RetraceAHS`、`FarFieldTLAS`、`HAIR_VOXEL_TRACES`、`DISTANT_SCREEN_TRACES`）。
   - **着色与引导更新（`MegaLightsResolve.cpp`）**：`HairTransmittanceCS` → `ShadeLightSamplesCS` → `VisibleLightHashCS` → `FilterVisibleLightHashCS`。
   - **时空降噪（`MegaLightsDenoising.cpp`）**：`ClearTemporalAccumulationCS` → `DenoiserTemporalCS` → `DenoiserSpatialCS`（或可选实验性 `MegaFilters`）。

#### 3.3.2 对数感知目标 PDF、Bloom 过滤器引导、分层 WRS 与波前标量化

- **4-Rooks 降采样**：默认 `2×2` 降采样（`DownsampleMode = 2`），通过 `StochasticLightingUpsample.ush` 的 4-rooks 抖动网格选取代表像素，每降采样像素生成 $M = 4$（支持 1/2/4）个独立光源样本。
- **对数感知目标 PDF $\hat{p}$**（`MegaLightsLightTargetPDF.ush`、`MegaLightsSampling.usf`）：评估无阴影的分离 BRDF 贡献（`GetMegaLightsSplitLighting`，包含漫反射、高光、IES、LightFunction、云影、大气透射率及权重为 `TransmissionSampleWeight = 0.1` 的次表面透射）：

$$L_{\text{pre}} = \text{SplitLighting.LightingLuminance} \cdot \text{PreExposure} \cdot \text{IES}$$

$$\hat{p}(x_i) = \log_2\!\left(L_{\text{pre}} \cdot \operatorname{SmoothFalloffMask}(L_{\text{pre}}, w_{\min}) + 1\right)$$

- **128-bit 可见 + 64-bit 隐藏 Bloom 过滤器时空引导（`GuideByHistory`）**：
  - 使用 `EncodedHistoryScreenCoordTexture` 叠加随机双线性抖动 `(BlueNoiseVec2 - 0.5) * VISIBLE_LIGHT_HASH_TILE_SIZE` 重投影至上一帧 Tile。
  - 查询 128-bit `VisibleLightHashHistory`：若该光源上帧**不可见**，且其能量估计 $\text{PrevWeightEstimate} = \text{Lum} \cdot \text{LightPowerHistoryRatio} \ge w_{\min}$（排除本帧骤亮光源），则按比例压低其采样权重：$\hat{p} \mathrel{*}= w_{\text{hidden}}$（有效历史取 `0.1`，历史未命中取 `0.4`）。
  - **方向光配额上限**：为防止强烈太阳光吞噬全部局部光源样本，将方向光权重钳制在 $\max(W_{\text{sum}}, 0.01) \cdot \frac{f}{1 - f}$（默认 `r.MegaLights.Directional.LightSampleFraction = 0.5`，即比值 `1.0`）。
  - **半影探测与光线合并（Ray Merging）**：查询经 5-tap 十字膨胀的 64-bit `HiddenLightHashHistory`；若光源同属可见与隐藏，则标记处于半影区。当 `r.MegaLights.MergeRays = true` 且连续两样本选中同一非半影/非透射点光源时，将冗余样本合并（置 `Weight = 0, bCompleted = true`）并把权重集中至主光线，大幅削减追踪总量。
- **分层多样本 WRS 与波前标量化**（`InitLightSamplerStratified`，`MegaLightsSampling.ush`）：
  - 为 $M$ 个蓄水池构造分层初始阈值 $\xi_k = (\text{BlueNoiseScalar} + k) / M$（保证单像素内 $M$ 个样本负相关抽样，避免重复选中同一光源）。
  - **波前标量化遍历 LightGrid**：若 `WaveActiveAllTrue(ScalarGridIndex == GridIndex)` 则整波直接走标量快路径；否则循环取 `WaveActiveMin(GridIndex)` 逐格标量化遍历光源列表，避免高发散标量寄存器溢出。流式更新规则与无偏权重同为 $w_i = \hat{p}_i / p_i$、$W_k = W_{\text{sum}} / \hat{p}_k$。

#### 3.3.3 Z-Order 波前压缩与 VSM → HZB → HWRT / SSS 反射线级联

1. **Z-Order 二级波前压缩**（`CompactLightSampleTracesCS`，`MegaLightsRayTracing.usf`）：在 `32×32` 线程块内以 `ZOrder2D` 莫顿曲线排布样本以最大化空间局部性；波前内通过 `WavePrefixCountBits(bTraceValid)` 计算偏移，每 Wave 仅执行 1 次 LDS 原子加 `InterlockedAdd(SharedGroupSum)`，每线程组仅执行 1 次全局原子加 `InterlockedAdd(RWCompactedTraceTexelAllocator[0])`，并生成 `NumTracesDiv128/64/32` 与 `DispatchRaysIndirectArgs`。
2. **三级可见性级联**：
   - **第一级 VSM**（`MegaLightsVSMTracing.usf`）：对启用 VSM 的光源执行 `VirtualShadowMapScreenRayCast` + 单射线 SMRT（`TraceLocalLight` / `TraceDirectional`）。
   - **第二级屏幕空间 HZB**（`MegaLightsRayTracing.usf`）：Quality 1 全分辨率双线性 HZB 追踪（最多 `50` 步、最大 `100 cm`、厚度 `0.005`，无后备时 `0.01`，第一人称几何 `0.2`）。即使未命中，也前推 `FLightSampleRay.RayDistance`，使后续 HWRT 从屏幕追踪终点接续而非从表面原点重测。
   - **第三级 HWRT 与特例通道**（`MegaLightsHardwareRayTracing.usf`）：支持 Inline RT CS 或 RGS（含 Alpha-Masked AHS / 双趟 `RetraceAHS`），偏置配置为 `PullbackBias = 1.0`、`NormalBias = 0.1`、`Bias = 1.0`；可选接续 `FarFieldTLAS`、`HAIR_VOXEL_TRACES` 与超出光追剔除半径的 8 步线性 `DISTANT_SCREEN_TRACES`。对于 **SSS 次表面透射厚度测量**，MegaLights 发射一条**从光源指向表面的反向光线**，直接计算穿透厚度 $\text{Thickness} = \text{Ray.TMax} - \text{HitT}$。

#### 3.3.4 解调着色与时空降噪（DPV FP16 YCoCg + 残差噪声早退）

- **解调着色**（`MegaLightsShading.usf`）：使用 `PackedPixelDataTexture` 执行随机双线性上采样，合并同类样本并执行萤火虫钳制（可见光源 `MaxShadingWeight = 20.0`，隐藏引导光源 `MaxShadingWeightForHiddenLight = 5.0`）。同时统计可见引导样本置信度：

$$\text{ShadingConfidence} = \frac{1}{M} \sum_{k \in \text{GuidedVisible}} \frac{\text{NumMerged}_k}{W_k}$$

最终将漫反射与高光辐照度分别**除以** `GetDenoisingModulateFactors(Material, NoV)` 进行**解调（Demodulation）**，剥离高频反照率与法线纹理细节后再送入降噪器。
- **时域降噪**（`MegaLightsDenoiserTemporal.usf`，双像素向量化 DPV FP16）：
  - 在 LDS 中计算 5×5 去四角（21-tap）YCoCg 邻域均值与标准差（引入 `LIGHTING_EXTRA_EXPOSURE = 16` 提升 FP16 暗部精度）。
  - 使用 Catmull-Rom 或双线性 Gather 重投影历史帧（乘以 `PrevSceneColorPreExposureCorrection`），并基于 `MaxConfidenceFrames = 1 / (0.5 * ShadingConfidence)` 构造软邻域钳制放宽系数 $1 + 3\cdot \operatorname{LinearStep}(4, 2, \text{MaxConfidenceFrames})$。
  - 自适应历史帧上限 $N_{\max} = \min(\operatorname{lerp}(4, 12, \text{Confidence}), \text{MaxConfidenceFrames})$，以 $\alpha = 1 / N_{\text{acc}}$ 混合，同步追踪亮度一阶/二阶矩 $(M_1, M_2)$，并以 `InterleavedGradientNoise` 随机量化输出。
- **空域降噪**（`MegaLightsDenoiserSpatial.usf`）：
  - 由历史矩计算标准差 $\sigma = \sqrt{\max(M_2 - M_1^2, 0)}$；当去遮挡因子 `DisocclusionFactor > 0.01`（前 2 帧）时回退至 5×5 高斯空域矩（漫反射方差缩放 `2.0`，高光 `1.0`）。
  - **残差噪声早退机制（协同 TSR）**：当相对噪声 $\sigma / \max(M_1, 0.1) \le 0.5$（去遮挡时为 `0.2`）且 `HistoryConfidenceSpatialStdDev <= 0.15` 时**直接跳过空域滤波**，有意保留细微高频残差交给下游 TSR 吸收，避免过度模糊与带宽浪费。
  - 未早退像素执行同心圆盘 Hammersley 采样（采样数 $\operatorname{lerp}(4, 8, \text{DisocclusionFactor})$，半径 `8 px`，`2×2` 相干随机种子），结合平面深度、法线/波瓣角与亮度双边权重：

$$w_{\text{depth}} = 2^{-10000\,(\Delta_{\text{plane}} / z)^2}, \qquad w_{\text{normal,diff}} = 1 - \operatorname{sat}(\theta), \qquad w_{\text{normal,spec}} = 1 - \operatorname{sat}\!\left(\frac{\theta}{\theta_{\text{lobe}}}\right), \qquad w_{\text{luma}} = 2^{-|\Delta L| / \max(\sigma, 0.001)}$$

最后按 `Factors.Diffuse` / `Factors.Specular` **重调制（Remodulate）** 并累加至 `RWSceneColor`。

### 3.4 与上下游交互、同步边界及 `[UE6]` 三大核心升级

- **跨队列/线程同步边界**：
  - `MegaLights::VolumeUseAsyncCompute`、`GenerateSamplesUseAsyncCompute`、`ShouldFrontLayerTranslucencyUseAsyncCompute` 允许采样生成、体积追踪与前层半透明光照通过 `ERDGPassFlags::AsyncCompute` 与主图形队列的阴影/几何渲染并行重叠；RDG 自动在 VSM 标记读取、HZB 读取、HWRT 追踪与 `RWSceneColor` 合成点插入跨队列 Fence。
  - 跨帧历史状态（`VisibleLightHashHistory`、`HiddenLightHashHistory`、降噪历史色彩/矩缓冲与上一帧深度）持久化存储于 `FSceneViewState`。
- **`[UE6]` 相对 `[UE5.10]` 的三大实质升级**：
  1. **模块化 SceneExtension 架构**（`[UE6]` `MegaLights.h:139-184`）：将原散布于 `FDeferredShadingSceneRenderer` 的入口封装为 `FMegaLightsSceneExtension` 与 `FMegaLightsSceneRenderer`，配合 `UE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags, ...)`、`FHeightFogSceneExtension`、`FLightGridSceneRenderer` 以及紧凑光源数组 `Scene->LightSceneData.LightSceneInfoCompact`。
  2. **着色器特化常量替代排列宏**（`[UE6]` `MegaLightsSampling.cpp:97` 等）：将 `FReferenceMode`、`FDownsampleFactorX`、`FDownsampleFactorY` 从 `SHADER_PERMUTATION_*` 升级为 `SHADER_SPECIALIZATION_*`（如 `SHADER_SPECIALIZATION_BOOL("REFERENCE_MODE")`），在不牺牲运行时分支零开销的前提下显著缩减着色器排列编译量与 PSO 体积。
  3. **体积各向异性毛发散射（`HAIR_VOLUMETRIC_SCATTERING`）**（`[UE6]` `MegaLights.usf:244-250`）：在 `HairTransmittanceCS` 中全面升级毛发透射管线，启用各向异性体素步进 `InitHairTraversalSettings(true)`、读取 `PageAttributeTexture` 与 `HairAlbedoLUTTexture`（`CountThreshold = 6`），输出 `FPackedHairTransmittanceMask`，并内联执行 `ShadowHairVolumetricCollision` 与 `ComputeHairVolumetricScattering`。

---

## 4. UE 6.0 vs UE 5.10 `Lumen`（经典混合 GI 与反射）深度剖析

**核心源码路径**：
- `[UE6]`/`[UE5.10]` `Engine/Source/Runtime/Renderer/Private/Lumen/{LumenSceneExtension.h, LumenSceneExtension.cpp, LumenSceneRenderer.h, LumenShowFlags.h, LumenDiffuseIndirect.cpp, LumenScreenProbeGather.cpp, LumenRadianceCache.cpp, LumenSurfaceCache.cpp, LumenReflections.cpp, LumenWorldCache.cpp, LumenReSTIRGather.cpp}`
- `[UE6]`/`[UE5.10]` `Engine/Shaders/Private/Lumen/*` 与 `[UE5.10]` `Engine/Shaders/Private/StochasticLighting/StochasticLightingUpsample.ush`

### 4.1 模块作用与定位

经典 `Lumen` 是 UE 面向实时主机与 PC 平台的全动态全局光照与反射解决方案，通过**屏幕空间探针（Screen Probes）+ 世界空间辐射缓存（Radiance Cache）+ 表面缓存（Surface Cache Mesh Cards / UE6 WorldCache）+ 混合光追（HZB → SDF / HWRT）**的多级分层缓存架构，在无预烘焙光照贴图前提下提供全动态多反弹漫反射 GI 与高光反射，并向 `VolumetricFog` 及半透明物体提供 `TranslucencyGIVolume`（2 阶球谐体）。

### 4.2 Screen Probes、结构化重要性采样与 32-bit 位掩码短距 AO/GI

- **均匀网格 + 自适应 Hammersley 探针放置**（`LumenScreenProbe*.usf`）：
  - 基础层按 `16×16` 像素均匀布设探针（`DownsampleFactor = 16`，默认 `8×8` 追踪八面体）。
  - 自适应层（`ScreenProbeAdaptivePlacementMarkCS` + `SpawnCS`）在每个 Tile 内评估 `NumAdaptiveProbes = 8` 个 Hammersley 候选像素：若某像素周边基础探针插值权重和 $\sum w_i < \text{MIN\_PROBE\_INTERPOLATION\_WEIGHT}$（通常位于几何边角、薄壁或深度突变处），即标记并去重生成自适应探针，总预算上限 `AdaptiveProbeAllocationFraction = 0.5`。
- **结构化重要性采样（Structured Importance Sampling）**（`LumenScreenProbeImportanceSampling.usf`）：
  - 结合重投影后的历史探针辐射度（缺失时回退至 Radiance Cache）得到 `LightingPDF`，与 3 阶球谐或八面体 `BRDF PDF` 相乘形成联合 PDF。
  - 在 LDS 内执行并行 $O(N^2)$ 排序，将 PDF 低于 `MinPDFToTrace` 的 **3 条低重要性光线名额回收**，用于将 **1 条最高 PDF 光线细分（Subdivide）为 4 条子光线**（八面体层级 `Level - 1`），在总射线数守恒的前提下把算力精准集中于强入射亮区与窄高光方向。
- **探针空域过滤**（`LumenScreenProbeFiltering.usf`）：将追踪光线按蓝噪声双线性抖动散射至收集八面体（权重 $(\text{GatherRes} / \text{MipSize})^2$），邻域过滤结合平面深度权重与命中点视差角权重（并将邻域命中距离钳制为 `min(NeighborHit, CenterHit)` 以防漏光）：

$$w_{\text{pos}} = 2^{-s\,(\Delta z / z)^2}, \qquad w_{\text{angle}} = 1 - \operatorname{sat}\!\left(\frac{\theta_{\text{hit}}}{\theta_{\max}}\right)$$

- **短距 AO / Bent Normal 与短距 GI（32-bit 可见性位掩码）**（`LumenScreenSpaceBentNormal.usf`）：
  - 支持传统 GTAO 地平线搜索或 **32-bit 扇区可见性位掩码**（`BITMASK_SECTOR_COUNT = 32`）。每切片方向角 $\phi = (\text{Slice} + \xi)\pi / N_{\text{slices}}$，步长按二次分布展开 $\text{StepRadius} = (i + \xi)^2 \cdot \text{MaxFraction} / N_{\text{steps}}^2$，半球余弦归一化项为 `Correction += ProjectedNormalLength * (NormalAngle * SinNormal + CosNormal)`。
  - 开启 `SHORT_RANGE_GI` 时，利用**新遮挡位掩码**的置位比特数直接加权累加 `PrevSceneColorTexture`，以极低开销补足屏幕空间近场色彩溢色：

$$w_{\text{SRGI}} = \frac{\operatorname{countbits}\!\left(\text{StepMask} \ \& \ \sim\text{OccludedMaskForGI}\right)}{32}$$

### 4.3 World-Space Radiance Cache（6 级 Clipmap 与球面视差修正）

- **结构与布局**（`LumenRadianceCache.cpp`、`LumenRadianceCacheInterpolation.ush`）：以相机为中心维护最多 `RADIANCE_PROBE_MAX_CLIPMAPS = 6` 级 3D Clipmap；`3D IndirectionTexture` 打包 16-bit `ProbeIndex` + 3-bit `NumAdaptiveProbes`（`MAX_ADAPTIVE_PROBES = 2`）。
- **光线截断跳转（Ray Skipping）**：Screen Probe 追踪光线仅追踪至跳过距离，超出部分直接查表插值 Radiance Cache，大幅缩减长距光追开销：

$$t_{\text{skip}} = \text{ProbeTMin}(c) + \text{CellSize}(c)\sqrt{3}$$

- **球面视差重投影与立体角雅可比修正**（`SIMPLE_SPHERE_PARALLAX`）：将世界空间光线与以探针为中心、半径 $R = \text{ReprojectionRadiusScale} \cdot \text{ProbeTMin}$ 的假想球求交，得交点 $P_{\text{hit}}$ 与重投影方向 $d' = \operatorname{normalize}(P_{\text{hit}} - P_{\text{probe}})$，并施加精确立体角雅可比修正以保持能量守恒：

$$\text{CorrectionFactor} = \frac{T^2}{R\,(d' \cdot d)}$$

- **图集编码与过滤**：采用等面积八面体映射（`EquiAreaSphericalMapping`），深度打包至 `R16_UINT`（`EncodeProbeDepth`：FP16 距离 + 符号位 `bFrontface` + LSB 位 `bTwoSided`）；时域累积上限 `MaxFramesAccumulated = 4`，空域遮挡过滤采用 3×3 / 5×5 核配合 $\cos^{64}$ 方向权重。

### 4.4 Surface Cache（Mesh Cards）与 Radiosity

- **虚拟页图集布局**（`LumenSurfaceCache.cpp`、`LumenSurfaceCacheSampling.ush`）：物理页尺寸 `128×128`（有效逻辑页 `VIRTUAL_PAGE_SIZE = 127`，留 1 像素边框防双线性渗色；最小卡片分辨率 `MIN_CARD_RESOLUTION = 8`，支持分辨率等级 `3..11`）。通过 RHI UAV Format Aliasing 复用构建 4 张材质图集——`Depth (G16)`、`Albedo (BC7)`、`Normal (BC5)`、`Emissive (BC6H)`——以及 3 张光照图集（`DirectLightingAtlas`、`IndirectLightingAtlas`、`FinalLightingAtlas`）。
- **卡片查表与按需反馈**：将世界命中点投影至卡片局部空间，测试 4 个双线性深度纹素，结合轴向法线权重 `NormalWeight` 与深度容差权重 $1 - \operatorname{sat}\!\left((|d_{\text{hit}} - d_{\text{texel}}| - b) / (0.25\,b)\right)$ 合成表面辐射度；同时根据射线锥宽度 `SampleRadius` 回写反馈请求 `(CardIndex | (DesiredResLevel << 24), PageCoord)` 驱动动态页流送。
- **卡片 Radiosity**（`LumenRadiosity.usf`）：在卡片 Tile 上布设半球探针，追踪 Global SDF 或 HWRT 计算多反弹间接光，随后执行 4-tap 或 13-tap 平面加权（$2^{s\,d_{\text{rel}}^2}$）与双向探针遮挡空域滤波，回写 `IndirectLightingAtlas`。

### 4.5 HWRT、Lumen Reflections、ReSTIR Gather 与 StochasticLighting

- **HWRT 与远场拼接**（`LumenHardwareRayTracingCommon.ush`）：屏幕空间未命中的射线经压缩存入 `CompactedTraceTexelData`，随后选择性执行 Inline Surface Cache 查表（`TraceSurfaceCacheRay`）或全材质 Hit Lighting RGS（`TraceAndCalculateRayTracedLighting`，支持多反弹反射/折射与 `FarFieldTLAS` 经 `ClipAndDitherNearFieldMaxTraceDistance` 抖动衔接）。
- **Lumen Reflections 粗糙度分段复用与 BRDF 重加权**（`LumenReflections.cpp`、`LumenReflectionsCombine.ush`、`LumenReflections.usf`）：
  - 平滑粗糙度偏置：$r' = r\,(3x^2 - 2x^3)$，其中 $x = \operatorname{sat}(r / \text{SmoothBias})$。
  - **独立反射射线 vs Screen Probe 复用混合因子**：

$$\alpha = \operatorname{sat}\!\left((r_{\max} - r) \cdot \text{InvRoughnessFadeLength}\right)$$

    （植被上限 `0.2`，过渡带宽 `RoughnessFadeLength = 0.1`）。仅当 $\alpha > 0$（或清漆层）时才发射独立高光追踪射线；更粗糙像素直接复用 Screen Probe 粗糙高光（至 `MaxRoughnessToEvaluateRoughSpecular = 0.8` 平滑淡出至纯漫反射）。
  - 可选在 $r \in [0.2, 0.35]$、`1000..5000 cm` 区间启用 Radiance Cache 截断缩短高光光线；GGX 采样施加 `0.1` 截断偏置（`E.y *= 1 - 0.1`）消除极掠射噪点；经 5 样本屏幕空间 BRDF 重加权重建（半径 `8 px`）、时域过滤（`MaxFramesAccumulated = 12`，色调映射压缩范围 `10.0`）与 4 样本双边滤波（`DepthWeightScale = 10000`）输出。
- **`LumenReSTIRGather` 与 `StochasticLighting`**：`LumenReSTIRGather.cpp` 提供实验性屏幕空间 ReSTIR GI 路径；`StochasticLighting`（`StochasticLightingUpsample.ush`）作为 Lumen 与 MegaLights 共享底层设施，提供 4-rooks 降采样抖动、重投影坐标编码与随机双线性上采样。

### 4.6 `[UE6]` `LumenWorldCache` 重大重构与核心演进

UE 6.0 对经典 Lumen 实施了四项结构性重构，其中 **`LumenWorldCache`** 是最具前瞻性的核心变革（源码验证自 `[UE6]` `LumenWorldCache.cpp`、`LumenWorldCache.ush`、`LumenWorldCacheSampling.ush`、`LumenWorldCacheUpdate.usf`、`LumenWorldCacheBackprop.usf`）：

#### 4.6.1 1M 稀疏哈希表 + 512K 紧凑数据池解耦架构

相较于 `[UE5.10]`（及 `LumenPTWorldCache`）中 1:1 绑定的数组布局，`[UE6]` `LumenWorldCache` 将**稀疏索引表**与**稠密数据池**彻底解耦，大幅降低显存占用并缩短逐帧更新遍历范围：

| 缓冲资源 | 规模 / 格式 | 精确布局与角色 |
| :--- | :--- | :--- |
| **`RWLumenWorldCacheHashTable`** | 默认 `1,048,576` (1M) × `uint2` | `uint2(HashKey, DataIndex + 1)`；`HashKey` 位布局：`[0..7]` `x mod 256`，`[8..15]` `y mod 256`，`[16..23]` `z mod 256`，`[24..28]` `ClipmapIndex` (5b)，`[29..31]` `FaceIndex` (3b，**从 1 开始编号 `1..6`**，严格保证有效 `HashKey != 0`)；`XXHash32(HashKey) >> LumenWorldCacheHashToIndexShift` + 4 步线性探测 |
| **`RWLumenWorldCacheEntryInfo`** | 默认 `524,288` (512K, `DataEntriesFraction = 0.5`) × `uint2` | `uint2(HashKey, HashTableIndex)`，反向指针支持退碎片搬迁时 $O(1)$ 同步更新哈希表 |
| **`RWLumenWorldCacheEntryState`** | 512K × `uint` | `[0..7]` `NumFramesUnused` (8b)，`[8..15]` `NumFramesAccumulated` (8b) |
| **`RWLumenWorldCacheAccumulation` / `IndirectAccumulation`** | 512K × `uint4` / `uint3` | **定点原子累积缓冲**（`LUMEN_WORLD_CACHE_ACCUMULATION_SCALE = 1000.0`），`.xyz` 存量化预曝光光照和，`.w` 存样本权重和；持久化不整表清零，仅由 `UpdateCS` 原地清零当帧活跃项 |
| **`RWLumenWorldCacheLighting` / `IndirectLighting`** | 512K × `float4` | 存储随机量化后的总出射光照与纯入射间接辐射度（注释明确记录因主机编译器 Bug 采用 `float4` 而非 `float3`） |
| **`RWLumenWorldCacheFreeList` + `Allocator`** | 512K × `uint` + 4×`uint` | `Allocator[0..3]`：`NUM_ALLOCATED`（最高活跃槽 + 1）、`NUM_FREE`、`FREE_END`（高于此阈值的空闲槽弃用，转由尾部 bump 分配）、`NEXT_INDEX` |

#### 4.6.2 每帧 256 项后向退碎片（`LumenWorldCacheDefragCS`）

为防止长期运行后数据池尾部残留稀疏碎片导致 `UpdateCS` 间接派发线程数膨胀，`[UE6]` `LumenWorldCacheUpdate.usf:312-401` 引入无锁渐进式**后向退碎片**：
1. `LumenWorldCacheUpdateCS` 逆序扫描 `[0, NumAllocatedSlots)`，驱逐超时（`NumFramesUnused >= NumFramesToKeepUnusedEntries`）或越界（`|CellOffset| > MaxEntryCellOffset`）条目，利用 `WavePrefixCountBits` + `InterlockedAdd` 批量将空闲槽压入 `FreeList`，并以 `InterlockedMax` 精确统计新水位 `NUM_ALLOCATED`。
2. **`LumenWorldCacheDefragCS`** 每帧仅启动固定预算 **`NumDefragThreads = 256`**（`DefragDataEntriesPerFrame = 256`）个线程，专门扫描尾部窗口 `[NumAllocated - 256, NumAllocated)`：
   - 尾部每个活跃条目按 Wave 批量从 `FreeList` 弹出低位空闲槽 `DstDataIndex`；
   - 严格校验 `DstDataIndex < MinAllocatedPostDefrag`（禁止在退碎片窗口内部互相搬移，彻底杜绝写竞争）；
   - 将 `EntryInfo`、`EntryState`、`Lighting`、`IndirectLighting` 搬移至 `DstDataIndex`，并通过反向指针原子级回写 `RWLumenWorldCacheHashTable[HashTableIndex].y = EncodeWorldCacheDataIndex(DstDataIndex)`，同时缩减 `FREE_END` 与 `NEXT_INDEX`。

#### 4.6.3 父级剪贴图历史继承与 3 反弹路径反向传播

- **父级剪贴图历史继承**（`FindWorldCacheParentEntry`，`LumenWorldCacheUpdate.usf:85-105, 200-214`）：当相机前移、物体首次进入更精细的 Clipmap 层级成为新条目（`NumFramesAccumulated == 0`）时，先将模 256 坐标解包回相对相机原点偏移 `[-128, 127]`，右移 1 位构造父级粗网格键 `((CellCoord >> 1) & 0xFF, ClipmapIndex + 1)` 查询父级条目；若父级已有有效历史，直接继承其光照值与 `HistoryNumFramesAccumulated`，瞬间消除视角推进时的亮度闪烁与冷启动噪点。
- **3 反弹路径反向传播**（`LumenWorldCacheBackprop.usf`，`ContinueProbability = 0.5`，`MaxBounces = 3`，`PathDownsampleFactor = 8`）：
  - 在降采样 8×8 路径网格上追踪最多 3 跳路径顶点，记录每个顶点的 `PathVertexEntry`（DataIndex）、`PathVertexAlbedo`、`PathVertexDirectLighting` 与 `PathVertexContinuationRadiance`。
  - **`LumenWorldCacheBackpropCS`** 逐路径遍历各顶点 $v$：若下一跳顶点 $v+1$ 有效，则读取缓存中下一跳光照 $L_{\text{next}} = \text{LoadWorldCacheLighting}(\text{NextDataIndex}) \cdot \text{PreExposure}$（若缓存尚空则回退为下一跳直接光 `PathVertexDirectLighting[v+1]`），经 `MaxRayIntensity` 钳制后，使用定点 `InterlockedAdd` 反向累加至当前顶点槽位：

$$L_{\text{vertex}} = \text{DirectLighting}_v + \text{Albedo}_v \cdot L_{\text{next}}$$

同时分别写入总光照缓冲（`AccumulateWorldCacheLighting`）与纯入射间接光缓冲（`AccumulateWorldCacheIndirectLighting`），使多反弹能量在极少帧数内跨场景迅速收敛。

#### 4.6.4 其他 `[UE6]` Lumen 演进项

- **模块化插件渲染器**：新增 `FLumenSceneExtension` / `FLumenSceneRenderer` / `FLumenShowFlags`，使用 `FScenePrimitiveData::TDataArraySparse<FPrimitiveGroupIndexArray>` 追踪图元组索引，支持多视口/多 GPU 独立 `FLumenSceneData`。
- **Ambient Lighting Volumes 集成**（`PROJECT_SUPPORTS_AMBIENTLIGHTINGVOLUME_ON_LUMEN`）：在 HWRT、Screen Probes、Radiosity（新增 `LumenRadiosityProbeAmbientLightingVolumeTintCS`）与 WorldCache 全链路注入高光着色与天空漫反射着色控制。
- **3D Substrate 蓝噪声反射采样与 Radiance Cache 清理**：`[UE6]` `LumenReflections.usf` 引入 `GenerateRandom3` 适配 Substrate 多层 BSDF 反射采样；Radiance Cache 移除旧 WebGPU 标量原子变通路径与超采样 Level 2，新增 `min(ProbeTraceAllocator[0], MaxProbesToTrace)` 越界保护。

### 4.7 上下游交互与跨线程/队列同步边界

- **CPU 并行任务与渲染线程同步**：`FLumenSceneRenderer::BeginGatherLights` 利用 `UE::Tasks::FTask` 与 `IVisibilityTaskData` / `UpdateLightFunctionAtlasTask` 并行准备 Surface Cache 直接光列表；`BeginUpdateSurfaceCacheTasks` 在 RDG 构图期异步准备待更新卡片页。
- **GPU AsyncCompute 重叠**：`FLumenSceneRenderer::DispatchAsyncIndirectLightingWork` 支持将 `RenderFinalGather`、`ComputeTranslucencyGIVolume`、`RenderReflections`、`RenderSurfaceCacheDirectLighting` 等重算力 Pass 通过 `ERDGPassFlags::AsyncCompute` 调度至异步计算队列，与主队列阴影贴图或后续不透明绘制并行执行；`FinishGatheringSurfaceCacheFeedback` 在帧尾回读反馈缓冲以异步驱动下一帧卡片分配。

---

## 5. 大气、体积雾云、毛发与单层水体（`[UE5.10]` 基线）

### 5.1 `SkyAtmosphere`（基于物理的天空大气与航空透视）

**核心源码**：`SkyAtmosphereRendering.cpp`、`SkyAtmosphereCommon.ush`、`SkyAtmosphere.usf`。

- **(a) 模块定位**：在千米坐标系（`CM_TO_SKY_UNIT = 1e-5`）下模拟行星大气的瑞利散射（Rayleigh，$\sigma_s^{\text{Ray}} e^{h_{\text{scale}} h}$）、米氏散射（Mie，$\sigma_{s,a,t}^{\text{Mie}} e^{h_{\text{scale}} h}$，采用 Henyey-Greenstein 相位函数）与双层帐篷分布臭氧吸收（Ozone），向天空盒、体积云、体积雾及所有不透明/半透明物体提供实时太阳透射率、天空辐照度与航空透视。
- **(b) 核心 LUT 数据结构与非线性参数化**：
  1. **Transmittance LUT**（`RenderTransmittanceLutCS`）：采用 Bruneton 参数化，设行星半径 $R_b$、大气顶半径 $R_t$、海拔半径 $r$、天顶角余弦 $\mu$，定义 $H = \sqrt{R_t^2 - R_b^2}$、$\rho = \sqrt{r^2 - R_b^2}$，纹理坐标 $x_\mu = (d - d_{\min}) / (d_{\max} - d_{\min})$、$x_r = \rho / H$。**采用平方根编码**存储 $\sqrt{e^{-\tau}}$（`EncodeTransmittance`），在 8-bit / 低精度格式下大幅保留地平线低透射率精度。
  2. **Multi-Scattering LUT**（`RenderMultiScatteredLuminanceLutCS`）：以 $(r, \mu_s)$ 索引，积分均匀球面采样（`UniformSphereSamplesBuffer` 或 2 样本快速模式）。
  3. **SkyView LUT**（`RenderSkyViewLutCS`）：围绕地平线角 $\theta_h = \pi - \arccos(\sqrt{h^2 - R_b^2}/h)$ 施加平方根非线性映射，将大部分纹素集中分配在地平线附近剧烈变化带。
  4. **Aerial Perspective Camera Volume**（`RenderCameraAerialPerspectiveVolumeCS`）：3D Froxel LUT（默认每切片 `AP_KM_PER_SLICE = 4.0 km`），采用**平方深度分布** $w_{\text{nonlin}} = \sqrt{w_{\text{lin}}}$，在近距切片 $\sqrt{0.5}$ 内施加线性淡入防止近场跳变。
- **(c) 几何级数多散射数学公式**：对单位各向同性散射转移因子 $f_{\text{ms}}$（`MultiScatAs1`）与二阶散射辐射度 $L_{\text{2nd}}$（`InScatteredLuminance`），利用无穷几何级数解析求和无限阶多散射贡献（当 `MULTI_SCATTERING_POWER_SERIE == 0` 时退化为 5 项幂级数展开）：

$$\psi_{\text{ms}} = L_{\text{2nd}} \cdot \left(1 + f_{\text{ms}} + f_{\text{ms}}^2 + \cdots\right) \cdot \text{MultiScatteringFactor} = \frac{L_{\text{2nd}}}{1 - f_{\text{ms}}} \cdot \text{MultiScatteringFactor}$$

- **(d) 上下游交互与同步**：位于帧前期（BasePass 之后或与阴影并行），LUT 极小可在数微秒内更新完毕，通过 View Uniform Buffer 暴露给 `MegaLights`、`Lumen`、`VolumetricFog`、`VolumetricCloud` 及所有正向/延迟着色 Pass 只读采样。

---

### 5.2 `VolumetricFog` 与 `VolumetricCloud`

**核心源码**：`VolumetricFog.cpp`、`VolumetricFog.usf`、`VolumetricCloud.usf`、`VolumetricCloudCommon.ush`、`ParticipatingMediaCommon.ush`。

#### 5.2.1 `VolumetricFog`（视锥体素体积雾）

- **(a) 模块定位**：在相机视锥内构建指数深度切片 3D Froxel 网格（`ComputeDepthFromZSlice`），支持局部体积雾材质注入、所有动态光源阴影散射、MegaLightsVolume 与 Lumen 间接光散射，并向不透明延迟合成与半透明正向着色提供统一的前向散射与透射率查询。
- **(b) 核心数据结构**：指数 Z 切片 3D 纹理组——`VBufferA`（反照率+消光）、`VBufferB`（自发光+相位）、`LightScattering`（历史与当帧双缓冲）、`IntegratedLightScattering`（最终解析积分结果）以及保守深度剔除缓冲 `PrevConservativeDepthTexture`。
- **(c) 算法与数学公式**：
  - **Halton(2,3,5) 3D 抖动**（`VolumetricFog.cpp:281`）：使用 `FVector3f(Halton(FrameNumber & 1023, 2), Halton(FrameNumber & 1023, 3), Halton(FrameNumber & 1023, 5))` 叠加 `FrameJitterOffsets[16]` / `Rand4DPCG32` 对体素采样位置去锯齿。
  - **时域重投影与光照求值（`LightScatteringCS`）**：使用无抖动体素中心通过 `UnjitteredPrevTranslatedWorldToClip` 重投影至上一帧，并参照 `PrevConservativeDepthTexture` 修正 UV 防前景穿帮；历史未命中时自动触发 `HistoryMissSuperSampleCount` 超采样。光照端综合求值方向光/局部光/VSM/RT/云影、`MegaLightsVolume`，以及 Lumen `TranslucencyGISH`（2 阶球谐与旋转 HG 区域谐波 `RotatedHGZonalHarmonic` 点积）。
  - **Frostbite 能量守恒解析 Beer-Lambert 积分（`FinalIntegrationCS`）**：沿深度切片前向步进，对每段厚度 $\Delta s$、消光系数 $\sigma_t$、内散射 $L_{\text{scat}}$ 执行精确解析积分，彻底消除离散欧拉步进的能量不守恒问题：

$$T_i = e^{-\sigma_t \Delta s}, \qquad S_{\text{int}} = \text{Fade} \cdot \frac{L_{\text{scat}}(1 - T_i)}{\max(\sigma_t, 10^{-5})}$$

$$L_{\text{acc}} \mathrel{+}= S_{\text{int}}\,T_{\text{acc}}, \qquad T_{\text{acc}} \mathrel{*}= \operatorname{lerp}(1,\, T_i,\, \text{Fade})$$

#### 5.2.2 `VolumetricCloud`（物理球壳体积云）

- **(a) 模块定位**：在行星球壳区间 `[BottomRadiusKm, TopRadiusKm]` 内执行全动态光线步进（Ray-Marching），支持保守密度空空间跳过（Empty-Space Skipping）与可选最小/最大深度双色分离积分（`CLOUD_MIN_AND_MAX_DEPTH`）以正确处理半透明与前景穿插。
- **(b) 核心数据结构**：云影贴图 `CloudShadowMap`（编码前端距离 $d_{\text{front}}$、平均消光 $\bar{\sigma}_t$ 与最大光学厚度 $\tau_{\max}$）、降采样追踪缓冲与时域重建历史缓冲。
- **(c) 算法与数学公式**：
  - **双瓣 Henyey-Greenstein 相位函数**（`SamplePhaseFunction`）：组合前向银边锐峰 $g_1$ 与后向柔和散射 $g_2$：

$$P_{\text{HG}}(g, \mu) = \frac{1 - g^2}{4\pi\,(1 + g^2 + 2g\mu)^{3/2}}, \qquad P(\cos\theta) = (1 - w)\,P_{\text{HG}}(g_1, -\cos\theta) + w\,P_{\text{HG}}(g_2, -\cos\theta)$$

  - **Wrenninge 多散射倍频近似（`MSCOUNT = 1 + OCTAVE_COUNT`）**：模拟云内高阶多散射导致的提亮与各向同性化。源码核实 `SetupParticipatingMediaContext` 对每个倍频 $m$ 逐次衰减散射、消光与相位各向异性因子（注意代码中执行了平方累乘 `MsSFactor *= MsSFactor`、`MsEFactor *= MsEFactor`、`MsPhaseFactor *= MsPhaseFactor`，并将相位函数向各向同性 $1/(4\pi)$ 线性插值）。
  - **云影与每步能量守恒积分**（`VolumetricCloud.usf:1360-1441`）：阴影透射率来自 Beer-Lambert 云影图 $e^{-\min(\tau_{\max}, \bar{\sigma}_t \max(0, d - d_{\text{front}}))}$ 或按 $x^2$ 分布步进的二次阴影追踪；每步按倍频 $m$ 累加 Frostbite 能量守恒增量，而视线总透射率仅由基频 $T_0$ 衰减：

$$T_m = e^{-\max(\sigma_{t,m}, 10^{-6})\,\Delta s}, \qquad \Delta L_m = T_{\text{view}} \cdot \frac{S_m (1 - T_m)}{\max(\sigma_{t,m}, 10^{-6})}, \qquad T_{\text{view}} \leftarrow T_{\text{view}} \cdot T_0$$

- **(d) 上下游交互与同步**：`CloudShadowMap` 须早于直接光照与 `VolumetricFog` 生成并作为全局阴影输入；`VolumetricFog` 依赖 `MegaLightsVolume` 与 Lumen `TranslucencyGIVolume`（可借异步计算提前准备），其最终 `IntegratedLightScattering` 在主场景延迟光照与半透明 Pass 消费；`VolumetricCloud` 在不透明场景深度稳定后渲染并叠加大气航空透视，最终合成至 `SceneColor`。

---

### 5.3 `HairStrands`（发丝级毛发渲染与双散射）

**核心源码**：`HairBsdf.ush`、`HairStrandsDeepTransmittanceDualScattering.ush`、`HairStrandsDeepShadowCommon.ush`、`HairStrandsVoxelPageTraversal.ush`。

- **(a) 模块定位**：面向写实角色与生物的亚像素级发丝渲染系统，通过解耦可见性缓冲（Visibility Buffer）与发丝着色，实现高密度发丝的次像素抗锯齿、深层自阴影与物理纤维散射。
- **(b) 核心可见性与阴影数据结构**：
  1. **4 层深度不透明度贴图（4-Layer Deep Opacity Map, DOM）**（`ComputeHairCount`）：以分段线性深度层存储发丝数量，支持 2×2 / 5×5 PCF 与 16-tap PCSS 软阴影查询。
  2. **稀疏分页 3D 虚拟体素（Sparse Paged 3D Virtual Voxels）**（`ComputeHairCountVirtualVoxel`）：通过 `PageIndex` 间接表映射到物理体素页池，支持带蓝噪声抖动与射线锥 Mipmap 选择的体素追踪，同时服务于局部光阴影与 `MegaLights` / `Lumen` 光追。
- **(c) Marschner 纤维 BSDF 与 Dual Scattering 数学公式**：
  - **Marschner 纤维方程**（`HairShading`）：纤维折射率 $n = 1.55$，修正横向折射率 $n' = 1.19/\cos\theta_d + 0.36\cos\theta_d$；毛鳞片倾角 $s = 0.035$，对应三波瓣纵向偏移 $\alpha_R = -2s$、$\alpha_{TT} = s$、$\alpha_{TRT} = 4s$；纵向方差 $B = \{r^2,\, r^2/2,\, 2r^2\}$（叠加面积光源展宽项），纵向高斯分布 $M_p = \text{Hair\_g}(B_p, \sin\theta_l + \sin\theta_v - \alpha_p)$：
    - **R（表面直接反射）**：$N_R = 0.25\cos(\phi/2)$，$F_R = F\!\left(\sqrt{0.5 + 0.5\,V\!\cdot\!L}\right)$；
    - **TT（单次穿透透射）**：$h = \cos(\phi/2)\bigl(1 + (1/n')(0.6 - 0.8\cos\phi)\bigr)$，$F_{TT} = (1 - f)^2$，$N_{TT} = e^{-3.65\cos\phi - 3.98}$，叠加纤维内吸收 $T_{TT}$；
    - **TRT（内反射出射）**：$f = F(0.5\cos\theta_d)$，$F_{TRT} = (1 - f)^2 f$，$T_{TRT} = C^{0.8/\cos\theta_d}$，$N_{TRT} = e^{17\cos\phi - 16.78}$。
  - **双散射（Dual Scattering）多散射近似**（`ComputeDualScatteringTerms`，核实自 `HairStrandsDeepTransmittanceDualScattering.ush:27-123`）：从 3D LUT 采样前向/后向平均散射 $(a_f, a_b) \le 0.99$，固定密度因子 $d_f = d_b = 0.7$，粗糙度钳制于 `[0.18, 0.6]`，发丝穿透计数扣减自身 $N = \max(0, \text{HairCount} - 1)$：

$$A_b = \frac{a_b\,a_f^2}{1 - a_f^2} + \frac{a_b^3\,a_f^2}{(1 - a_f^2)^3}, \qquad T_f = a_f^N, \qquad S_f = \frac{G\!\left(\beta_f^2 \max(1, N),\, \theta_h\right)}{\pi}$$

$$S_b = \frac{G\!\left(\sigma_f^2 + \sigma_b^2,\, \theta_h - \delta_b\right)}{\pi}, \qquad G_{\text{global}} = \operatorname{lerp}(1,\, T_f S_f d_f,\, \operatorname{sat}(N)), \qquad L_{\text{local}} = 2\,A_b\,S_b\,d_b$$

最终在 `ShadingModels.ush` 中按 `GlobalScattering * (Fs + LocalScattering) * OpaqueVisibility + KajiyaKayDiffuse` 合成。
- **(d) 上下游交互与同步**：发丝光栅化与稀疏虚拟体素体素化在 BasePass 阶段完成，为 `MegaLights`（`EMegaLightsInput::HairStrands` 与 `[UE6]` `HAIR_VOLUMETRIC_SCATTERING`）和常规延迟光源提供独立样本输入，发丝着色结果经 MSAA 深度解析合成进 `SceneColor`。

---

### 5.4 `SingleLayerWater`（单层物理水体）

**核心源码**：`SingleLayerWaterShading.ush`。

- **(a) 模块定位**：在单趟不透明式水体 Pass 中实现兼具水下折射、体积吸收、单次体积散射与物理镜面反射的高效水体渲染，同时保留正确的深度写入供后续后处理（景深、运动模糊、TSR）使用。
- **(b) 核心数据结构**：水体渲染前拷贝的不含水体背景深度与颜色快照 `SceneDepthWithoutSingleLayerWaterTexture`、`SceneColorWithoutSingleLayerWaterTexture`，以及可选的 `RefractionMaskTexture`。
- **(c) 算法与数学公式**（核实自 `SingleLayerWaterShading.ush:46-247`）：
  1. **双边深度采样与 Snell 折射**：依据水体 F0 反算折射率 `IorWater = DielectricF0ToIor(DielectricSpecularToF0(Specular))`，计算折射屏幕 UV 偏移，并按岸边水深衰减系数 $\operatorname{sat}((d_{\text{behind}} - d_{\text{water}}) / 30.0)$ 收缩偏移防岸线撕裂；随后对折射后 UV 再次执行双边深度权重采样，若 4 个 Gather 权重全为 0（折射落入水上前景物体）则安全回退至未折射 `ViewportUV`。
  2. **Beer-Lambert 透射与 Schlick 相位单散射积分**：设水体总消光系数 $\sigma_t = \sigma_s + \sigma_a$，水下视线路径长 $d_{\text{water}}$，水底至水面垂直近似光程 $\Delta z$，视线透射率 $T = e^{-\sigma_t d_{\text{water}}}$，光源至水底透射率 $T_{\text{light}} = e^{-\sigma_t \Delta z}$；沿折射光线 `WaterRefract` 使用 Schlick 相位函数（$k = 1.55g - 0.55g^3$）计算入射散射光 $L_{\text{in}}$，解析单散射与水底合成公式为：

$$L_{\text{scat}} = L_{\text{in}} \cdot \operatorname{sat}\!\left(\frac{\sigma_s (1 - T)}{\max(\sigma_t, 10^{-5})}\right)(1 - \text{EnvBRDF}), \qquad L_{\text{out}} = L_{\text{scat}} + T \cdot T_{\text{light}} \cdot L_{\text{behind}} \cdot \text{ColorScale}$$

- **(d) 上下游交互与同步**：位于主不透明光照完成之后、常规半透明之前；通过 RDG 拷贝同步点冻结水底 `SceneColor`/`SceneDepth`，并可直接消费 Lumen 反射或独立水体反射作为表层 `EnvBRDF` 镜面项。

---

## 6. 后处理管线深度剖析（`[UE5.10]` 基线）

### 6.1 `TSR`（Temporal Super Resolution，时域超分辨率）

**核心源码**：`TemporalSuperResolution.cpp`、`SceneVisibility.cpp:5393-5410`、`Engine/Shaders/Private/TemporalSuperResolution/{TSRCommon.ush, TSRKernels.ush, TSRMeasureFlickeringLuma.usf, TSRDetectThinGeometry.usf, TSRShadingAnalysis.ush, TSRRejectShading.usf, TSRSpatialAntiAliasing.ush, TSRUpdateHistory.usf}`。

#### (a) 模块作用与定位
TSR 是 UE 5/6 默认的一体化时域抗锯齿与超分辨率重建引擎，承担三大核心职责：（1）从低原生分辨率（如 50%–75% Screen Percentage）稳定重建至目标输出分辨率；（2）吸收 `MegaLights`、`Lumen` 与 `LumenPT` 刻意留存的亚像素高频随机噪声；（3）在剧烈运动、去遮挡与亚像素细几何（如电网、枝叶）场景下平衡鬼影（Ghosting）与闪烁（Flickering/Moiré）。

#### (b) 核心数据结构、色彩空间与 Halton 抖动/Mip 偏置
- **亚像素 Halton 抖动与自动纹理 Mip 偏置**（`SceneVisibility.cpp:5393-5410`）：在帧可见性阶段对投影矩阵施加均匀分布在 $[-0.5, 0.5]$ 的 Halton(2, 3) 亚像素偏移，同时自动负偏置材质纹理采样 Mip 以避免降分辨率渲染造成贴图糊化：

$$\Delta x = \operatorname{Halton}(i + 1,\, 2) - 0.5, \qquad \Delta y = \operatorname{Halton}(i + 1,\, 3) - 0.5$$

$$\text{MipBias} = \operatorname{clamp}\!\left(\max\!\left(-\max\!\left(-\log_2(f_{\text{res}}),\, 0\right) + \text{Offset},\, \text{MipBias}_{\min}\right),\, -4.0,\, 4.0\right)$$

随后按 `CVarAutomaticViewMipBiasQuantization` 在 $[-4, 4]$（跨度 `8.0`）上向上取整量化，避免每帧动态分辨率微调引发大量独立 SamplerState 对象创建。
- **双感知测量色彩空间**：
  - **Guide Color Space（GCS）**（`LinearToGCS`）：$g(x) = \frac{x}{x + 0.17}$，压缩 HDR 高光动态范围以公平度量邻域差异；
  - **Shading Measurement Color Space（SMCS）**（`GCSToSMCS`）：$s(g) = g^2$，进一步线性化中暗调噪声方差估计。
- **DPV FP16 寄存器布局**（`TSRUpdateHistory.usf:248-265`）：`tsr_half4x2` / `tsr_half3x2` 通过 `Map8x8Tile2x2LaneDPV` 在单个 SIMD Lane 上打包处理 2 个垂直间距 4 px 的像素，充分压榨现代 GPU Packed FP16 吞吐量。

#### (c) 11 阶段完整 Pass 链与核心数学原理

```mermaid
flowchart LR
    P1["1. MeasureFlickeringLuma\n(GCS/SMCS 摩尔纹追踪)"] --> P2["2. MeasureThinGeometryCoverage\n(细几何覆盖度量)"]
    P2 --> P3["3. ClearPrevTextures\n(首帧/切镜清零)"]
    P3 --> P4["4. DilateVelocity\n(构建 Reprojection Field\n+ Boundary + Jacobian)"]
    P4 --> P5["5. DecimateHistory\n(降采样历史引导)"]
    P5 --> P6["6. DetectThinGeometry\n(3x3 横/竖/斜细边与孔洞权重)"]
    P6 --> P7["7. WeightRelaxation\n(权重松弛平滑)"]
    P7 --> P8["8. RejectShading\n(双帧拒绝 + History Resurrection\n+ 视差去遮挡位掩码)"]
    P8 --> P9["9. SpatialAntiAliasing\n(去遮挡/拒绝像素边缘 TV 抗锯齿)"]
    P9 --> P10["10. UpdateHistory\n(Stubbe 5-tap Catmull-Rom\n+ 四次多项式输入核, DPV FP16)"]
    P10 --> P11["11. ResolveHistory\n(随机量化 + Wave 蝶形 Mip1/2/3)"]
```

1. **闪烁与摩尔纹检测（`ComputeMoireError`）**：在 GCS/SMCS 空间持久化追踪 `PrevFlickeringHistory`、梯度、总变差（Total Variation）及变差计数（上限 `20`），识别周期性子像素高频闪烁并抑制误拒绝。
2. **历史拒绝与历史复活（`TSRRejectShading.usf`）**：同时比对上一帧历史与更早保存的**复活快照帧（History Resurrection）**——当某背景区域被运动物体短暂遮挡后重新露出时，若复活快照帧的 3×3 邻域匹配度优于上一帧，则直接“复活”旧历史，大幅消除去遮挡拖影与瞬时锯齿，同时生成视差去遮挡位掩码。
3. **细几何检测与空域 AA**：`DetectThinGeometry` 在 3×3 邻域内提取水平、垂直与对角细边/孔洞权重，在 `UpdateHistory` 中经 `DisableHistoryClamp` 适当放宽历史钳制以防止细线闪烁断连；对被拒绝或去遮挡像素，`TSRSpatialAntiAliasing` 先计算边缘方向总变差与双线性边长偏移完成单帧空域抗锯齿。
4. **历史重投影与四次多项式重构核（`TSRKernels.ush:440-448`、`TSRUpdateHistory.usf`）**：
   - 历史颜色采样采用 **Stubbe 5-tap 双三次 Catmull-Rom**（`GetBicubic2DCatmullRomSamples_Stubbe`）消除传统 9-tap/16-tap 带宽瓶颈，同时结合速度场构建的 **Reprojection Field 雅可比修正**（`ReprojectionUpscaleCorrection`）补偿拉伸/旋转形变。
   - 输入帧采用自适应 5 样本核（`CONFIG_SAMPLES_PLUS_MOVE_FAR`），结合 HDR 权重 `HdrWeight4` 与核函数 `ComputeSampleWeigth`（四次多项式近似 Lanczos 主瓣，无三角函数指令）：

$$x^2 = \operatorname{sat}\!\left(u^2\,\|\Delta p\|^2\right), \qquad W(x) = \operatorname{sat}\!\left(0.9\,x^4 - 1.9\,x^2 + 1.0 + w_{\min}\right)$$

   - 运动锐度有效上限由 $1 - \text{Amp}\cdot \operatorname{sat}(\text{Vel}\cdot \text{InvSpeed})$ 约束，并以高对比度稳定性因子 $|L_{\text{in}} - L_{\text{prev}}| / \max(L_{\text{in}}, L_{\text{prev}})$ 兜底；末尾经 `QuantizeForFloatRenderTarget` 随机量化消除色带，并通过 Wave 蝶形广播（`WaveBroadcast`）零 LDS 同步开销生成历史 Mip1/2/3。

#### (d) 上下游交互与同步
TSR 承接所有光照、体积与半透明 Pass 结束后的全量 HDR `SceneColor`、全分辨率 `SceneDepth` 与 `Velocity`，其输出的高分辨率稳定 HDR 缓冲驱动后续全部屏幕后处理（曝光、泛光、色调映射）；历史缓冲与复活快照跨帧保存于 `FSceneViewState::PrevFrameViewInfo`。

---

### 6.2 自动曝光（64-bin 混合线性/指数 Eye Adaptation）与 32 层双边网格局部曝光

**核心源码**：`PostProcessHistogram.usf`、`PostProcessHistogramCommon.ush`、`PostProcessEyeAdaptation.usf`、`PostProcessLocalExposure.cpp`。

- **(a) 定位**：动态将物理高动态范围场景亮度映射至中间灰锚点（`0.18`），并可选通过局部曝光在保留微对比度的前提下压缩极端大光比（如室内望向室外强阳光）。
- **(b) 核心数据结构**：
  - **64-bin $\log_2$ 亮度直方图**（`HISTOGRAM_SIZE = 64`）：连续位置 $\text{Pos} = \log_2(L)\cdot \text{Scale} + \text{Bias}$，跨越相邻两个离散桶按线性比例拆分权重（同时支持 `EyeAdaptation_BlackHistogramBucketInfluence` 抑制纯黑桶权重）。
  - **32 层 3D 双边网格（Local Exposure Bilateral Grid）**（`BILATERAL_GRID_DEPTH = 32`）：以 `(ScreenX, ScreenY, LogLuminance)` 三维网格累加亮度均值与权重，实现保边局部亮度分解。
- **(c) 核心数学公式**：
  - 直方图裁剪 `ExposureLowPercent` 以下暗部异常值与 `ExposureHighPercent` 以上极亮离群值求加权平均亮度 `AvgLum`，目标曝光 `Target = Clamp(AvgLum) / 0.18` 并叠加 `EV100` 补偿曲线 LUT。
  - **混合线性/指数曝光适应**（`ComputeEyeAdaptation`，在 $\log_2$ 曝光空间计算，区分变亮/变暗独立速度 $v$ 与倍率 $M$）：设 $\Delta = \log_2 E_{\text{target}} - \log_2 E_{t-1}$，当 $|\Delta| > \text{StartDistance}$ 时采用恒速线性步进 $\log_2 E_{t-1} + \operatorname{sign}(\Delta)\,\Delta t \cdot v$（防止大幅亮度突变时前期变化过猛）；进入阈值内后切入指数平滑收敛：

$$\log_2 E_t = \log_2 E_{t-1} + \left(\log_2 E_{\text{target}} - \log_2 E_{t-1}\right)\left(1 - 2^{-\Delta t \cdot v}\right) M$$

  - **局部曝光分解**：从双边网格三线性查询平滑基频亮度 `BaseLogLum`，分离高频细节 `DetailLogLum = LogLum - BaseLogLum`，分别对高光/阴影基频增益施加压缩后与未压缩细节重组。
- **(d) 上下游交互**：直方图统计与曝光计算的结果存储在持久化 `RWEyeAdaptationBuffer`（`StructuredBuffer<float4>`），既供当帧 Bloom / Tonemapper 使用，也在下一帧回馈为 `View.PreExposure` 缩放全部光照、Lumen 与 MegaLights 缓冲精度。

---

### 6.3 Bloom（6 级 Gaussian 金字塔与 FFT 物理卷积）

**核心源码**：`PostProcessBloomSetup.cpp`、`PostProcessBloom.usf`、`PostProcessFFTBloom.cpp`。

- **(a) 定位**：模拟相机光学镜头散射与眩光，提供面向性能的可分离高斯金字塔路径与面向影视写实的物理 PSF（点扩散函数）FFT 频域卷积路径。
- **(b) 核心数据结构**：Gaussian 路径维护 6 级 `SceneDownsampleChain` 降采样纹理金字塔（`Bloom1..Bloom6`）；FFT 路径维护频域缓存核纹理（`r.Bloom.CacheKernel = 1`）、核能量中心坐标缓冲 `KernelCenterCoordBuffer` 与离散度调查缓冲 `SurveyOutput`。
- **(c) 核心算法与数学公式**：
  - **软阈值提取（`BloomSetupCS/PS`）**：兼容局部曝光感知，采用斜率 `0.5` 的线性软膝提取超阈值能量：

$$\text{BloomAmount} = \operatorname{sat}\!\left(\left(\text{Lum} \cdot \text{ExposureScale} - \text{BloomThreshold}\right) \cdot 0.5\right)$$

  - **6 级可分离 Gaussian 金字塔**（`AddGaussianBloomPasses`）：沿 `SceneDownsampleChain` 逐级降采样构建 `Bloom1..Bloom6`，每级执行水平/垂直可分离高斯模糊（`BloomX` / `BloomY`）并自底向上加权合成，支持十字星芒/变形宽银幕中心权重 `r.GaussianBloom.Cross`。
  - **物理 FFT Bloom**（`PostProcessFFTBloom.cpp`）：基于 `GPUFastFourierTransform` 对物理光晕核执行频域预变换并缓存，配合 `FBloomFindKernelCenterCS` / `FBloomSurveyMaxScatterDispersionCS` / `FBloomSurveyKernelCenterEnergyCS` 校准能量中心后，在频域完成全屏大半径精确卷积。
- **(d) 上下游交互与同步**：输入来自 TSR 输出的稳定 HDR 场景颜色、当帧 `EyeAdaptationBuffer` 及局部曝光双边网格；FFT 路径默认通过 `r.Bloom.AsyncCompute = 1` 卸载至异步计算队列，与主图形管线的直方图或 3D LUT 烘焙并行重叠，最终于 `TonemapPS` 汇合相加。

---

### 6.4 色调映射（Filmic / ACES 1.3 / ACES 2.0，源码核实无 AgX）

**核心源码**：`TonemapCommon.ush`、`PostProcessCombineLUTsInner.usf`、`ACES/ACES_v1.3.ush`、`ACES/ACESOutputTransform.ush`、`ACES/ACESTonescale.ush`。

- **(a) 定位**：通过预烘焙 3D Color Grading + Tonemap LUT（`CombineLUTs`）与最终全屏 `TonemapPS`（叠加 Bloom、暗角、色差、基于 Halton 抖动的胶片颗粒 `FilmGrain`），将线性场景参考 HDR 渲染结果映射至 SDR/HDR 显示器目标色域与光电传递函数（EOTF）。
- **(b) 核实支持的三大色调映射曲线与数学原理**：
  1. **UE 默认 Filmic（`FilmToneMap`）**：基于 ACES 1.x 拟合——在 AP0 空间施加 RRT Glow 辉光模块（`GAIN = 0.05, MID = 0.08`）与红色修正器（`SCALE = 0.82, PIVOT = 0.03, WIDTH = 135`）→ 转换至 AP1 → 映射前去饱和（`0.96`）→ 在 $\log_{10}$ 亮度空间执行锚定在 `0.18 -> 0.18` 的分段 Logistic 暗部趾部（Toe）/ 中调直线（Straight）/ 亮部肩部（Shoulder）曲线（ACES 默认参数：`Slope = 0.91, Toe = 0.53, Shoulder = 0.23, BlackClip = 0, WhiteClip = 0.035`）→ 映射后去饱和（`0.93`）。
  2. **ACES 1.3（`ACES/ACES_v1.3.ush`）**：在官方参考分段样条 `outputTransform` 之前前置 ACES 1.3 色域压缩模块（`compressColor`），修正高饱和 LED/霓虹蓝光映射偏紫问题。
  3. **ACES 2.0（`USE_ACES_2`，`ACESOutputTransform.ush` & `ACESTonescale.ush`）**：完整实现新一代感知色彩外貌模型输出变换（`urn:ampas:aces:transformId:v2.0:Lib.Academy.OutputTransform.a2.v1`）：
     - **正向 Hellwig2022 CAM16 $JMh$ 变换**：设定观察适应亮度 $L_A = 100$、背景相对亮度 $Y_b = 20$、环境参数 `surround = (0.9, 0.59, 0.9)`，由 CIE XYZ 经 `XYZ_2_CAM16_MAT` 变换后执行适应后非线性压缩响应：

$$c' = \frac{400\,\operatorname{sign}(c)\,\left(F_L |c| / 100\right)^{0.42}}{27.13 + \left(F_L |c| / 100\right)^{0.42}}$$

     - **Michaelis-Menten 感知色调曲线（`tonescale_fwd`）**：固定参考参数 $n_r = 100.0\ \text{nits}$、对比度 $g = 1.15$、18% 灰输出 $c_d = 10.013\ \text{nits}$、眩光/趾部补偿 $t_1 = 0.04$、高光顶限 $r_{\text{hit}} \in [128, 896]$（随显示器峰值亮度 $n$ 对数插值），前向映射输出物理显示亮度 $Y_{\text{out}}$（单位 $\text{cd/m}^2$）：

$$f(x) = m_2 \left(\frac{\max(0,\, x)}{x + s_2}\right)^{g}, \qquad Y_{\text{out}} = n_r \cdot \frac{f^2}{f + t_1}$$

     - **色度压缩与 360 槽位色相表边界映射**：在 $JMh$ 空间施加色度压缩（`compressionThreshold = 0.75`、`smoothCusps = 0.12`、`smoothM = 0.27`），查表 360 项色相索引的 `reach_table` / `gamut_table` / `gamma_table` 沿聚焦方向平滑投影至目标显示色域边界，随后执行逆 Hellwig2022 变换输出目标显示 RGB。
- **(c) 源码核实声明：无 AgX**：对 `D:\resource\code\UnrealEngine\Engine\Shaders\Private` 及 `Engine\Source\Runtime\Renderer\Private\PostProcess` 执行不区分大小写的递归全词检索 `\bAgX\b`，结果为 **0 处匹配**。确认 UE 5.10 官方色调映射器仅包含 **UE Filmic、ACES 1.3 与 ACES 2.0**，**未内置 AgX**。
- **(d) 上下游交互与同步**：`CombineLUTs` 每帧仅在 32³ 3D LUT 上评估完整的色彩分级与 ACES 2.0 复杂数学，将每像素开销摊销至一次硬件三线性纹理采样；最终 `TonemapPS` 读取 TSR 输出、Bloom 结果、局部曝光双边网格与 3D LUT，输出至 BackBuffer / SwapChain 显示。

---

## 7. 端到端光照与后处理帧执行图

下图完整呈现 UE 6.0 / UE 5.10 单帧从相机抖动与几何预备出发，分流至 **Classic/UE6 Lumen + MegaLights** 与 **LumenPT** 两条光照主线，再汇合进入 **大气/体积/毛发/单层水体** 及 **TSR → 自动曝光 → Bloom → ACES 2.0** 后处理全链路的依赖拓扑与异步队列边界：

```mermaid
flowchart TD
    Vis["SceneVisibility\nHalton(2,3) 亚像素抖动 + 自动 Mip 偏置"] --> Geom["PrePass / BasePass / Nanite / Substrate\n输出 SceneDepth, HZB, Velocity, GBuffer/Substrate, HairVisibility"]

    Geom --> Sky["SkyAtmosphere LUTs\nTransmittance(sqrt) -> MultiScat(L2/(1-f)) -> SkyView & AP 3D Froxels"]
    Geom --> Stoch["StochasticLighting 公共层\nTileClassification + 4-Rooks 降采样 + EncodedHistoryScreenCoord"]

    %% Direct Lighting Branch A: MegaLights
    Stoch --> ML_Prep["[直接光分支 A] MegaLights (FMegaLightsSceneRenderer)\nLightPowerDelta + Stratified WRS + 128b/64b Bloom 引导"]
    ML_Prep --> ML_Trace["ZOrder2D 波前压缩 -> VSM -> HZB ScreenTrace\n-> HWRT(Inline/RGS/FarField/HairVoxel) + SSS 反向厚度光线"]
    ML_Trace --> ML_Shade["HairTransmittanceCS([UE6]体积散射) -> 解调着色 + 更新/过滤 Bloom Hash\n-> DPV FP16 YCoCg 时域降噪 -> 残差早退 Hammersley 双边空域降噪"]

    %% Direct Lighting Branch B: LumenPT Direct
    Geom --> LPT_Dir["[直接光分支 B] LumenPT Direct (FLumenSceneRenderer)\nFLumenPTDirectLightingCS (Inline HWRT + 可选 HZB, WRS NEE)"]

    %% Indirect Lighting Branch A: Classic / UE6 Lumen
    Stoch --> Lum_World["[间接光分支 A] Classic / UE6 Lumen (FLumenSceneRenderer)\nSurface Cache(Mesh Cards + Radiosity) 或 [UE6] LumenWorldCache(1M/512K+退碎片+3跳反传)"]
    Lum_World --> Lum_RC["World-Space Radiance Cache\n6 级 Clipmap + 八面体图集 + 球面视差修正 + Ray-Skip"]
    Lum_RC --> Lum_SP["Screen Probe Gather (可 AsyncCompute)\n16x16 + 自适应 Hammersley -> 结构化 IS -> 空域过滤 + 32-bit 短距 AO/GI"]
    Lum_SP --> Lum_Refl["Lumen Reflections\n粗糙度分段复用/独立追踪 -> 5-tap BRDF 重建 -> 时空双边滤波"]

    %% Indirect Lighting Branch B: LumenPT Indirect
    Geom --> LPT_Init["[间接光分支 B] LumenPT Indirect (LumenPT::RenderIndirectLighting)\nFLumenPTInitialSamplingRGS (HWRT + 跨厂商 SER, Bounded VNDF, WRS NEE, sqrt-RR)"]
    LPT_Init --> LPT_WC["LumenPTWorldCache (1M 4步线性探测)\nUpdate/驱逐(>16) -> SampleMaterialRGS(SER) -> LightingCS(12帧累积)"]
    LPT_WC --> LPT_Res["FLumenPTPathResolveCS\n路径合成(MaxRayIntensity=40) -> 显式无降噪器直写"]

    %% Convergence into SceneColor
    ML_Shade --> SceneColor["HDR SceneColor 汇合\n(直接光照 + 间接漫反射/高光)"]
    LPT_Dir --> SceneColor
    Lum_Refl --> SceneColor
    LPT_Res --> SceneColor

    %% Volumetrics, Hair, Water
    Sky --> Vol["Volumetrics / Hair / Water 汇合阶段\nVolumetricFog(Halton 2,3,5 + Frostbite Beer-Lambert + Lumen GISH)\nVolumetricCloud(双瓣 HG + Wrenninge 倍频 + AP)\nHairStrands(4层 DOM/虚拟体素 + Marschner + Dual Scattering)\nSingleLayerWater(双边深度 + Snell 折射 + Schlick 单散射)"]
    ML_Prep -. "AsyncCompute 体积光" .-> Vol
    Lum_RC -. "TranslucencyGISH" .-> Vol
    SceneColor --> Vol

    %% PostProcess Pipeline
    Vol --> TSR["TSR (11 阶段时域超分)\nFlickering/Moire -> DilateVelocity/Jacobian -> ThinGeometry -> Reject+Resurrection\n-> SpatialAA -> UpdateHistory(Stubbe Catmull-Rom + 0.9x^4-1.9x^2+1, DPV FP16)"]
    TSR --> Eye["自动曝光与局部曝光\n64-bin Log2 直方图 + 混合线性/指数适应 + 32 层双边网格"]
    Eye -. "下一帧 PreExposure 反馈" .-> SceneColor
    TSR --> Bloom["Bloom\n软阈值提取 -> 6 级 Gaussian 金字塔 或 AsyncCompute FFT 频域卷积"]
    Eye --> Bloom
    Bloom --> Tone["Tonemapper (CombineLUTs 3D LUT + TonemapPS)\nFilmic / ACES 1.3 / ACES 2.0(Hellwig2022 CAM16 + Michaelis-Menten; 无 AgX)"]
    Eye --> Tone
    TSR --> Tone
    Tone --> Display["SwapChain / HDR & SDR 显示输出"]
```
