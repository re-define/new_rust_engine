# `MegaLights` — UE 6.0 随机多光源直接光照、Bloom 历史引导与时空降噪

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 相关模块：[Virtual Shadow Maps](./virtual-shadow-maps.md) · [Lumen](./lumen.md) · [HairStrands & Volumetrics](./atmosphere-volumetrics-hair-water.md) · [PostProcess / TSR](./postprocess-tsr-aces2.md) · NRE 对标：[`render-lighting`](../../modules/render-lighting.md) · [`render-denoise`](../../modules/render-denoise.md)

---

## 1. 模块定位与核心职责

`MegaLights` 隶属 Unreal Engine **Layer 5 光照与渲染层**，位于 `Renderer` 核心模块内（`[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/` 与 `[UE6] Engine/Shaders/Private/MegaLights/`）。它是 UE 的**随机直接光照引擎（Stochastic Direct Lighting）**，旨在打破传统延迟渲染“每盏投射软阴影的动态光都需要独立阴影贴图与屏幕着色 Pass”的 $O(N_{\text{lights}} \cdot N_{\text{pixels}})$ 瓶颈。

### 1.1 核心职责与覆盖介质

MegaLights 将场景内成百上千盏动态局部光源（点光、聚光、纹理矩形面光、IES 分布、Light Function）及可选方向光压缩至**近乎恒定的每像素固定射线预算**（默认 `2×2` 降采样 × 每降采样像素 $M = 4$ 样本 = 等效全分辨率 **1 射线/像素**），统一支持四大渲染表面与介质输入（`EMegaLightsInput`）：
1. **不透明表面（GBuffer / Substrate）**：含复杂多层 Substrate 材质、SSS 次表面透射（反向厚度射线）与第一人称几何特化偏置；
2. **发丝级毛发（HairStrands）**：结合稀疏虚拟体素与 `[UE6]` 体积各向异性散射计算深层毛发透射与着光；
3. **前层半透明（FrontLayerTranslucency）**：支持独立异步计算调度；
4. **体积介质（`FMegaLightsVolume`）**：统一为 `VolumetricFog` 与 2 级联 `TranslucencyLightingVolume`（`TVC_MAX`）提供随机光源直接散射。

### 1.2 `[UE6]` vs `[UE5.10]` 演进增量

逐文件比对 `[UE6]` 与 `[UE5.10]` 源码（C++ 修改 8 文件，Shader 修改 4 文件），确认 UE 6.0 实施了三项关键架构与算法升级：

| 演进维度 | `[UE5.10]` 基线实现 | `[UE6]` 演进实现 | 源码依据 |
| :--- | :--- | :--- | :--- |
| **渲染器模块化扩展与视图配置** | 入口挂靠 `FDeferredShadingSceneRenderer`，配置分散在主渲染器与 ShowFlags | 封装为 `FMegaLightsSceneExtension` + `FMegaLightsSceneRenderer` + `FMegaLightsViewFamilyConfig`，使用 `UE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags, MegaLights, SFG_MegaLights, ...)` 并接入 `Scene->LightSceneData.LightSceneInfoCompact` | `[UE6] MegaLights.h:139-184`、`MegaLightsViewFamilyConfig.cpp`、`MegaLightsRayTracing.cpp:54` |
| **着色器特化常量消除排列爆炸** | `FReferenceMode`、`FDownsampleFactorX`、`FDownsampleFactorY` 作为 `SHADER_PERMUTATION_*` 触发组合排列膨胀 | 升级为 `SHADER_SPECIALIZATION_BOOL("REFERENCE_MODE")` 与 `SHADER_SPECIALIZATION_RANGE_INT("DOWNSAMPLE_FACTOR_X/Y", 1, 2)`，保持运行时零分支开销的同时大幅削减离线着色器变体数量与 PSO 体积 | `[UE6] MegaLightsSampling.cpp:97`、`MegaLightsResolve.cpp:130-135` |
| **体积各向异性毛发散射（`HAIR_VOLUMETRIC_SCATTERING`）** | 仅追踪发丝计数与传统透射掩码 | `HairTransmittanceCS` 引入 `InitHairTraversalSettings(true /*bAnisotropic*/)`、`CountThreshold = 6`（因为 $e^{-(N-1)} < 1\%$）、读取 `PageAttributeTexture` & `HairAlbedoLUTTexture`，内联执行 `ShadowHairVolumetricCollision` / `ComputeHairVolumetricScattering` 并输出 `FPackedHairTransmittanceMask` | `[UE6] MegaLights.usf:244-250, 324-396` |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树

