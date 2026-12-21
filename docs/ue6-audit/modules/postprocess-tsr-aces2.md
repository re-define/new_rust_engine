# `PostProcess` — TSR 11 阶段时域超分、直方图/双边网格曝光、Bloom 与 ACES 2.0 色彩管线

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 相关模块：[LumenPT](./lumen-pt.md) · [Lumen](./lumen.md) · [MegaLights](./megalights.md) · [RenderCore / RDG](./rendercore-rdg.md) · NRE 对标：[`render-post`](../../modules/render-post.md) · [`render-ngx`](../../modules/render-ngx.md)

---

## 1. 模块定位与核心职责

`PostProcess` 隶属 Unreal Engine **Layer 5 光照与后处理终结层**，源码位于 `[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/` 及 `Engine/Shaders/Private/{TemporalSuperResolution/, ACES/, PostProcess*.usf}`。它承接所有延迟/正向光照、体积介质、毛发与半透明渲染产出的全动态范围线性 HDR `SceneColor`，负责将其稳定重建、测光、光学散射并感知映射到目标显示设备的 SDR/HDR 信号：

1. **TSR（Temporal Super Resolution）**：一体化亚像素时域抗锯齿与超分辨率重建引擎，承担三大关键职责——① 从低原生渲染比例（50%–75% Screen Percentage）高保真重建至输出分辨率（支持 `200%` 奈奎斯特历史超采）；② 吸收上游 [MegaLights](./megalights.md)（残差噪声早退）、[Lumen](./lumen.md) 与 [LumenPT](./lumen-pt.md)（零独立降噪器）刻意留存的亚像素高频随机噪声；③ 通过闪烁/摩尔纹追踪、细几何检测与历史复活在鬼影与闪烁之间取得最优平衡。
2. **Auto Exposure & Local Exposure**：64-bin $\log_2$ 亮度直方图百分位裁剪 + 混合线性/指数眼部适应，搭配 32 层 3D 双边网格（或拉普拉斯金字塔曝光融合）实现大光比场景保边局部对比度压缩，并将曝光结果作为 `View.PreExposure` 回馈下一帧全管线光照缓冲防 FP16 溢出。
3. **Bloom**：提供面向性能的 6 级可分离高斯金字塔路径与面向影视光学写实的异步计算 GPU FFT 频域卷积路径（支持核频域缓存与能量中心自动调查校准）。
4. **Color Grading & Tone Mapping（Filmic / ACES 1.3 / ACES 2.0）**：在 `32³`（或内部 `64³`）3D LUT 上完成色彩分级与色调映射预烘焙，原生集成 **UE Filmic**、**ACES 1.3** 与新一代感知色彩外貌模型 **ACES 2.0（Hellwig2022 CAM16 + Michaelis-Menten + 360 槽位色域边界压缩）**；**源码核实未内置 AgX**。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树

