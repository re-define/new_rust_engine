# `LumenPT` — UE 6.0 硬件路径追踪光照管线与跨厂商 SER 世界缓存

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 相关模块：[Lumen](./lumen.md) · [MegaLights](./megalights.md) · [PostProcess / TSR](./postprocess-tsr-aces2.md) · NRE 对标：[`render-lighting`](../../modules/render-lighting.md)

---

## 1. 模块定位与核心职责

`LumenPT`（Lumen Path Tracing）隶属 Unreal Engine **Layer 5 光照与渲染层**，位于 `Renderer` 运行时模块内部（`[UE6] Engine/Source/Runtime/Renderer/Private/LumenPT/` 与 `[UE6] Engine/Shaders/Private/LumenPT/`）。它是 UE 5.10 引入、并在 UE 6.0 完成跨厂商 SER 标准化与模块化渲染器解耦的实验性**全硬件路径追踪光照引擎**，对应全局光照与反射配置中的 `EDiffuseIndirectMethod::LumenPT` 及 `EReflectionsMethod::LumenPT`。

### 1.1 设计动机与核心职责

经典 Lumen 依赖屏幕探针（Screen Probes）、世界辐射缓存（Radiance Cache）、Mesh Cards 表面缓存（Surface Cache）以及独立高光反射管线拼接全局光照，存在粗糙度分界拼接、Mesh Card 代理几何漏光/缺失与多套降噪器串联等结构性妥协。`LumenPT` 从第一性原理出发，将直接光与间接漫反射/高光反射收敛为**统一的全分辨率 1-spp 路径追踪管线**：

1. **统一直接光照（`FLumenPTDirectLightingCS`）**：使用流式加权蓄水池采样（WRS NEE）结合可选屏幕空间 HZB 短距追踪与 Inline HWRT 阴影射线，在单 Pass 内处理点/聚/面/方向光、IES 分布、Light Function Atlas、云影与大气透射。
2. **统一全分辨率 BSDF 间接路径追踪（`FLumenPTInitialSamplingRGS`）**：基于 Bounded VNDF GGX 与多散射能量补偿，在单条路径内按波瓣亮度概率统一采样漫反射、高光、双面透射与清漆层，彻底消除传统 GI 与高光反射的粗糙度边界；借助硬件 SER（Shader Execution Reordering）对二次弹射高度发散的材质求值进行线程重排。
3. **射线锥足迹提前终止与持久化世界空间哈希缓存（`LumenPTWorldCache`）**：利用 Akenine-Möller 射线锥足迹准则，将满足足迹覆盖条件的二次或末次弹射提前终止并写入 1M 槽位世界空间空间哈希辐射缓存，经 12 帧时域累积复用高阶多反弹能量。
4. **显式零独立降噪器架构**：跳过 `IScreenSpaceDenoiser` 与 `FDiffuseIndirectCompositePS`，将单帧无偏（含火焰钳制）辐射度直写 `RWSceneColor`，由下游 11 阶段 [TSR](./postprocess-tsr-aces2.md) 或离线多帧累积完成像素级收敛。

### 1.2 `[UE6]` vs `[UE5.10]` 演进增量

逐文件源码比对确认，`[UE6]` 相对 `[UE5.10]` 在 `LumenPT` 上实施了三项关键工程升级：

| 演进维度 | `[UE5.10]` 基线实现 | `[UE6]` 演进实现 | 工程价值 |
| :--- | :--- | :--- | :--- |
| **SER 硬件抽象** | `[UE5.10] LumenPTRayTracing.ush:63-120` 硬编码 NVIDIA 私有 `NvHitObject` / `NvTraceRayHitObject` / `NvReorderThread` / `NvInvokeHitObject` 与 `HitObject.GetClusterID()` | `[UE6] LumenPTRayTracing.ush:6-98` 全面迁移至跨厂商 `../RayTracing/RayTracingHitObject.ush`（`FRayHitObject`、`HitObjectTraceRay`、`HitObjectReorderThread`、`HitObjectInvoke`、`HitObjectGetWorldGeometryNormal`） | 解除对单一 GPU 厂商私有 NVAPI/SER 扩展的绑定，适配 DXR 1.2 / Vulkan SER 跨硬件平台 |
| **渲染器模块化解耦** | 入口挂靠单体巨类 `FDeferredShadingSceneRenderer::RenderLumenPTDirectLighting` 与 `RenderLumenPT` | `[UE6] LumenPT.cpp:726, 784` 解耦至 `FLumenSceneRenderer::RenderPTDirectLighting` 与独立命名空间入口 `LumenPT::RenderIndirectLighting` | 配合 `FLumenSceneExtension` 彻底剥离巨型渲染器头文件与状态耦合 |
| **世界缓存数值鲁棒性** | `[UE5.10] PackWorldCacheMaterial` 直接对 `Emissive * PreExposure` 执行 `PackR11G11B10F` | `[UE6] LumenPTWorldCache.ush:240` 新增 `min(Material.Emissive * LumenPTCachedLightingPreExposure, MaxHalfFloat)` 显式钳制 | 防止极高曝光倍率下 R11G11B10F 编码溢出产生 `Inf`/`NaN` 并经 12 帧累积污染整块缓存 |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树