```text
[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/
├── MegaLights.h                        # 公开 API、FMegaLightsVolume、FMegaLightsSceneExtension/Renderer
├── MegaLights.cpp                      # CVar 定义、Tile 分类列表构建与 4 阶段主帧编排
├── MegaLightsInternal.h                # FMegaLightsParameters、ETileType、FrameTemporaries
├── MegaLightsViewFamilyConfig.cpp      # [UE6] 视图族级 MegaLights 配置扩展
├── MegaLightsViewState.h               # 跨帧持久缓冲（Visible/Hidden Hash、降噪历史、深度历史）
├── MegaLightsLightPowerDelta.cpp       # 跨帧光源能量变化率计算（防骤亮光源被历史错误压低）
├── MegaLightsSampling.cpp              # GenerateLightSamplesCS（含 SHADER_SPECIALIZATION_BOOL）、VSM 标记
├── MegaLightsRayTracing.cpp            # FMegaLightsShowFlags、Z-Order 压缩与 VSM/HZB/HWRT 级联调度
├── MegaLightsResolve.cpp               # HairTransmittanceCS、ShadeLightSamplesCS（含特化常量）、Hash 更新
├── MegaLightsDenoising.cpp             # ClearTemporalAccumulationCS、DenoiserTemporalCS、DenoiserSpatialCS
└── MegaLightsVisualize*.cpp            # 光线、可见性哈希与光源复杂度调试可视化

[UE6] Engine/Shaders/Private/MegaLights/
├── MegaLights.ush                      # FLightSample / FLightSampleRay 极限 32-bit 打包、Tile 编码
├── MegaLights.usf                      # Tile 列表构建、InitTileIndirectArgsCS、HairTransmittanceCS ([UE6] 体积散射)
├── MegaLightsVisibility.ush            # 128-bit VisibleLightHash & 64-bit HiddenLightHash 双哈希 Bloom 过滤器
├── MegaLightsLightPowerDelta.usf       # 计算 PrevLightPower / max(LightPower, 0.01)
├── MegaLightsLightTargetPDF.ush        # 分离 BRDF 无阴影贡献与对数感知目标 PDF
├── MegaLightsSampling.{ush,usf}        # 分层 WRS 蓄水池、波前标量化遍历 LightGrid、Ray Merging
├── MegaLightsVSM{Marking,Tracing}.usf  # VSM 虚拟页反标与 VSM 第一级单射线 SMRT
├── MegaLightsRayTracing.{ush,usf}      # ZOrder2D 二级波前压缩与第二级 ClosestHZB 屏幕追踪
├── MegaLightsHardwareRayTracing.usf    # 第三级 Inline/RGS HWRT、RetraceAHS、FarField、SSS 反向厚度射线
├── MegaLightsShading.{ush,usf}         # 随机双线性上采样、萤火虫钳制、ShadingConfidence 与解调
├── MegaLightsVisibleLightHash.usf / MegaLightsFilterVisibleLightHash.usf  # Bloom 写入与 5-tap 十字膨胀
├── MegaLightsDenoiser{.ush,Temporal.usf,Spatial.usf}  # DPV FP16 YCoCg 时域 + 残差早退 Hammersley 空域
└── MegaLightsVolume*.{ush,usf}         # 体积雾与 2 级联半透明体积采样/追踪/着色
```

### 2.2 核心数据结构与极限位布局

全部精确位布局核实自 `[UE6] MegaLights.ush:185-305` 与 `[UE6] MegaLightsVisibility.ush:6-72`：