```text
[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/
├── TemporalSuperResolution.cpp             # TSR 11 阶段全链路编排与 CVar 定义（3924 行）
├── TemporalAA.{h,cpp}                      # 传统 TAA 兼容路径与共享时域上采样接口
├── PostProcessEyeAdaptation.{h,cpp}        # 64-bin 直方图、Basic/Manual 测光、PreExposure 管理
├── PostProcessLocalExposure.{h,cpp}        # 32 层 3D 双边网格 + Exposure Fusion 拉普拉斯金字塔
├── PostProcessBloomSetup.{h,cpp}           # Bloom 软阈值提取与 6 级可分离高斯金字塔
├── PostProcessFFTBloom.{h,cpp}             # GPU FFT 物理光晕核缓存、能量调查与异步频域卷积
├── PostProcessCombineLUTs.{h,cpp}          # 32³/64³ 3D LUT 预烘焙（支持 AsyncCompute 与按需脏更新）
└── PostProcessTonemap.{h,cpp}              # 最终全屏 TonemapPS（Bloom/暗角/色差/Halton 胶片颗粒）

[UE5.10] Engine/Shaders/Private/
├── TemporalSuperResolution/
│   ├── TSRCommon.ush                       # 共享结构、DPV 映射与历史元数据编码
│   ├── TSRColorSpace.ush                   # GCS (x/(x+0.17)) 与 SMCS (g^2) 双感知色彩空间
│   ├── TSRKernels.ush                      # Stubbe 5-tap Catmull-Rom 与四次多项式重建核
│   ├── TSRMeasureFlickeringLuma.usf        # Pass 1: GCS/SMCS 摩尔纹与闪烁总变差追踪
│   ├── TSRMeasureCoverage.usf              # Pass 2: 细几何覆盖度测量
│   ├── TSRClearPrevTextures.usf            # Pass 3: 首帧/切镜历史清零
│   ├── TSRDilateVelocity.usf / TSRReprojectionField.ush  # Pass 4: 速度膨胀、边界与重投影雅可比场
│   ├── TSRDecimateHistory.usf              # Pass 5: 降采样历史引导
│   ├── TSRDetectThinGeometry.usf           # Pass 6: 3×3 横/竖/对角细边与孔洞权重提取
│   ├── TSRWeightRelaxation.usf             # Pass 7: 细几何权重松弛平滑
│   ├── TSRRejectShading.usf                # Pass 8: 双帧拒绝、History Resurrection 与视差掩码
│   ├── TSRSpatialAntiAliasing.{usf,ush}    # Pass 9: 去遮挡/拒绝像素边缘 TV 空域抗锯齿
│   ├── TSRUpdateHistory.usf                # Pass 10: DPV FP16 历史更新与重采样合成
│   └── TSRResolveHistory.usf               # Pass 11: 随机量化与 Wave 蝶形 Mip1/2/3 生成
├── PostProcessHistogramCommon.ush / PostProcessHistogram.usf / PostProcessEyeAdaptation.usf
├── PostProcessLocalExposure.usf / PostProcessBloom.usf / TonemapCommon.ush / PostProcessCombineLUTsInner.usf
└── ACES/
    ├── ACES_v1.3.ush                       # ACES 1.3 参考分段样条与高饱和蓝色域压缩
    ├── ACESTonescale.ush                   # ACES 2.0 Michaelis-Menten 前向/逆向色调曲线
    ├── ACESOutputTransform.ush             # ACES 2.0 Hellwig2022 CAM16 JMh 与 360 槽位色域边界映射
    └── ACESCommon.ush / ACESDisplayEncoding.ush / ACESUtilities.ush
```

### 2.2 核心 GPU 资源与内存编码布局

| 子系统 | 核心 GPU 资源 / 结构 | 格式 / 尺寸与工程设计 |
| :--- | :--- | :--- |
| **TSR 历史与 DPV 寄存器** | `TSR.History.ColorArray`、`TSR.History.Metadata`、`TSR.History.Guide`、`TSR.Flickering.Luminance` | 默认 `r.TSR.History.R11G11B10 = 1` 省去 50% 带宽（`ScreenPercentage=200` 降采样额外等效 +2 bit 精度）；`Metadata` 编码样本数上限 `32.0`（默认 `16.0`）；`UpdateHistory` 用 `tsr_half4x2` / `tsr_half3x2` 经 `Map8x8Tile2x2LaneDPV` 单 Lane 双像素处理 |
| **TSR 历史复活快照** | `PersistentFrame` 快照池 | 由 `r.TSR.Resurrection.PersistentFrameCount = 2` 与 `PersistentFrameInterval = 31` 帧间隔周期性记录历史帧，供短暂遮挡物移开后直接复活背景历史 |
| **自动曝光 & 局部曝光** | 64-bin `HistogramTexture`、`RWEyeAdaptationBuffer` (`StructuredBuffer<float4>`)、`LumBilateralGrid` (`Texture3D`) | `HISTOGRAM_SIZE = 64` 对数亮度桶；`EyeAdaptationBuffer[0]` 持久化存 `(ExposureScale, Log2AvgLum, ..., MiddleGrey)`；双边网格深度 `BILATERAL_GRID_DEPTH = 32` 存 `(ScreenX, ScreenY, LogLum)` 加权亮度均值 |
| **Bloom 金字塔 & FFT** | `Bloom1..Bloom6`、`KernelCenterCoordBuffer`、`SurveyOutput`、频域缓存核 | 高斯路径 6 级降采样链；FFT 路径通过 `r.Bloom.CacheKernel = 1` 跨帧缓存频域 PSF，配合核中心与最大散射离散度调查缓冲校准能量守恒 |
| **3D LUT & ACES 2.0 查表** | `CombineLUTs` (`32³` 3D 纹理) / `CombineLUTs_Inner` (`64³`)、`reach_table` / `gamut_table` / `gamma_table` | 每帧仅在 `32³` LUT 节点上求值完整 ACES 2.0 CAM16 数学（参数未变且 `UpdateEveryFrame=0` 时直接复用缓存），全屏 `TonemapPS` 仅需 1 次硬件三线性采样；ACES 2.0 色相边界表含 `tableSize = 360 + 2` 环绕槽位 |