```text
[UE6] Engine/Source/Runtime/Renderer/Private/LumenPT/
├── LumenPT.h                     # 公开命名空间 API：IsEnabled / InitFrameTemporaries / RenderIndirectLighting
├── LumenPT.cpp                   # CVar 定义、DirectLightingCS / InitialSamplingRGS / PathResolveCS 编排
├── LumenPTInternal.h             # FLumenPTParameters、FLumenPTRayTracingParameters、FLumenPTViewContext
├── LumenPTViewState.h            # FLumenPTViewState / FLumenPTWorldCacheState 跨帧持久化池化缓冲
├── LumenPTWorldCache.h           # WorldCache RDG 参数与生命周期声明
├── LumenPTWorldCache.cpp         # UpdateCS / InitIndirectArgsCS / SampleMaterialRGS / LightingCS 调度
├── LumenPTVisualize.h            # 调试可视化入口声明
└── LumenPTVisualize.cpp          # 路径追踪与 WorldCache 调试视图（ShaderPrint + 光线可视化）

[UE6] Engine/Shaders/Private/LumenPT/
├── LumenPT.ush                          # FPathWorldCacheEntryAndFlags 位打包、调试上下文、全局宏
├── LumenPTRayTracing.ush                # 跨厂商 RayTracingHitObject SER 封装与 Inline RT 统一接口
├── LumenPTDirectLighting.usf            # FLumenPTDirectLightingCS（WRS NEE + HZB + Inline HWRT）
├── LumenPTInitialSampling.usf           # FLumenPTInitialSamplingRGS（多弹射路径追踪 + 射线锥终止 + RR）
├── LumenPTPathResolve.usf               # FLumenPTPathResolveCS（8×8 合成 + MaxRayIntensity 钳制）
├── LumenPTMaterialSampling.ush          # DefaultLit / Aniso / TwoSidedFoliage / ClearCoat Bounded VNDF 采样
├── LumenPTLightSampler.ush              # 160-bit FLightSampler 流式蓄水池、FLocalLightIterator、射线偏置
├── LumenPTLightSampling.ush             # 场景光照求值、光源面积采样与二次弹射 NEE 辅助
├── LumenPTWorldCache.ush                # Clipmap LOD、32-bit HashKey、4 步线性探测与打包/解包函数
├── LumenPTWorldCacheUpdate.usf          # 过期驱逐（LastUsed > 16）、活跃列表压缩与间接参数生成
├── LumenPTWorldCacheSampleMaterial.usf  # 法线探针 RayGen + SER 材质评估
├── LumenPTWorldCacheLighting.usf        # 活跃单元格 1 次间接弹射 + 1 次 NEE + 12 帧时域累积
├── LumenPTVisualize.usf                 # 路径可视化着色器
└── LumenPTWorldCacheVisualize.usf       # 世界缓存单元格与采样射线可视化
```

### 2.2 核心源文件与类/着色器映射

| 源文件 | 核心类 / Shader 入口 | 职责摘要 |
| :--- | :--- | :--- |
| `[UE6] Renderer/Private/LumenPT/LumenPT.cpp` | `LumenPT::InitFrameTemporaries`、`FLumenSceneRenderer::RenderPTDirectLighting`、`LumenPT::RenderIndirectLighting` | 校验 SM6/WaveOps/HWRT/SER 能力；初始化 SFC RNG 与光照参数；编排直接光 CS 与间接光 RGS→WorldCache→Resolve 全链路 |
| `[UE6] Renderer/Private/LumenPT/LumenPTWorldCache.cpp` | `LumenPTWorldCache::InitFrameTemporaries`、`LumenPTWorldCache::Update` | 管理 `FLumenPTWorldCacheState` 5 组持久化 `FRDGPooledBuffer`；驱动 Update → InitIndirectArgs → SampleMaterialRGS → LightingCS 四步缓存更新 |
| `[UE6] Shaders/Private/LumenPT/LumenPTRayTracing.ush` | `TraceHitObject`、`InvokeHitObject` | 在 `COMPUTESHADER` 下走 Inline RT（`TraceLumenMinimalRay`），在 RayGen 下走 `HitObjectTraceRay` → `HitObjectReorderThread` → `HitObjectInvoke` |
| `[UE6] Shaders/Private/LumenPT/LumenPTInitialSampling.usf` | `LumenPTInitialSampling` (`SF_RayGen`) | 逐像素 1-spp 追踪至多 `MaxBounces` 弹射；第 0 跳可选 HZB 短距追踪防光栅/BVH 错位；应用射线锥终止并标记 WorldCache |
| `[UE6] Shaders/Private/LumenPT/LumenPTWorldCacheLighting.usf` | `LumenPTWorldCacheLightingCS` (`SF_Compute` Inline RT) | 针对压缩活跃条目各发 1 条余弦半球间接射线（查上帧缓存或天空）与 1 条世界光网格 WRS 阴影射线，执行 12 帧指数均值累积与随机量化 |
| `[UE6] Shaders/Private/LumenPT/LumenPTPathResolve.usf` | `LumenPTPathResolveCS` (`8×8` CS) | 读取 `PathRadiance`、`PathThroughput` 与当帧更新后的 `WorldCacheLighting`，执行萤火虫钳制并经 `LightAccumulator_AddSplit` 累加至 `RWSceneColor` |

### 2.3 核心 GPU 缓冲与精确位布局