| 数据结构 | 位宽 / 格式 | 精确位段分布（LSB → MSB） | 工程设计巧思 |
| :--- | :---: | :--- | :--- |
| **`FLightSample`** (`PackLightSample`) | 32-bit (`R32_UINT`) | `[0..14]` `LocalLightIndex` (15b)；`[15]` `bCastVolumetricShadow` (1b)；`[16]` `bGuidedAsVisible` (1b)；`[17..30]` 无符号截断 FP16 `Weight` (14b, `& 0x7FFE`)；`[31]` `bVisible` (1b) | **极限零浪费位压榨**：利用非负权重的 FP16 符号位（bit 31）存 `bVisible`，借用 FP16 尾数最低位（bit 16）存 `bGuidedAsVisible`，单张 `R32_UINT` 存完整样本状态 |
| **`FLightSampleRay`** (`PackLightSampleRay`) | 32-bit (`R32_UINT`) | `[0..14]` 无符号 FP16 `RayDistance` (15b, 上限 `65504.0f`)；`[15]` `bCompleted` (1b)；`[16..21]` `UV.x` 量化 `[0..63]` (6b)；`[22..27]` `UV.y` 量化 `[0..63]` (6b)；`[28]` `bIsFirstPerson` (1b)；`[29]` 保留 (1b)；`[30..31]` `RayType` (2b: `0=DEFAULT, 1=HAIR, 2=TWO_SIDED, 3=TRANSMISSION`) | 在 VSM → HZB → HWRT 级联间原地推进已追踪距离 `RayDistance` 与完成标志 `bCompleted`；6+6 bit `UV` 锁定矩形/球面光源采样点 |
| **`VisibleLightHash`**（每 Tile） | 128-bit (`4×uint`) | `h = XXHash32(LightIndex)`：`DWORD0 = h[0..1]`，`DWORD1 = h[2..3]`，`Bit0 = h[4..8]`，`Bit1 = h[9..13]` | 零动态内存 2-hash Bloom Filter，记录上帧在当前屏幕 Tile 内被证实可见的光源集合 |
| **`HiddenLightHash`**（每 Tile） | 64-bit (`2×uint`) | `h = XXHash32(LightIndex)`：`DWORD0 = h[0]`，`DWORD1 = h[1]`，`Bit0 = h[2..6]`，`Bit1 = h[7..11]` | 经 5-tap 十字膨胀的 2-hash Bloom Filter；若光源同属 `Visible` 与 `Hidden`，精确指示**半影区（Penumbra）** |

---

## 3. 核心算法原理与数学公式

### 3.1 对数感知目标 PDF、Bloom 历史引导与半影光线合并

1. **4-Rooks 降采样与对数感知目标 PDF**：默认 `DownsampleMode = 2`（`2×2` 降采样，可选 `2×1` 棋盘格或 `1×1`），借助共享层 `StochasticLightingUpsample.ush` 的 4-rooks 抖动网格选取代表像素，每降采样像素独立生成 $M = 4$（支持 1/2/4）个样本。对每盏候选光评估未遮挡的分离 BRDF 贡献（含漫反射、高光、IES、Light Function、云影、大气透射率及默认权重 `TransmissionSampleWeight = 0.1` 的次表面透射），构造对数感知目标权重以防止极亮被遮挡光源垄断蓄水池：

$$L_{\text{pre}} = \text{SplitLighting.LightingLuminance} \cdot \text{PreExposure} \cdot \text{IES}$$

$$\hat{p}(x_i) = \log_2\!\left(L_{\text{pre}} \cdot \operatorname{SmoothFalloffMask}(L_{\text{pre}}, w_{\min}) + 1.0\right)$$

2. **128-bit 可见 + 64-bit 隐藏 Bloom 过滤器时空引导（`GuideByHistory`）**：
   - 将当前像素经 `EncodedHistoryScreenCoordTexture` 叠加随机双线性抖动 `(BlueNoiseVec2 - 0.5) * VISIBLE_LIGHT_HASH_TILE_SIZE` 重投影至上一帧 Tile。
   - 若 `IsLightVisible(VisibleLightHashHistory, LightIndex)` 返回 `false`，且结合 `ComputeLightPowerDelta`（跨帧功率比 $r_P = P_{\text{prev}} / \max(P_{\text{cur}}, 0.01)$）估算的上一帧能量 $\text{PrevWeightEstimate} = \text{Lum} \cdot r_P \ge w_{\min}$（排除本帧骤然点亮或增强的新光源），则按比例压低目标权重：