---

## 3. 核心算法原理与数学公式

### 3.1 TSR：Halton 抖动、GCS/SMCS 感知空间与四次多项式重建核

1. **Halton(2,3) 亚像素抖动与量化自动 Mip 偏置**（`[UE5.10] SceneVisibility.cpp:5393-5410`）：在帧可见性阶段对投影矩阵施加零均值亚像素抖动，并同步下调材质纹理 Mip 偏置以在低原生分辨率下保持纹理锐度（量化至 $[-4, 4]$ 防 SamplerState 膨胀）：

$$\Delta x = \operatorname{Halton}(i + 1,\, 2) - 0.5, \qquad \Delta y = \operatorname{Halton}(i + 1,\, 3) - 0.5$$

$$\text{MipBias} = \operatorname{clamp}\!\left(\max\!\left(-\max\!\left(-\log_2(f_{\text{res}}),\, 0\right) + \text{Offset},\; \text{MipBias}_{\min}\right),\; -4.0,\; 4.0\right)$$

2. **双感知测量色彩空间**（核实自 `[UE5.10] TSRColorSpace.ush:30-79`）：为近似色调映射响应同时保留 Bloom 所需高光精度，TSR 定义两个极低 ALU 成本的感知空间（常量 $k_{\text{GCS}} = 0.17$）：

$$g(x) = \text{LinearToGCS}(x) = \frac{x}{x + 0.17}, \qquad s(g) = \text{GCSToSMCS}(g) = g^2 = \left(\frac{x}{x + 0.17}\right)^2$$

   其中 `GCS` 用于编码 `TSR.History.Guide`（类似 Gamma 分布均匀分配 UNORM 暗部量化误差），`SMCS` 用于 `RejectShading` 邻域差异与摩尔纹总变差度量，仅需一次乘法即可由 GCS 转换至 SMCS。
3. **Stubbe 5-tap Catmull-Rom 与四次多项式输入重建核**（核实自 `[UE5.10] TSRKernels.ush:410-457`）：
   - 历史帧采样采用 **Stubbe 5-tap 双三次 Catmull-Rom** 替代传统 9-tap/16-tap 卷积，显著降低高频历史带宽，同时叠加 `DilateVelocity` 构建的 **Reprojection Field 雅可比缩放修正**（`ReprojectionUpscaleCorrection`）补偿旋转与缩放形变；
   - 输入帧采用自适应 5 样本核，其权重函数 `ComputeSampleWeigth` 以零三角函数开销的四次多项式精确逼近 Lanczos 主瓣：