`FLumenPTWorldCacheState`（`[UE6] LumenPTViewState.h:9-38`）跨帧持久化维护 5 组核心 GPU 缓冲（默认 `MaxCacheEntries = 1024 * 1024 = 1,048,576` 即 1M 槽位，加上调试用的 `CacheDebugData`）：
- `RWLumenPTWorldCacheHashTable`：`StructuredBuffer<uint>`（4 MB，空槽为 `0`即 `WORLD_CACHE_INVALID_HASH_KEY`）
- `RWLumenPTWorldCacheHeader`：`StructuredBuffer<uint>`（4 MB）
- `RWLumenPTWorldCacheData`：`StructuredBuffer<uint4>`（16 MB）
- `RWLumenPTWorldCacheMaterial`：`StructuredBuffer<uint2>`（8 MB）
- `RWLumenPTWorldCacheLighting`：`Buffer<float3>`（默认格式 `PF_FloatR11G11B10` 占 4 MB，可切换 FP16/FP32）

核实自 `[UE6] LumenPTWorldCache.ush:99-251`、`LumenPT.ush:15-38` 与 `LumenPTLightSampler.ush:30-72` 的精确位布局如下：

| 结构 / 字段 | 总位宽 / 对齐 | 位段分布（LSB → MSB） | 精确编码规则与工程语义 |
| :--- | :---: | :--- | :--- |
| **`HashKey`** (`GetHashTableKey`) | 32-bit (`uint`) | `[0..7]` `CellCoord.x & 0xFF` (8b)；`[8..15]` `CellCoord.y & 0xFF` (8b)；`[16..23]` `CellCoord.z & 0xFF` (8b)；`[24..28]` `ClipmapIndex` (5b, 值域 `8..31`)；`[29..31]` `CubeFaceIndex` (3b, 值域 `0..5`) | 位置加偏置 `WORLD_CACHE_POSITION_BIAS = 0.01` 后减 `PrimaryView.PreViewTranslation` 还原绝对世界坐标；法线按最大绝对轴映射到立方体 6 面；因 `ClipmapIndex >= 8`，天然避免常规有效键撞 `0` |
| **`FWorldCacheHeader`** (`PackWorldCacheHeader`) | 32-bit (`uint`) | `[0]` `bMarked` (`0x1`)；`[1]` `bValidData` (`0x2`)；`[2..15]` 保留位 (14b)；`[16..23]` `LastUsed` (8b, 驱逐阈值 `> 16`)；`[24..31]` `NumFramesAccumulated` (8b, 上限 `12`) | `MarkWorldCache` 通过 `InterlockedOr(..., 0x1)` 竞争当帧首个标记权；仅首个置位线程写 `CacheData` 避免乱序覆写 |
| **`FWorldCacheEntry`** (`PackWorldCacheEntry`) | 128-bit (`uint4`, 16B) | `.x/.y/.z`：`asuint(WorldPos.xyz)` (96b FP32)；`.w[0..15]`：`OctNormal.x` (16b UNORM)；`.w[16..31]`：`OctNormal.y` (16b UNORM) | 减去 `PreViewTranslation` 存世界坐标；`UnitVectorToOctahedron(N) * 0.5 + 0.5` 乘 `65535.0` 四舍五入量化 |
| **`FWorldCacheMaterial`** (`PackWorldCacheMaterial`) | 64-bit (`uint2`, 8B) | `.x`：`PackRGBA8(float4(sqrt(BaseColor), 0))` (32b)；`.y`：`PackR11G11B10F(min(Emissive * CachedPreExposure, MaxHalfFloat))` (32b) | `BaseColor` 经 `EnvBRDFApproxFullyRough` 融合粗糙高光并叠加上次表面颜色，开平方提升暗部 8-bit 精度；`[UE6]` 新增 `MaxHalfFloat` 保护 |
| **`FPathWorldCacheEntryAndFlags`** | 32-bit (`uint`, `PF_R32_UINT`) | `[0..29]` `WorldCacheEntryIndex` (30b, 最大支持 $2^{30}$ 槽)；`[30]` `bDiffuse` (1b)；`[31]` `bSeparateSubsurface` (1b) | 由 `InitialSamplingRGS` 写屏、`PathResolveCS` 读取，控制最终辐射度拆分至漫反射/高光及次表面分离通道 |
| **`FLightSampler`** (NEE 蓄水池) | 160-bit (5×32b 寄存器态) | `PackedLightCandidateSample`：`[0..15]` `LightIndex` (16b, `0xFFFF` 无效)，`[16..31]` FP16 `Weight`；`PackedLightCandidateLighting` (`uint2`)：4×FP16 `Lighting.rgba`；`LightIndexRandom` (32b FP32)；`WeightSum` (32b FP32) | 将候选光源索引、权重与 4 通道预曝光光照压缩进 3 个 DWORD，显著降低 RayGen 着色器 VGPR 寄存器占用 |

---

## 3. 核心算法原理与数学公式

### 3.1 WorldCache Clipmap LOD 与 4 步线性探测

在 `[UE6] LumenPTWorldCache.ush:62-74` 中，缓存依据相机相对平移世界坐标 $P_{\text{TWS}}$（冻结调试时叠加 `WorldCacheDebugOriginOffset`）的对数距离自动选择空间分辨率等级 $c$，默认比例因子 $\text{CellSizeScale} = 20.0$（`r.LumenPT.WorldCache.CellSizeScale`）：

$$c = \operatorname{clamp}\!\left(\left\lfloor 0.5\,\log_2\!\left(\|P_{\text{TWS}}\|^2\right) \right\rfloor,\, 8,\, 31\right), \qquad S(c) = \frac{2^c}{\text{CellSizeScale}}$$