$$\hat{p}_{\text{guided}} = \hat{p} \cdot w_{\text{hidden}}, \qquad w_{\text{hidden}} = \begin{cases} 0.1 & \text{历史有效命中} \\ 0.4 & \text{历史未命中/边缘} \end{cases}$$

   - **方向光配额钳制**：防止强烈太阳光吞噬局部光源预算，方向光目标权重上限约束为 $\max(W_{\text{sum}}, 0.01) \cdot \frac{f}{1 - f}$（默认 `Directional.LightSampleFraction = 0.5`，比值 `1.0`）。
   - **半影探测与光线合并（Ray Merging）**：查询经 5-tap 十字空域膨胀的 64-bit `HiddenLightHashHistory`；若同 Tile 中某光源同时命中 `Visible` 与 `Hidden`，即判定处于半影区。当 `r.MegaLights.MergeRays = true` 且相邻样本选中同一**非半影、非透射**点光源时，将冗余样本置零并标记 `bCompleted = true`，把权重累加回主样本，直接消减重复阴影射线。

3. **分层多样本 WRS 与波前标量化遍历**：为单像素内 $M$ 个蓄水池初始化负相关分层阈值 $\xi_k = (\text{BlueNoiseScalar} + k) / M$（$k \in \{0, \dots, M-1\}$），显著降低多样本撞选同一光源的概率。遍历视锥 LightGrid 时，若整 Wave 落入同一网格单元（`WaveActiveAllTrue(ScalarGridIndex == GridIndex)`）则走标量快路径；否则按 `WaveActiveMin(GridIndex)` 逐格标量化迭代光源列表，避免 VGPR 寄存器溢出。流式蓄水池更新后，样本无偏权重为 $W_k = W_{\text{sum}} / \hat{p}_k$。

### 3.2 Z-Order 二级波前压缩与三级可见性级联

1. **Z-Order 莫顿曲线二次压缩**（`[UE6] MegaLightsRayTracing.usf:134`）：在 `32×32` 线程组内将线性线程号映射为 `ZOrder2D(LinearThreadIndex, log2(THREADGROUP_SIZE))` 莫顿曲线顺序以最大化光线遍历空间连贯性；Wave 内通过 `WavePrefixCountBits(bTraceValid)` 计算局部偏移，每 Wave 仅执行 1 次 LDS 原子加、每线程组仅执行 1 次全局原子加写入 `RWCompactedTraceTexelData`，输出 `NumTracesDiv128/64/32` 与 `DispatchRaysIndirectArgs`。
2. **三级可见性级联（逐级接续 `FLightSampleRay.RayDistance`）**：
   - **L1：Virtual Shadow Maps（`MegaLightsVSMTracing.usf`）**：对标记 `EnabledVSM` 的光源（且已在 `VirtualShadowMapMarkLightSamples` 阶段反标所需虚拟页）执行屏幕光线投射 + 单射线 SMRT；
   - **L2：屏幕空间 ClosestHZB（`MegaLightsRayTracing.usf`）**：全分辨率双线性 HZB 追踪（最多 `50` 步、最大 `100 cm`、深度厚度 `0.005`；无后备时 `0.01`，第一人称几何 `0.2`）。未命中时依然推进 `FLightSampleRay.RayDistance`，使后续 HWRT 从屏幕追踪终点接续而非从表面原点重复求交；
   - **L3：硬件光追 HWRT 与特例通道（`MegaLightsHardwareRayTracing.usf`）**：支持 Inline CS 或 RayGen（含 Alpha-Masked AHS / 双趟 `RetraceAHS`），偏置配置为 `PullbackBias = 1.0`、`NormalBias = 0.1`、`Bias = 1.0`，可选接续 `FarFieldTLAS`、`HAIR_VOXEL_TRACES` 与超出光追半径的 8 步线性 `DISTANT_SCREEN_TRACES`。对于 **SSS 次表面透射（`LIGHT_SAMPLE_RAY_TYPE_TRANSMISSION`）**，从光源方向反向追踪回表面，直接测得穿透厚度：

$$\text{Thickness} = \text{Ray.TMax} - \text{HitT}$$

### 3.3 解调着色、DPV FP16 YCoCg 时域降噪与残差噪声早退空域滤波