$$x^2 = \operatorname{sat}\!\left(u^2\,\|\Delta p\|^2\right), \qquad W(x) = \operatorname{sat}\!\left(0.9\,x^4 - 1.9\,x^2 + 1.0 + w_{\min}\right)$$

   运动锐度上限由 $1 - \text{Amp}\cdot \operatorname{sat}(\text{Vel}\cdot \text{InvSpeed})$ 约束；末尾通过 `QuantizeForFloatRenderTarget` 消除 R11G11B10F 色带，并利用 `WaveBroadcast` 零 LDS 同步开销蝶形生成 Mip1/2/3 历史金字塔。

### 3.2 自动曝光（64-bin 混合线性/指数适应）与双边网格局部曝光

核实自 `[UE5.10] PostProcessEyeAdaptation.cpp:90-118`、`PostProcessHistogramCommon.ush:53-88` 与 `PostProcessLocalExposure.usf:27-77`：

1. **64-bin 对数亮度直方图与百分位裁剪**：线性像素亮度 $L = \max(\mathbf{c}\cdot \mathbf{w}_{\text{lum}}, L_{\min})$ 映射至连续桶位置 $\text{Pos} = \log_2(L)\cdot \text{Scale} + \text{Bias}$，跨越相邻两桶按线性比例拆分贡献（纯黑像素受 `r.EyeAdaptation.BlackHistogramBucketInfluence = 0.0` 默认剔除）。裁剪 `ExposureLowPercent` 以下暗部与 `ExposureHighPercent` 以上高亮离群像素后求加权均值 `AvgLum`，目标曝光 $E_{\text{target}} = \text{Clamp}(\text{AvgLum}) / 0.18$ 叠加 EV100 补偿曲线 LUT。
2. **混合线性/指数眼部适应**（`ComputeEyeAdaptation`）：在 $\log_2$ 曝光空间计算目标差值 $\Delta = \log_2 E_{\text{target}} - \log_2 E_{t-1}$。当 $|\Delta| > d_{\text{start}}$（默认 `r.EyeAdaptation.ExponentialTransitionDistance = 1.5` F-stops）时以恒速线性步进防止剧烈跳变前期过猛；进入阈值内后平滑切入指数渐近收敛（区分变亮/变暗独立速度 $v$ 与倍率 $M$）：

$$\log_2 E_t = \begin{cases} \log_2 E_{t-1} + \operatorname{sign}(\Delta)\,\Delta t \cdot v & |\Delta| > d_{\text{start}} \\[6pt] \log_2 E_{t-1} + \Delta \cdot \left(1 - 2^{-\Delta t \cdot v}\right) M & |\Delta| \le d_{\text{start}} \end{cases}$$

3. **32 层双边网格局部曝光分解**：`SetupLogLuminanceCS` 输出去除 PreExposure 的 $\log_2 L$，写入 32 深度切片的 3D `LumBilateralGrid` 并过滤平滑基频 `BaseLogLum`；`ApplyLocalExposureCS` 依据中灰锚点 $\log_2(0.18 \cdot \text{GreyMult} \cdot \text{Comp})$ 拆分高频细节 $\Delta_{\text{detail}} = \log_2 L - \text{BaseLogLum}$，仅对高光/阴影基频施加对比度缩放后重组细节，保留微对比度同时压平大光比。另可选多曝光 **Exposure Fusion**（拉普拉斯金字塔层数默认 `16`，高斯曝光权重 $w = 2^{-(V - 0.5)^2 / (2 \cdot 0.2^2)}$）。

### 3.3 Bloom：软阈值提取、6 级高斯金字塔与 FFT 卷积

核实自 `[UE5.10] PostProcessBloomSetup.cpp`、`PostProcessBloom.usf` 与 `PostProcessFFTBloom.cpp`：
1. **局部曝光感知软阈值提取（`BloomSetupCS/PS`）**：斜率 `0.5` 的线性软膝提取超阈值能量，杜绝阈值边界闪烁：

$$\text{BloomAmount} = \operatorname{sat}\!\left(\left(\text{Lum} \cdot \text{ExposureScale} - \text{BloomThreshold}\right) \cdot 0.5\right)$$