由于最小层级被钳制在 $c_{\min} = 8$，相机近场最小单元格边长为 $S(8) = 256 / 20 = 12.8\text{ cm}$，随着距离翻倍单元格尺度按 2 的幂次平滑扩大，使单个世界缓存单元格在屏幕空间近似维持恒定投影像素尺寸。

哈希表寻址（`[UE6] LumenPTWorldCache.ush:153-158, 337-412`）采用开放寻址 + **两阶段 4 步线性探测**（`WORLD_CACHE_MAX_LINEAR_PROBING_STEPS = 4`）：
1. **初始槽位**：$h_0 = \text{XXHash32}(\text{HashKey}) \bmod N_{\max}$（默认 $N_{\max} = 2^{20}$）。
2. **阶段一（只读查找）**：遍历 $k \in \{0, 1, 2, 3\}$，索引 $h_k = (h_0 + k) \bmod N_{\max}$。因驱逐可能乱序删除中间槽位，必须完整扫描全部 4 步直至命中相等 `HashKey`。
3. **阶段二（无锁插入）**：若未命中且 `bLumenPTWorldCacheMark != 0`，重新遍历 4 步执行 `InterlockedCompareExchange(HashTable[h_k], 0, HashKey, PrevKey)`；只要 `PrevKey == 0`（成功抢占）或 `PrevKey == HashKey`（并发线程同时插入相同键）即视为命中。
4. **标记与写一次保证**：命中后执行 `InterlockedOr(Header[h_k], 0x1, PrevHeader)`，仅当 `(PrevHeader & 0x1) == 0` 时写入当帧精确几何坐标与八面体法线。

### 3.2 Akenine-Möller 射线锥足迹终止准则

为在保持近场锐利接触反弹的同时尽快把发散高阶弹射移交世界缓存，`[UE6] LumenPTInitialSampling.usf:63-68, 240-258` 采用 Akenine-Möller（2021）射线锥足迹估算模型。路径状态沿弹射单调累积粗糙度：

$$\text{PathRoughness}_{b+1} = \operatorname{saturate}\!\left(\text{PathRoughness}_b + r_{\text{hit}}\right)$$

设当前弹射命中距离为 $t = \text{RayHitT}$，对应命中点所在缓存层级单元格边长为 $S(c)$。计算基于 GGX 粗糙度 $\alpha^2 = \min(\text{PathRoughness}^4, 0.9999)$ 的射线锥足迹直径 $F$：

$$F(t, \text{PathRoughness}) = t \sqrt{\frac{0.5\,\alpha^2}{1 - \alpha^2}}$$

当满足以下**任一条件**时，路径立即终止并调用 `MarkWorldCache` 记录槽位索引（跳过当前命中点的材质 CHS 求值与二次 NEE，从而节省 SER 线程调用开销）：
1. 已达到最大弹射上限：`BounceIndex + 1 >= LumenPTMaxBounces`（默认 `2`）；
2. 光线已离开起始单元的对角线距离且射线锥足迹大于目标单元格尺寸：

$$t > S(c)\sqrt{3} \quad \land \quad F(t, \text{PathRoughness}) > S(c)$$

### 3.3 BSDF 重要性采样（Bounded VNDF GGX 与多散射能量补偿）

`[UE6] LumenPTMaterialSampling.ush` 设定下限 `MIN_ROUGHNESS = 0.01`、`MIN_ANISOTROPY = 0.01`，支持 `DefaultLit`（各向同性/各向异性）、`TwoSidedFoliage` / `Subsurface`（正面漫反射 + 背面透射漫反射 + 高光 3 瓣）与 `ClearCoat`（漫反射 + 底层高光 + 清漆高光 3 瓣，$F_0^{\text{coat}} = 0.04$）。

- **按能量项亮度选择波瓣**：通过 `ComputeGGXSpecEnergyTerms` 获取多散射能量积分 `E` 与能量补偿因子 `W`，配合 `ComputeEnergyPreservation` 计算漫反射能量守恒系数 $E_{\text{diff}}$，`SelectLobe2` / `SelectLobe3` 以各波瓣亮度 $\operatorname{Lum}(L_j)$ 归一化为离散概率 $P_j$，并返回逆概率权重 $W_{\text{lobe}} = 1 / P_j$。
- **漫反射波瓣**：在切线空间执行同心圆盘余弦半球采样 `CosineSampleHemisphereConcentric(E)`，直接给出无偏路径权重 $W_{\text{diff}} = \text{DiffuseColor} \cdot W_{\text{lobe}}$。
- **高光波瓣（Bounded VNDF，`GGX_BOUNDED_VNDF_SAMPLING`）**：将视线转换至切线空间 $V_t = (V_x, V_y, V_z)$（其中 $V_z = N\!\cdot\!V$），设各向同性有效粗糙度 $a = \text{Roughness}^2$（各向异性时 $a = \operatorname{sat}(\min(\alpha_x, \alpha_y))$），构造紧致上界因子 $k$ 剔除反射到下半球的无效微法线采样空间：

$$s = 1 + \sqrt{V_x^2 + V_y^2}, \qquad k = \frac{s^2 - a^2 s^2}{s^2 + a^2 (N\!\cdot\!V)^2}$$