1. **解调着色与采样置信度**（`MegaLightsShading.usf`）：借助 `PackedPixelDataTexture` 对降采样样本执行随机双线性上采样，合并同类样本并施加差异化萤火虫上限（可见引导光源 `MaxShadingWeight = 20.0`，隐藏引导光源 `MaxShadingWeightForHiddenLight = 5.0`），并计算当前像素采样置信度：

$$\text{ShadingConfidence} = \frac{1}{M} \sum_{k \in \text{GuidedVisible}} \frac{\text{NumMerged}_k}{W_k}$$

随后将漫反射与高光辐照度分别**除以** `GetDenoisingModulateFactors(Material, NoV)` 完成**解调（Demodulation）**，剥离高频材质反照率与微法线细节后再送入降噪器。

2. **DPV FP16 YCoCg 时域降噪**（`[UE6] MegaLightsDenoiserTemporal.usf:24-175`）：
   - 利用 `DualPixelVectorization.ush`（`half3x2` / `half4x2`）在单个 SIMD Lane 内双像素向量化处理漫反射与高光通道，加载前乘以 `LIGHTING_EXTRA_EXPOSURE = 16.0` 保护 FP16 暗部尾数精度；
   - 在 LDS 中计算 5×5 去四角（21-tap）YCoCg 邻域均值 $M_1$ 与标准差 $\sigma$，并强制包含中心像素 `[min(Min, Center), max(Max, Center)]` 保护细枝与法线细节；
   - Catmull-Rom 或双线性 Gather 重投影历史帧（乘以 `PrevSceneColorPreExposureCorrection`），基于 `MaxConfidenceFrames = 1 / (0.5 * ShadingConfidence)` 构造软钳制放宽系数 $1 + 3 \cdot \operatorname{LinearStep}(4, 2, \text{MaxConfidenceFrames})$；
   - 自适应帧上限 $N_{\max} = \min(\operatorname{lerp}(4, 12, \text{Confidence}), \text{MaxConfidenceFrames})$，以 $\alpha = 1 / N_{\text{acc}}$ 混合并同步更新一阶/二阶亮度矩 $(M_1, M_2)$，输出前叠加 `InterleavedGradientNoise` 随机量化。

3. **残差噪声早退 + 同心圆盘 Hammersley 双边空域滤波**（`[UE6] MegaLightsDenoiserSpatial.usf:356-520`）：
   - 由历史矩求标准差 $\sigma = \sqrt{\max(M_2 - M_1^2, 0)}$；当 `DisocclusionFactor > 0.01`（刚去遮挡的前 2 帧）时切入 5×5 高斯空域矩（漫反射方差缩放 `2.0`，高光 `1.0`）；
   - **协同 TSR 的残差噪声早退准则**：

$$\text{EarlyOut} \iff \begin{cases} \dfrac{\sigma}{\max(M_1, 0.1)} \le 0.2 & \text{DisocclusionFactor} > 0.01 \\[8pt] \dfrac{\sigma}{\max(M_1, 0.1)} \le 0.5 \;\land\; \sigma_{\text{HistoryConfidence}} \le 0.15 & \text{稳态帧} \end{cases}$$

     当残差噪声低于阈值时**直接跳过全部空域采样**，既省去昂贵的邻域纹理带宽，又保留锐利细节交由下游 [TSR](./postprocess-tsr-aces2.md) 吸收。
   - 未早退像素使用 `2×2` 相干随机种子在半径 `8 px` 的同心圆盘上执行 $N = \operatorname{lerp}(4, 8, \text{DisocclusionFactor})$ 次 `Hammersley16` 采样，结合平面深度、法线/高光波瓣角与亮度双边权重滤波：

$$w_{\text{depth}} = 2^{-10000\,(\Delta_{\text{plane}} / z)^2}, \qquad w_{\text{normal,diff}} = 1 - \operatorname{sat}(\theta), \qquad w_{\text{normal,spec}} = 1 - \operatorname{sat}\!\left(\frac{\theta}{\theta_{\text{lobe}}}\right), \qquad w_{\text{luma}} = 2^{-|\Delta L| / \max(\sigma, 0.001)}$$

   - 滤波完毕后乘回 `Factors.Diffuse` / `Factors.Specular` 完成**重调制（Remodulation）**，叠加至 `RWSceneColor`。