2. **6 级可分离高斯金字塔**：沿 `SceneDownsampleChain` 逐级生成 `Bloom1..Bloom6`，分别执行水平/垂直可分离高斯卷积并自底向上加权合成，支持 `r.GaussianBloom.Cross` 调谐中心尖峰实现变形宽银幕或十字星芒。
3. **物理 PSF FFT 频域卷积**：`FBloomFindKernelCenterCS` → `FBloomSurveyMaxScatterDispersionCS` → `FBloomSurveyKernelCenterEnergyCS` 校准物理光晕核中心与能量归一化后，经 `GPUFastFourierTransform` 在频域执行复数相乘与逆变换，以 $O(N \log N)$ 复杂度实现全屏任意大半径精确光学眩光。

### 3.4 色调映射：Filmic / ACES 1.3 vs ACES 2.0（源码核实无 AgX）

核实自 `[UE5.10] PostProcessCombineLUTs.cpp:74-91`、`ACES/ACESTonescale.ush:29-96` 与 `ACES/ACESOutputTransform.ush:17-200`：

1. **UE 默认 Filmic（`r.LUT.TonemappingMethod = 0`）**：基于 ACES 1.x 工程拟合——AP0 空间 RRT Glow（`GAIN=0.05, MID=0.08`）与红光修正（`SCALE=0.82, PIVOT=0.03, WIDTH=135`）→ AP1 → 映射前去饱和 `0.96` → 在 $\log_{10}$ 亮度空间执行锚定 `0.18 -> 0.18` 的分段 Logistic 趾/直/肩曲线（默认 `Slope=0.91, Toe=0.53, Shoulder=0.23, BlackClip=0, WhiteClip=0.035`）→ 映射后去饱和 `0.93`（SDR 默认 sRGB EOTF）。
2. **ACES 1.3（`ACES/ACES_v1.3.ush`）**：在参考分段样条 `outputTransform` 前注入 ACES 1.3 `compressColor` 色域压缩，修复高饱和蓝色光源映射偏紫。
3. **ACES 2.0（`urn:ampas:aces:transformId:v2.0:Lib.Academy.OutputTransform.a2.v1`）**：完整实现新一代面向宽色域与 HDR 峰值亮度（100–10000 nits）的感知输出变换：
   - **正向 Hellwig2022 CAM16 $JMh$ 色彩外貌模型**：固定参考观察条件 $L_A = 100$、$Y_b = 20$、`surround = (0.9, 0.59, 0.9)`，计算亮度适应因子 $F_L$，经 `XYZ_2_CAM16_MAT` 变换后执行适应后非线性压缩响应：

$$c' = \frac{400\,\operatorname{sign}(c)\,\left(F_L |c| / 100\right)^{0.42}}{27.13 + \left(F_L |c| / 100\right)^{0.42}}$$

     由此计算感知明度 $J = 100 (A / A_w)^{c_{\text{sur}} z}$、感知色度 $M = 43\,N_c \sqrt{a^2 + b^2}$ 与色相角 $h \in [0^\circ, 360^\circ)$。
   - **Michaelis-Menten 感知色调映射曲线（`tonescale_fwd`）**：参考白 $n_r = 100\text{ nits}$、对比度 $g = 1.15$、18% 灰输出 $c_d = 10.013\text{ nits}$、眩光补偿 $t_1 = 0.04$、高光顶限随显示器峰值亮度 $n$ 对数插值 $r_{\text{hit}} = 128 + (896 - 128)\frac{\ln(n/100)}{\ln(100)}$，输出物理显示亮度 $Y_{\text{out}}$（$\text{cd/m}^2$）：

$$f(x) = m_2 \left(\frac{\max(0,\, x)}{x + s_2}\right)^{g}, \qquad Y_{\text{out}} = n_r \cdot \frac{f^2}{f + t_1}$$

   - **平滑色度压缩与 360 槽位色域边界投影**：在 $JMh$ 空间施加色度压缩（`compressionThreshold = 0.75`、`smoothCusps = 0.12`、`smoothM = 0.27`），查表 360 槽位 `reach_table` / `gamut_table` / `gamma_table` 沿聚焦方向平滑映射至目标显示器色域边界，再经逆 Hellwig2022 变换输出目标显示 RGB（默认 SDR 逆 EOTF 为 BT.1886 以对齐 Rec.2100 HDR）。