$$L_V = \sqrt{(N\!\cdot\!V)\bigl((N\!\cdot\!V) - (N\!\cdot\!V)a^2\bigr) + a^2}, \qquad L_L = \sqrt{(N\!\cdot\!L)\bigl((N\!\cdot\!L) - (N\!\cdot\!L)a^2\bigr) + a^2}$$

$$W_{\text{spec}} = F_{\text{Schlick}}(F_0, V\!\cdot\!H) \cdot \frac{(N\!\cdot\!L)\bigl(k\,(N\!\cdot\!V) + L_V\bigr)}{(N\!\cdot\!V)\,L_L + (N\!\cdot\!L)\,L_V} \cdot W_{\text{energy}} \cdot W_{\text{lobe}}$$

### 3.4 分层步进 WRS NEE、显式无 MIS 与 $\sqrt{\text{Lum}}$ 俄罗斯轮盘

1. **分层步进光源候选迭代**（`[UE6] LumenPTLightSampler.ush:122-160`）：LightGrid 单元内若有 $N$ 盏局部光，限制最多评估 $K = \min(N, 16)$ 盏（`r.LumenPT.MaxLocalLightCandidateSamples = 16`）。以单个随机数 $\xi_0$ 计算随机起始偏移 $\text{Offset} = \lfloor \min(\xi_0 N, \max(N - 1, 0)) \rfloor$，设置步长 $\text{Stride} = N / K$、首项索引 $(\text{Offset} + 0.5) / K$，每盏局部光候选逆概率为 $\text{InvProb}_i = \text{Stride}$；场景全部方向光以 $\text{InvProb}_i = 1$ 全量评估。
2. **对数感知目标权重与单随机数流式 WRS**（`[UE6] LumenPTLightSampler.ush:85-117`）：对未遮挡光照贡献 $L_i$ 先施以低能量平滑截止，再取对数压缩防止强被遮挡光源垄断蓄水池：

$$\hat{p}_i = \log_2\!\left(\operatorname{Lum}\!\left(L_i \cdot \operatorname{SmoothFalloffMask}(\operatorname{Lum}(L_i), w_{\min})\right) + 1.0\right), \qquad w_i = \hat{p}_i \cdot \text{InvProb}_i$$

仅当 $\hat{p}_i > 0.0001$（防 FP16 下溢归零）时更新蓄水池：

$$\tau = \frac{W_{\text{sum}}}{W_{\text{sum}} + w_i}, \qquad W_{\text{sum}} \leftarrow W_{\text{sum}} + w_i$$

若随机数 $\xi < \tau$ 则维持现有样本并重映射 $\xi \leftarrow \xi / \tau$；否则替换选中光源并重映射 $\xi \leftarrow (\xi - \tau) / (1 - \tau)$（始终钳制至 $[0, 1 - \epsilon]$）。阴影射线通过后，无偏光照贡献为：

$$L_{\text{NEE}} = L_{\text{selected}} \cdot \frac{W_{\text{sum}}}{\hat{p}_{\text{selected}}}$$

3. **显式无 MIS（Multiple Importance Sampling）分工**：源码确认 `LumenPT` 不计算 BSDF 与 NEE 之间的平衡启发式权重——解析光源（点/聚/面/方向光）仅由 NEE 采样贡献，BSDF 弹射光线永不求交解析光源代理；自发光网格（Emissive Mesh）仅在 BSDF 光线命中时通过 `Payload.GetRadiance()` 计入。该设计零重复计能、着色器结构极简，代价是在光滑表面观察小面积高亮光源或大型自发光体时收敛方差高于全 MIS 路径追踪器。
4. **$\sqrt{\text{Lum}}$ 俄罗斯轮盘与几何法线偏置**：
   - 每次有效弹射续行前（`[UE6] LumenPTInitialSampling.usf:350-358`），以路径吞吐量亮度的平方根决定续行概率，保护暗色材质首跳不被激进截断：

$$p_{\text{cont}} = \operatorname{saturate}\!\left(\sqrt{\operatorname{Luminance}(\beta_{\text{path}})}\right), \qquad \beta_{\text{path}} \leftarrow \frac{\beta_{\text{path}}}{p_{\text{cont}}} \quad (\text{若 } \xi < p_{\text{cont}})$$

   - 射线原点与 $t_{\min}$ 偏置（`ApplyRayBias`，`[UE6] LumenPTLightSampler.ush:10-14`）：$t_{\min} = \max(t_{\min}, b_x)$，$O \leftarrow O + N_g \bigl(1 - \operatorname{saturate}(N_g \cdot D)\bigr) b_y$。GBuffer 首发射线默认 `(0.5, 0.25)`，光追命中续行射线默认 `(0.1, 0.05)`。
5. **WorldCache 12 帧时域累积与随机量化**（`[UE6] LumenPTWorldCacheLighting.usf:279-324`）：每个活跃单元格每帧评估总出射辐射度 $L_{\text{cur}} = L_{\text{indirect}} \cdot \rho + \frac{L_{\text{direct}} \cdot \rho}{\pi} + L_{\text{emissive}}$，并与历史值按递增帧数做均值滤波，最终叠加 `Rand2DPCG16` 随机抖动经 `QuantizeFloatColor` 写入缓存以消除 R11G11B10F 暗部量化偏置：

$$N_{\text{acc}} = \min\!\left(N_{\text{acc,prev}} + 1,\, 12\right), \qquad L_n = \operatorname{lerp}\!\left(L_{n-1},\, L_{\text{cur}},\, \frac{1}{N_{\text{acc}}}\right)$$

---