---

## 4. 运行逻辑与执行流

### 4.1 四阶段端到端 RDG 执行拓扑

```mermaid
flowchart TD
    S1["1. CreateMegaLightsFrameTemporaries\nSetupStageOne + ComputeLightPowerDelta (跨帧功率比)"] --> Vol["[可选 AsyncCompute] DispatchAsyncMegaLightsVolumePasses\nVolumetricFog + 2 级联 TranslucencyVolume 随机光照"]
    S1 --> S2["2. GenerateMegaLightsSamples (可 AsyncCompute)\nStochasticLighting Tile 分类 (Simple/Single/Complex/Rect/FastClear)\n-> GenerateLightSamplesCS (分层 WRS + 128b/64b Bloom 引导 + Ray Merge)\n-> VirtualShadowMapMarkLightSamples (反标 VSM 虚拟页)"]
    S2 --> Cmp["3a. CompactLightSampleTracesCS\n32x32 ZOrder2D 莫顿曲线二级波前压缩"]
    Cmp --> L1["3b. L1: VirtualShadowMapTraceLightSamplesCS (VSM 单射线 SMRT)"]
    L1 --> L2["3c. L2: ScreenSpaceRayTraceLightSamplesCS (ClosestHZB 50步/100cm, 推进 RayDistance)"]
    L2 --> L3["3d. L3: HardwareRayTraceLightSamplesCS\n(Inline CS / RGS + RetraceAHS + FarField + HairVoxel + SSS 反向厚度射线)"]
    L3 --> Hair["4a. HairTransmittanceCS ([UE6] HAIR_VOLUMETRIC_SCATTERING 各向异性体素散射)"]
    L3 --> Shade["4b. ShadeLightSamplesCS (SHADER_SPECIALIZATION 降采样因子\n随机双线性上采样 + ShadingConfidence + 解调)"]
    Hair --> Shade
    Shade --> Hash["4c. VisibleLightHashCS -> FilterVisibleLightHashCS (5-tap 十字膨胀 64b HiddenHash)"]
    Shade --> Temp["4d. DenoiserTemporalCS (DPV FP16 21-tap YCoCg 邻域 + 历史矩更新)"]
    Temp --> Spat["4e. DenoiserSpatialCS (残差噪声早退 -> Hammersley 双边滤波 -> 重调制写入 RWSceneColor)"]
```

### 4.2 跨帧 Bloom 历史引导与功率突变保护闭环