4. **源码核实声明：无 AgX**：对 `[UE5.10] Engine/Shaders/Private/` 与 `Engine/Source/Runtime/Renderer/Private/PostProcess/` 全量递归检索 `\bAgX\b`，匹配计数严格为 **0**。确认 UE 5.10 内置色调映射体系仅包含 **UE Filmic、ACES 1.3 与 ACES 2.0**，不含 AgX。

---

## 4. 运行逻辑与执行流

### 4.1 TSR 11 阶段完整执行流

```mermaid
flowchart LR
    In["原生分辨率 HDR SceneColor\n+ SceneDepth + Velocity\n(含 Halton 2,3 抖动)"] --> P1["1. MeasureFlickeringLuma\n(GCS/SMCS 摩尔纹总变差追踪)"]
    P1 --> P2["2. MeasureThinGeometryCoverage\n(细几何覆盖度量)"]
    P2 --> P3["3. ClearPrevTextures\n(首帧/切镜清零)"]
    P3 --> P4["4. DilateVelocity\n(Reprojection Field + 边界 + 雅可比)"]
    P4 --> P5["5. DecimateHistory\n(降采样历史引导)"]
    P5 --> P6["6. DetectThinGeometry\n(3x3 横/竖/斜细边与孔洞权重)"]
    P6 --> P7["7. WeightRelaxation\n(细几何权重松弛平滑)"]
    P7 --> P8["8. RejectShading\n(双帧拒绝 + History Resurrection\n+ 视差去遮挡位掩码)"]
    P8 --> P9["9. SpatialAntiAliasing\n(被拒绝/去遮挡像素 TV 边缘 AA)"]
    P9 --> P10["10. UpdateHistory\n(DPV FP16: Stubbe 5-tap Catmull-Rom\n+ 四次多项式输入核)"]
    P10 --> P11["11. ResolveHistory\n(随机量化 + Wave 蝶形 Mip1/2/3)"]
    P11 --> Out["输出高分辨率稳定 HDR SceneColor"]
```

### 4.2 后处理全链路与异步队列并发拓扑