## 4. 运行逻辑与执行流

### 4.1 帧内完整 Pass 执行链

```mermaid
flowchart TD
    Init["LumenPT::InitFrameTemporaries\n绑定 GBuffer/Substrate + LightGrid + CloudShadow + SFC RNG"] --> Direct["FLumenPTDirectLightingCS\n(Inline HWRT + 可选 ClosestHZB 屏幕追踪 + WRS NEE)"]
    Direct --> SC1["累加直接光照至 RWSceneColor"]
    Init --> WCInit["LumenPTWorldCache::InitFrameTemporaries\n注册 5 组持久化 FRDGPooledBuffer"]
    WCInit --> InitSample["FLumenPTInitialSamplingRGS\n(RayGen + 跨厂商 SER HitObject\nMaxBounces=2, Bounded VNDF, 射线锥终止)"]
    InitSample -->|"写入 PathRadiance / PathThroughput\n标记 HashTable + Header + Data"| WCUpdate["FLumenPTWorldCacheUpdateCS\n(64 线程/组: 递增 LastUsed, 驱逐 >16, 压缩活跃列表)"]
    WCUpdate --> WCArgs["FLumenPTWorldCacheInitIndirectArgsCS\n(分别生成 Compute 与 DispatchRays 间接参数)"]
    WCArgs --> WCMaterial["FLumenPTWorldCacheSampleMaterialRGS\n(RayGen + SER: 法线短探针 5cm->10cm 采样材质)"]
    WCMaterial --> WCLight["FLumenPTWorldCacheLightingCS\n(Inline HWRT: 1次间接弹射 + 1次WRS NEE\n12 帧时域累积 + 随机量化)"]
    WCLight --> Resolve["FLumenPTPathResolveCS (8x8 CS)\nPathRadiance + PathThroughput * Cache * PreExposure\nMaxRayIntensity=40 钳制"]
    Resolve --> SC2["LightAccumulator_AddSplit 直写 RWSceneColor\n(显式无独立降噪器, 交由 TSR 收敛)"]
```

### 4.2 屏幕追踪与 HWRT 衔接状态机（第 0 跳与直接光）

当开启 `r.LumenPT.ScreenTraces = 1` 时，直接光阴影射线与间接路径第 0 跳正面射线均先执行 ClosestHZB 双线性全分辨率屏幕空间追踪（最大距离 `100 cm`、最多 `50` 步、相对深度厚度 `0.005`），用于弥合光栅化 GBuffer 与简化光追代理几何（如 Nanite Fallback / WPO）之间的近场错位：

1. **屏幕追踪未命中**：将世界光追起点前推至 $t_{\min} = \text{clamp}(t_{\text{screen}} - \min(b_{\text{pull}}, \max(t_{\text{screen}} - t_{\text{pullMin}}, 0)), t_{\min}, t_{\max})$（默认回拉偏置 $b_{\text{pull}} = 10\text{ cm}$、最小保护距离 $t_{\text{pullMin}} = 1\text{ cm}$），直接由 HWRT 接续剩余射线。
2. **屏幕追踪确信命中（`bHit && !bUncertain`）**：间接路径不直接读取屏幕颜色，而是将 HWRT 追踪区间收窄至 `[t_screen - PullbackBias, t_screen + PullbackBias]`（`[UE6] LumenPTInitialSampling.usf:186-191`），以精确获取该命中点对应的 BVH `HitObject` 与完整材质 Payload。

### 4.3 `LumenPTWorldCache` 逐帧状态生命周期

```mermaid
stateDiagram-v2
    [*] --> Empty: HashTable 槽位为空 (0)
    Empty --> MarkedFresh: 射线锥终止 CAS 抢占并置位 MARKED
    MarkedFresh --> ActiveCompacted: UpdateCS 清除 MARKED 并压入活跃列表
    ActiveCompacted --> MaterialUpdated: SampleMaterialRGS 法线探针 SER 评估材质
    MaterialUpdated --> LightingAccumulated: LightingCS 1间接加1NEE 12帧时域累积
    LightingAccumulated --> ActiveCompacted: 下帧仍被标记 LastUsed 归零
    LightingAccumulated --> Cooling: 下帧未被标记 LastUsed 逐帧递增
    Cooling --> ActiveCompacted: 16 帧内重新被标记复用历史
    Cooling --> Empty: LastUsed 超过 16 触发驱逐并清零槽位
```

### 4.4 显式无降噪器路径验证

对照 `[UE5.10] Engine/Source/Runtime/Renderer/Private/IndirectLightRendering.cpp:1249, 1342, 2193` 与 `[UE6] LumenPTPathResolve.usf:38-70`：`PathResolveCS` 将单路径结果按 `MaxRadianceComponent > MaxRayIntensity`（默认 `40.0`）等比缩放抑制萤火虫后，直接经 `LightAccumulator_AddSplit` 叠加至 `RWSceneColor`，完全绕过 `IScreenSpaceDenoiser` 及 `FDiffuseIndirectCompositePS`。因此单帧画面保留 1-spp 蒙特卡洛颗粒，依赖 `LumenPTWorldCache` 降低二次以上反弹方差，并由下游 TSR 负责像素级时域稳定。

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 所属模块 `.Build.cs` 真实依赖

`LumenPT` 编译在 `Renderer` 核心运行时模块中（核实自 `[UE5.10] Engine/Source/Runtime/Renderer/Renderer.Build.cs`）：