```mermaid
sequenceDiagram
    autonumber
    participant LPD as ComputeLightPowerDeltaCS
    participant Gen as GenerateLightSamplesCS
    participant Trace as VSM/HZB/HWRT Cascade
    participant Shade as ShadeLightSamplesCS
    participant Hash as VisibleLightHashCS + FilterCS

    LPD->>Gen: 提供每盏光 PrevPower / max(CurPower, 0.01)
    Hash-->>Gen: 跨帧读入上帧 128b VisibleHash & 64b 膨胀 HiddenHash
    Gen->>Gen: 重投影至上帧 Tile 压低历史不可见光源权重 (x0.1 或 x0.4) 并合并非半影同光射线
    Gen->>Trace: 输出紧凑 FLightSample + FLightSampleRay
    Trace->>Shade: 回写 bVisible / bCompleted / SSS Thickness
    Shade->>Hash: 统计本帧每个 Tile 真实可见与被遮挡光源集合
    Hash->>Hash: 写入新 128b VisibleHash 与 64b HiddenHash 并执行 5-tap 十字膨胀
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 所属模块 `.Build.cs` 真实依赖

`MegaLights` 编译在 `Renderer` 运行时模块内（核实自 `[UE5.10] Engine/Source/Runtime/Renderer/Renderer.Build.cs`）：

| 依赖类别 | 模块列表 |
| :--- | :--- |
| **`PublicDependencyModuleNames`** | `Core`、`Engine` |
| **`PrivateDependencyModuleNames`** | `TargetPlatform`、`GeometryCore`、`NaniteUtilities`、`CoreUObject`、`ApplicationCore`、`RenderCore`、`ImageWriteQueue`、`RHI`、`MaterialShaderQualitySettings`、`StateStream`、`TraceLog` |
| **`DynamicallyLoadedModuleNames`** | `HeadMountedDisplay`、`EyeTracker` |

### 5.2 上游生产者与下游消费者契约

| 方向 | 关联模块 | 交互契约 |
| :--- | :--- | :--- |
| **上游几何与材质** | BasePass / [Nanite](./nanite.md) / [Substrate](./substrate.md) / [HairStrands](./atmosphere-volumetrics-hair-water.md) | 消费 `SceneDepth`、`ClosestHZB`、`Velocity`、GBuffer / Substrate、`HairStrands` 节点缓冲与稀疏虚拟体素页（含 `[UE6]` `PageAttributeTexture`、`HairAlbedoLUTTexture`、`HairVolumetricCollisionTexture`）、`FrontLayerTranslucencyData` |
| **上游光源与阴影** | `LightGrid` / `LightFunctionAtlas` / [Virtual Shadow Maps](./virtual-shadow-maps.md) / `RayTracingScene` | 消费 `Scene->LightSceneData.LightSceneInfoCompact`、LightGrid、`TLAS` / `FarFieldTLAS`、`ShadowMaskBits`；反标 `FVirtualShadowMapArray` 所需物理页 |
| **共享随机层** | `StochasticLighting`（与 [Lumen](./lumen.md) 共享） | 复用 Tile 分类、4-rooks 采样坐标映射与 `EncodedHistoryScreenCoordTexture` / `PackedPixelDataTexture` |
| **下游消费者** | [VolumetricFog](./atmosphere-volumetrics-hair-water.md) / 半透明 / [PostProcess (TSR)](./postprocess-tsr-aces2.md) | `FMegaLightsVolume` 输出 `Texture` 与 `TranslucencyAmbient/Directional[TVC_MAX]` 供体积雾与半透明着色；不透明/毛发结果写入 HDR `RWSceneColor`，残余高频噪声交由 TSR 收敛 |

### 5.3 跨线程与多队列同步边界

1. **RT 与场景扩展生命周期**：`FMegaLightsSceneExtension` 随 `FScene` 创建，每帧为延迟渲染器实例化 `FMegaLightsSceneRenderer`，配合 `FMegaLightsViewFamilyConfig` 隔离视图族级开关；跨帧历史资源（`VisibleLightHashHistory`、`HiddenLightHashHistory`、降噪历史颜色/矩/深度与上一帧光源功率缓冲）持久存储在 `FSceneViewState` 中。
2. **AsyncCompute 多队列并发边界**：
   - `MegaLights::VolumeUseAsyncCompute`、`GenerateSamplesUseAsyncCompute`、`ShouldFrontLayerTranslucencyUseAsyncCompute` 三个独立开关允许体积光追踪、不透明样本生成与前层半透明光照以 `ERDGPassFlags::AsyncCompute` 卸载至异步计算队列，与主图形队列的 VSM 阴影绘制或几何 Pass 并行执行。
   - **关键同步点（RDG Fence）**：① `GenerateMegaLightsSamples` 产出 VSM 页标记前需向主队列的 VSM 渲染交接；② `RenderMegaLights` 追踪与降噪消费 `ClosestHZB` 与 `VSM` 物理页图集，最终在 `DenoiserSpatialCS` 写入 `RWSceneColor` 时与主图形队列严格同步。

> **NewRustEngine 对标入口**：NRE 中随机多光源采样与时空降噪演进路径见 [`render-lighting`](../../modules/render-lighting.md) 与 [`render-denoise`](../../modules/render-denoise.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（核实自 `[UE6] MegaLights.cpp` 等源码）

| CVar 名称 | 默认值 | 标志 / 范围 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.MegaLights.Supported` / `.EnableForProject` / `.Allowed` | `true` / `0` / `1` | ReadOnly / RT / Scalability | 项目编译支持、默认启用开关与设备档位开关 |
| `r.MegaLights.DownsampleMode` | `2` (`2×2`) | `0=1×1, 1=2×1, 2=2×2` | 采样与光线追踪降采样模式 |
| `r.MegaLights.NumSamplesPerPixel` | `4` | `1, 2, 4` | 每降采样像素生成的独立光源样本数（默认等效 1 ray/全分像素） |
| `r.MegaLights.LightingDataFormat` | `0` (`R11G11B10F`) | `0/1/2` | 中间光照纹理格式（`1`=FP16 RGBA，`2`=FP32 RGBA） |
| `r.MegaLights.GuideByHistory` | `true` | Scalability | 启用 128-bit 可见 + 64-bit 隐藏 Bloom 过滤器时空引导 |
| `r.MegaLights.WaveOps` | `true` | Scalability | 启用波前标量化遍历 LightGrid 与 Wave 级压缩 |
| `r.MegaLights.FastClear` / `.HairStrands.FastClear` | `false` / `true` | RT | 利用 `MegaLightsTileBitmask` 跳过空白瓦片并仅清理边界 |
| `r.MegaLights.TexturedRectLights` / `.LightFunctions` / `.IESProfiles` | `1` / `1` / `1` | Scalability | 控制矩形面光贴图、Light Function Atlas 与 IES 配置文件 |
| `r.MegaLights.Transmission` / `.Transmission.SampleWeight` | `true` / `0.1` | Scalability | 开启 SSS 反向厚度射线与采样预估透射权重 |
| `r.MegaLights.DirectionalLights` | `0` | Scalability | 是否将方向光纳入 MegaLights 随机采样（含 0.5 配额上限） |
| `r.MegaLights.Volume` / `.TranslucencyVolume` | — | Scalability | 控制体积雾与 2 级联半透明体积的随机直接光照 |