```mermaid
flowchart TD
    TSR["TSR 输出高分辨率 HDR SceneColor"] --> Hist["64-bin Log2 直方图统计\n-> EyeAdaptationCS (混合线性/指数)"]
    TSR --> LocalExp["LocalExposure\nSetupLogLuminanceCS -> 32层 3D 双边网格"]
    Hist --> EyeBuf["持久化 RWEyeAdaptationBuffer"]
    EyeBuf -. "下一帧 View.PreExposure 反馈" .-> PrevFrame["下一帧全链路光照/Lumen/MegaLights 精度缩放"]

    TSR --> BloomSetup["BloomSetupCS/PS (局部曝光感知软阈值)"]
    EyeBuf --> BloomSetup
    LocalExp --> BloomSetup
    BloomSetup --> BloomBranch{"Bloom 模式"}
    BloomBranch -->|"性能默认"| Gauss["6 级可分离 Gaussian 金字塔 (Bloom1..6)"]
    BloomBranch -->|"影视物理 (r.Bloom.AsyncCompute=1)"| FFT["AsyncCompute GPU FFT 频域卷积\n(缓存频域 PSF + 核中心能量调查)"]

    LUT["CombineLUTs (r.LUT.AsyncCompute=1)\n32x32x32 3D LUT 预烘焙\n(Filmic / ACES 1.3 / ACES 2.0 CAM16)"] --> Tone["TonemapPS\n采样 3D LUT + 叠加 Bloom + 暗角/色差/Halton 胶片颗粒"]
    TSR --> Tone
    EyeBuf --> Tone
    LocalExp --> Tone
    Gauss --> Tone
    FFT --> Tone
    Tone --> Swap["SwapChain / SDR & HDR 显示输出"]
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 所属模块 `.Build.cs` 真实依赖

`PostProcess` 编入 `Renderer` 核心模块（核实自 `[UE5.10] Engine/Source/Runtime/Renderer/Renderer.Build.cs`）：

| 依赖类别 | 模块列表 |
| :--- | :--- |
| **`PublicDependencyModuleNames`** | `Core`、`Engine` |
| **`PrivateDependencyModuleNames`** | `TargetPlatform`、`GeometryCore`、`NaniteUtilities`、`CoreUObject`、`ApplicationCore`、`RenderCore`、`ImageWriteQueue`、`RHI`、`MaterialShaderQualitySettings`、`StateStream`、`TraceLog` |
| **`DynamicallyLoadedModuleNames`** | `HeadMountedDisplay`、`EyeTracker` |

### 5.2 上下游交互与跨线程/队列同步边界

1. **上游消费契约**：
   - 消费 [SceneVisibility / Nanite](./nanite.md) 提供的 `SceneDepth`、`Velocity`（含 Halton 投影抖动与动态分辨率视口）；
   - 消费 [MegaLights](./megalights.md)、[Lumen](./lumen.md)、[LumenPT](./lumen-pt.md) 与 [Volumetrics/Hair/Water](./atmosphere-volumetrics-hair-water.md) 汇合后的预曝光 HDR `SceneColor`；若上游存在未完全降噪的高频随机噪声（LumenPT 1-spp 或 MegaLights 残差早退像素），由 TSR 的 GCS/SMCS 空间与 `SampleCount = 16` 历史稳定吸收。
2. **跨帧 PreExposure 反馈闭环**：`RWEyeAdaptationBuffer` 跨帧持久化于 `FSceneViewState`，当帧直接供 Bloom 与 Tonemap 消费，同时回读/传递为下一帧的 `View.PreExposure` 缩放系数，保障 [LumenWorldCache](./lumen.md)、[LumenPTWorldCache](./lumen-pt.md) 与 [MegaLights](./megalights.md) 在极端昼夜光比下不出现 FP16/R11G11B10F 上下溢。
3. **AsyncCompute 并发边界**：
   - `r.Bloom.AsyncCompute = 1` 将重算力 FFT Bloom 卷积卸载至异步计算队列，与主图形队列的 `EyeAdaptation`、`LocalExposure` 双边网格构建并发执行；
   - `r.LUT.AsyncCompute = 1` 允许 `CombineLUTs`（尤其是计算密集的 ACES 2.0 CAM16 3D LUT 烘焙）在异步计算队列并行生成，并借 `r.LUT.UpdateEveryFrame = 0` 在分级参数静止帧完全跳过重算；RDG 在 `TonemapPS` 统一插入跨队列 Join 围栏。

> **NewRustEngine 对标入口**：NRE 中后处理管线（曝光、Bloom、色彩映射）与 DLSS/FSR/TSR 上采样对标架构见 [`render-post`](../../modules/render-post.md) 与 [`render-ngx`](../../modules/render-ngx.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（核实自 `[UE5.10]` 源码）

| 子系统 | CVar 名称 | 默认值 | 工程作用 |
| :--- | :--- | :---: | :--- |
| **TSR** | `r.TSR.History.SampleCount` / `.ScreenPercentage` | `16.0` / `100.0` (Epic=`200`) | 历史最大累积样本数（上限 `32`）与历史缓冲区倍率（`200` 满足奈奎斯特采样） |
| **TSR** | `r.TSR.History.R11G11B10` / `.UpdateQuality` | `1` / `3` | 启用 R11G11B10F 省 50% 带宽；选择历史更新质量档位 |
| **TSR** | `r.TSR.ShadingRejection.Flickering` / `.SampleCount` | `1` / `2.0` | 开启摩尔纹闪烁检测；完全拒绝后保留的历史样本上限 |
| **TSR** | `r.TSR.Resurrection` / `.PersistentFrameCount` / `.PersistentFrameInterval` | `0` / `2` / `31` | 历史复活总开关、持久快照帧数与采样间隔帧数 |
| **TSR** | `r.TSR.ThinGeometryDetection` / `.WeightRelaxation` | `0` / `1` | 3×3 细几何检测开关与权重松弛平滑 |
| **TSR** | `r.TSR.16BitVALU` / `r.TSR.WaveOps` | `1` / `1` | 启用 Packed FP16 DPV VALU 与波前卷积加速（SPIR-V 后端默认规避） |
| **Exposure** | `r.EyeAdaptation.ExponentialTransitionDistance` / `.LensAttenuation` | `1.5` / `0.78` | 线性→指数适应切换阈值（F-stops）与镜头衰减系数 $q$ |
| **Exposure** | `r.EyeAdaptation.BlackHistogramBucketInfluence` | `0.0` | 纯黑像素（0.0）对 64-bin 直方图桶权重影响因子 |
| **LocalExp** | `r.LocalExposure.ExposureFusion.TargetLuminance` / `.NumLevels` | `0.5` / `16` | 曝光融合目标亮度与拉普拉斯金字塔层数 |
| **Bloom** | `r.GaussianBloom.Cross` / `r.Bloom.CacheKernel` / `r.Bloom.AsyncCompute` | `0.0` / `1` / `1` | 高斯星芒权重；缓存频域 FFT 核；FFT 异步计算卸载 |
| **Tonemap** | `r.LUT.Size` / `r.LUT.Inner.Size` / `r.LUT.AsyncCompute` | `32` / `64` / `1` | 3D 色彩 LUT 分辨率、内部 LUT 分辨率与异步计算烘焙开关 |
| **Tonemap** | `r.LUT.TonemappingMethod` / `.TonemappingSDRInvEOTF` | `-1` / `-1` | 覆盖色调映射方法（`0=Filmic, 1=Standard ACES`）与 SDR 逆 EOTF（`0=sRGB, 1=BT.1886`） |

### 6.2 关键编译宏与源码核实索引

- **编译宏与平台常量**：`HISTOGRAM_SIZE = 64`、`BILATERAL_GRID_DEPTH = 32`、`kGCSPreceptionAdd = 0.17`、`BICUBIC_CATMULL_ROM_SAMPLES = 5`、`HDR_WEIGHT_SAFE_MIN_VALUE = 0.0001`、`USE_LOCAL_EXPOSURE`、`USE_ACES_2`、`COMPILE_TSR_DEBUG_PASSES (!UE_BUILD_SHIPPING)`。
- **源码核实锚点**：
  - TSR 主调度与 CVar：`[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp:27-408`
  - Halton 抖动与量化 Mip 偏置：`[UE5.10] Engine/Source/Runtime/Renderer/Private/SceneVisibility.cpp:5393-5410`
  - TSR 色彩空间与四次核：`[UE5.10] Engine/Shaders/Private/TemporalSuperResolution/{TSRColorSpace.ush:11-97, TSRKernels.ush:410-457}`
  - 曝光与双边局部曝光：`[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/{PostProcessEyeAdaptation.cpp:71-120, PostProcessLocalExposure.cpp:17-120}`、`Engine/Shaders/Private/{PostProcessHistogramCommon.ush:10-90, PostProcessLocalExposure.usf:26-90}`
  - Bloom 与 FFT 卷积：`[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/{PostProcessBloomSetup.cpp:19-119, PostProcessFFTBloom.cpp:18-120}`
  - CombineLUTs 与 ACES 2.0：`[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessCombineLUTs.cpp:20-114`、`Engine/Shaders/Private/ACES/{ACESTonescale.ush:16-96, ACESOutputTransform.ush:17-200}`（全仓 `\bAgX\b` 检索确认 **0 匹配**）