| 依赖类别 | 模块列表 |
| :--- | :--- |
| **`PublicDependencyModuleNames`** | `Core`、`Engine` |
| **`PrivateDependencyModuleNames`** | `TargetPlatform`、`GeometryCore`、`NaniteUtilities`、`CoreUObject`、`ApplicationCore`、`RenderCore`、`ImageWriteQueue`、`RHI`、`MaterialShaderQualitySettings`、`StateStream`、`TraceLog` |
| **`DynamicallyLoadedModuleNames`** | `HeadMountedDisplay`、`EyeTracker` |

### 5.2 上游生产者与下游消费者

| 方向 | 关联模块 / 资源 | 数据契约与消费方式 |
| :--- | :--- | :--- |
| **上游几何与材质** | BasePass / [Nanite](./nanite.md) / [Substrate](./substrate.md) | 消费 `SceneDepth`、`ClosestHZB`、GBuffer / `Substrate` 材质容器（`LoadMaterial` 复用 `FMegaLightsMaterial` 解包契约） |
| **上游光追场景** | `RayTracingScene` / [GPUScene](./gpuscene-sceneculling.md) | 消费 `TLAS`、`FarFieldTLAS`、`LumenHardwareRayTracingHitDataBuffer`、`InlineRayTracingBindingDataBuffer`、`NaniteRayTracing` Uniform Buffer；回写 `RWInstanceHitCountBuffer` |
| **上游光源与环境** | `ForwardLightData` / `LightFunctionAtlas` / [SkyAtmosphere & Cloud](./atmosphere-volumetrics-hair-water.md) | 消费 `ForwardLightStruct`（视锥光网格与世界光网格）、IES Atlas、`CloudShadow`、`FogUniformParameters`、`ReflectionStruct`（天空盒采样）及上一帧 `EyeAdaptation::GetCachedLightingPreExposure()` |
| **下游消费** | 半透明 / 体积合成 / [PostProcess (TSR)](./postprocess-tsr-aces2.md) | 直接向 HDR `RWSceneColor` 累加直接与间接光照，零独立降噪中间缓冲；下游 TSR 负责吸收 1-spp 随机噪声 |

### 5.3 跨线程、RDG 与多队列同步边界

1. **GT → RT 同步**：`LumenPT` 所有参数（CVar 均标记 `ECVF_RenderThreadSafe`）与 ViewState 缓冲生命周期完全在 **Render Thread（RT）** 管理；`FLumenPTViewState::WorldCache` 跨帧保存在 `FSceneViewState` 中，通过 `GraphBuilder.RegisterExternalBuffer` 导入当帧 RDG 并提取持久化引用。
2. **AsyncCompute 与 RayTracing 队列同步**：`LumenPT::UseAsyncCompute`（`[UE6] LumenPT.cpp:253-259`）要求同时满足 `GRHIGlobals.RayTracing.SupportsAsyncRayTraceDispatchIndirect`、`GSupportsEfficientAsyncCompute` 与 `r.LumenPT.AsyncCompute = 1`。间接光照内 `InitialSamplingRGS` → `WorldCacheUpdateCS` → `InitIndirectArgsCS` → `SampleMaterialRGS` → `LightingCS` → `PathResolveCS` 共享同一 `ComputePassFlags`，由 RDG 自动对 `HashTable`、`Header`、`CompactedEntryList`、`IndirectArgs` 与 `RWSceneColor` 插入 UAV/IndirectArgs 屏障；注意直接光照 `RenderPTDirectLighting` 固定使用 `ERDGPassFlags::Compute`。
3. **RayGen Shader Table 预注册**：在光追管线准备阶段，RT 调用 `LumenPT::PrepareHardwareRayTracing` 将 `FLumenPTInitialSamplingRGS` 与 `FLumenPTWorldCacheSampleMaterialRGS` 的 `FRHIRayTracingShader*` 注入主光追管线状态（RTPSO）。