### 6.2 关键编译宏与 `[UE6]` 着色器特化特性

- **UE 6.0 管线特化常量**（`[UE6] MegaLightsSampling.cpp:97`、`MegaLightsResolve.cpp:130-135`）：
  - `SHADER_SPECIALIZATION_BOOL("REFERENCE_MODE")`
  - `SHADER_SPECIALIZATION_RANGE_INT("DOWNSAMPLE_FACTOR_X", 1, 2)` / `SHADER_SPECIALIZATION_RANGE_INT("DOWNSAMPLE_FACTOR_Y", 1, 2)`
- **UE 6.0 模块化 ShowFlags**（`[UE6] MegaLightsRayTracing.cpp:54`）：`UE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags, MegaLights, SFG_MegaLights, MEGA_LIGHTS_SHOW_FLAGS)`
- **UE 6.0 毛发体积散射宏**（`[UE6] MegaLights.usf:244-395`）：`HAIR_VOLUMETRIC_SCATTERING`、`HAIR_VOLUMETRIC_SCATTERING_REFERENCE`、`USE_HAIR_COMPLEX_TRANSMITTANCE`
- **降噪与 Substrate 编译控制**：`LIGHTING_EXTRA_EXPOSURE = 16.0`、`PLATFORM_SUPPORTS_REAL_TYPES`（启用原生 `half4x2` DPV）、`USE_HISTORY_SPATIAL_VARIANCE`、`ALLOW_SSS_MATERIAL_CHECKERBOARD_OVERRIDE`

### 6.3 源码核实索引

- 模块化扩展与渲染器声明：`[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/{MegaLights.h:44-184, MegaLightsViewFamilyConfig.cpp}`
- 核心 CVar 与 Tile 分类调度：`[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp:26-220, 1097-1110`
- 特化常量与 ShowFlags 定义：`[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/{MegaLightsSampling.cpp:61-142, MegaLightsResolve.cpp:130-150, MegaLightsRayTracing.cpp:54}`
- 32-bit 样本与射线位布局：`[UE6] Engine/Shaders/Private/MegaLights/MegaLights.ush:185-305`
- 128b/64b Bloom 过滤器位操作：`[UE6] Engine/Shaders/Private/MegaLights/MegaLightsVisibility.ush:6-72`
- UE6 体积各向异性毛发散射与 Z-Order 压缩：`[UE6] Engine/Shaders/Private/MegaLights/{MegaLights.usf:129, 218-399, MegaLightsRayTracing.usf:134}`
- DPV FP16 YCoCg 时域与残差早退空域降噪：`[UE6] Engine/Shaders/Private/MegaLights/{MegaLightsDenoiserTemporal.usf:22-176, MegaLightsDenoiserSpatial.usf:350-520}`