> **NewRustEngine 对标入口**：NRE 中对应路径追踪/统一光照扩展架构与演进路线见 [`render-lighting`](../../modules/render-lighting.md) 及 [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（核实自 `[UE6] LumenPT.cpp` & `LumenPTWorldCache.cpp`）

| CVar 名称 | 默认值 | 标志 / 约束 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.LumenPT.Supported` | `false` | `ECVF_ReadOnly` | 项目级总开关（需在配置文件开启以编译 LumenPT 着色器） |
| `r.LumenPT.Allowed` | `true` | `ECVF_Scalability` | 设备档位/可扩展性运行时允许开关 |
| `r.LumenPT.DirectLighting` | `true` | `ECVF_Scalability` | 是否由 `FLumenPTDirectLightingCS` 接管直接光照 |
| `r.LumenPT.IndirectLighting` | `true` | `ECVF_Scalability` | 是否由 `LumenPT::RenderIndirectLighting` 接管间接光与反射 |
| `r.LumenPT.AsyncCompute` | `false` | `ECVF_Scalability` | 是否将间接光与 WorldCache 派发卸载至异步计算队列 |
| `r.LumenPT.MaxBounces` | `2` | 钳制 `[0, 32]` | 间接路径最大弹射次数（末跳自动接入 WorldCache） |
| `r.LumenPT.MaxLocalLightCandidateSamples` | `16` | `ECVF_Scalability` | WRS NEE 每像素从 LightGrid 单元采样的最大局部光候选数 |
| `r.LumenPT.MaxTraceDistance` | `1e5` (`1000 m`) | `ECVF_Scalability` | 世界空间最大光线追踪距离（cm） |
| `r.LumenPT.MaxRayIntensity` | `40.0` | `ECVF_Scalability` | 预曝光空间萤火虫最大辐射度钳制值 |
| `r.LumenPT.GBufferRayBias` / `NormalBias` | `0.5` / `0.25` | `ECVF_Scalability` | GBuffer 首发射线 $t_{\min}$ 与沿法线防自相交偏置（cm） |
| `r.LumenPT.RayHitRayBias` / `NormalBias` | `0.1` / `0.05` | `ECVF_Scalability` | 光追命中续行射线 $t_{\min}$ 与沿法线偏置（cm） |
| `r.LumenPT.ScreenTraces` | `true` | `ECVF_Scalability` | 启用 ClosestHZB 屏幕追踪修正光栅/BVH 错位 |
| `r.LumenPT.ScreenTraces.MaxDistance` / `MaxIterations` | `100.0` / `50` | `ECVF_Scalability` | 屏幕追踪最大世界距离（cm）与最大步数 |
| `r.LumenPT.ScreenTraces.PullbackBias` / `PullbackTMin` | `10.0` / `1.0` | `ECVF_Scalability` | 屏幕追踪向 HWRT 交接时的回拉偏置与最小保护距离（cm） |
| `r.LumenPT.ScreenTraces.RelativeDepthThickness` | `0.005` | `ECVF_Scalability` | 屏幕追踪物体相对深度厚度阈值 |
| `r.LumenPT.LightingDataFormat` | `0` (`R11G11B10F`) | `0/1/2` | 路径与缓存光照纹理格式（`1`=FP16 RGBA，`2`=FP32 RGBA） |
| `r.LumenPT.WorldCache` | `true` | `ECVF_Scalability` | 启用/禁用持久化世界空间哈希辐射缓存 |
| `r.LumenPT.WorldCache.MaxEntries` | `1024` (×1024 = 1M) | `ECVF_Scalability` | 哈希表总槽位数上限 |
| `r.LumenPT.WorldCache.CellSizeScale` | `20.0` | `ECVF_Scalability` | Clipmap 单元格细分密度（$S(c) = 2^c / \text{Scale}$） |
| `r.LumenPT.WorldCache.MaxFramesAccumulated` | `12.0` | `ECVF_Scalability` | 世界缓存时域均值累积帧数上限 |
| `r.LumenPT.WorldCache.Freeze` / `Reset` | `false` / `0` | 调试用 | 冻结或清零 WorldCache 便于视角漫游检视 |

### 6.2 硬件门槛、编译宏与特性标志

核实自 `[UE6] LumenPT.cpp:195-235`：
- **强制编译与运行门槛**：`ERHIFeatureLevel::SM6`、`RHISupportsWaveOperations`、`RHISupportsRayTracing`、`FDataDrivenShaderPlatformInfo::GetSupportsShaderExecutionReordering`、运行时 `GRHIGlobals.RayTracing.SupportsShaders && GRHIGlobals.SupportsShaderExecutionReordering`。
- **固定着色器编译宏**：
  - `RAY_TRACING_USE_SER=1`（激活跨厂商 HitObject SER 管线）
  - `LUMEN_HARDWARE_INLINE_RAYTRACING=1` + `CFLAG_InlineRayTracing`（允许 CS 内联追踪 TLAS 并无需 CHS 提取几何法线）
  - `RANDSEQ_SFC_TEXTURE=1`（绑定空间填充曲线误差扩散随机序列纹理）
  - `USE_LIGHT_FUNCTION_ATLAS=1`、`USE_IES_PROFILE=1`
  - `GGX_BOUNDED_VNDF_SAMPLING`（开启紧致有界 VNDF 采样）
  - `HZB_TRACE_INCLUDE_FULL_RES_DEPTH=1`、`HZB_TRACE_USE_BILINEAR_SAMPLED_DEPTH=1`

### 6.3 源码核实索引

- 硬件门槛与主 Pass 编排：`[UE6] Engine/Source/Runtime/Renderer/Private/LumenPT/LumenPT.cpp:23-259, 617-890`
- WorldCache RDG 管理与 4 步更新：`[UE6] Engine/Source/Runtime/Renderer/Private/LumenPT/LumenPTWorldCache.cpp:15-293`
- 跨厂商 SER 封装与 UE5.10 对比：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTRayTracing.ush:6-99` vs `[UE5.10] Engine/Shaders/Private/LumenPT/LumenPTRayTracing.ush:51-120`
- 空间哈希键、位打包与 4 步探测：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTWorldCache.ush:19-251, 337-512`
- 射线锥足迹、弹射循环与 $\sqrt{\text{Lum}}$ 俄罗斯轮盘：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTInitialSampling.usf:62-68, 120-362`
- Bounded VNDF GGX 与 ClearCoat/Foliage 采样：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTMaterialSampling.ush:15-295`
- 160-bit 蓄水池与分层步进 WRS：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTLightSampler.ush:10-160`
- 12 帧时域累积与随机量化：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTWorldCacheLighting.usf:44-325`
- 路径最终合成与无降噪器验证：`[UE6] Engine/Shaders/Private/LumenPT/LumenPTPathResolve.usf:21-72`、`[UE5.10] Engine/Source/Runtime/Renderer/Private/IndirectLightRendering.cpp:1249, 1342, 2193`
