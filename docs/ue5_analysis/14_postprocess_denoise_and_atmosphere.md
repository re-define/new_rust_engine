# 14. Unreal Engine 5.7+ 后处理管线（TSR / 自动曝光 / Bloom / ACES LUT）、时空降噪与体积雾/大气深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 电影级后处理拓扑与执行顺序哲学

为什么后处理阶段的**精确先后顺序**决定画面稳定性？
- 若在 TAA/TSR **之前**执行自动曝光或 Bloom，亚像素相机抖动会引发细高光/树叶边缘像素亮度在帧间剧烈跳动，导致整屏曝光呼吸与高亮光晕频闪；
- 若在 TAA **之前**执行锐化（CAS），高通滤波会被历史重投影反复放大形成振铃噪点。

UE 5.7+ `AddPostProcessingPasses` 与 `new_rust_engine` 的 [render-post](../../crates/render-post/src/lib.rs) 在核心顺序上保持严格一致：**时域抗锯齿（TAA/TSR）→ 64-Bin 自动曝光 → 6 级 HDR Bloom → 后置锐化 + ACES 色调映射**。

```mermaid
flowchart LR
    subgraph UE5["UE 5.7+ 官方后处理与大气链路"]
        direction LR
        U0["Lighting / Lumen\n+ SSD/Lumen 时空降噪"] --> U1["Froxel 体积雾\n(ConservativeDepth +\nHalton 3D 时域重投影)"]
        U1 --> U2["SkyAtmosphere 5-LUT\n+ Aerial Perspective"]
        U2 --> U3["DOF + Async 32³/64³\nCombineLUTs"]
        U3 --> U4["10-Pass TSR\n(DilateVel -> Decimate ->\nThinGeom -> Reject/Moire ->\nUpdateHistory)"]
        U4 --> U5["MotionBlur +\nLocalExposure +\n64-Bin 直方图自动曝光"]
        U5 --> U6["6 级可分离高斯 Bloom\n或 2D FFT 卷积 Bloom"]
        U6 --> U7["Tonemap (ACES LUT +\nHDR 边掩码拉普拉斯锐化 +\n蓝噪/三角抖动) -> Upscale"]
    end

    subgraph NRE["new_rust_engine 后处理与大气链路 (RDG v2)"]
        direction LR
        R0["Lighting\n(AsyncCompute 9 Pass\nSky4LUT + IBL + GTAO)"] --> R1["DenoiseAtrousPass\n(单趟 3x3 步长2\n双边滤波 Indirect)"]
        R1 --> R2["VolumetricFog\n(160x90x64 2D图集\nVSM 光柱 + LightGrid)"]
        R2 --> R3["PhysicalSky +\n32³ 空透合成\n-> hdr_color (Heap A)"]
        R3 --> R4["TaaResolvePass\n(GCS c/(c+0.17) +\n天空解析速度 +\n细几何历史松弛)"]
        R4 --> R5["64-Bin 自动曝光\n(Histogram -> Adapt)\n+ 单图 6-Mip Bloom\n(Karis + Dual-Kawase, Heap B)"]
        R5 --> R6["CasBloomAcesTonemap\n(Post-TAA CAS +\nNarkowicz ACES +\nGamma 2.2 -> ldr)"]
    end
```

---

## 2. 时域抗锯齿与超分辨率：UE 5.7+ 10-Pass TSR vs `new_rust_engine` TAA

### 2.1 UE 5.7+ TSR 核心算法（10 阶段解耦）

UE 5.7+ 将时域抗锯齿拆解为 **10 个高度特化的 Compute Pass**（已将旧版独立透明比较融合进 `TSRRejectShading` 与 `TSRWeightRelaxation`），每一阶段解决一类特定伪影：

1. **感知色域变换（GCS 与 SMCS）**：
   - 常规色域压缩（GCS，平衡亮暗部权重）：
     $$
     \text{LinearToGCS}(c) = \frac{c}{c + 0.17}
     $$
   - 拒绝判定色域（SMCS，Shading Model Color Space）：
     $$
     \text{LinearToSMCS}(c) = \left(\frac{c}{c + 0.17}\right)^2
     $$
     平方压缩使暗部噪声不会被误判为显著亮度跳变，同时与 ACES 高光滚降曲线高度契合。
2. **速度膨胀与最近遮挡体原子散射（`DilateVelocityCS`）**：
   - 3×3 蝶形邻域选取最近深度像素的速度（防止前景边缘拖影）；
   - 计算 2×2 **重投影雅可比矩阵（`ReprojectionJacobian`）**捕捉旋转/缩放形变；
   - 区分“纯相机旋转速度”与“全视差速度”判定 `IsMovingMask`，并把当前帧最近遮挡体深度原子散射写入 `PrevAtomicOutput`，供下一帧精确检测**视差解遮挡（Parallax Disocclusion）**。
3. **历史降采与“历史复活”（`DecimateHistoryCS`）**：
   - 用 **5-Tap Stubbe 优化 Catmull-Rom** 采样历史引导图（相比 9-Tap 省 44% 纹理带宽，仅保留中心与 4 个正交加权采样）；
   - 对比 `PrevAtomicOutput` 检测解遮挡空洞并用空洞填补速度修复；
   - 同时重投影更早的 **History Resurrection** 历史切片——当物体短暂掠过遮挡背景后，直接“复活”被遮挡前的干净背景，消除传统 TAA 的瞬间糊块！
4. **细几何卷积检测与摩尔纹/闪烁追踪（`DetectThinGeometryCS` + `RejectShadingCS`）**：
   - 32×32 超采样瓦片上的小型卷积网络（`FTSRConvolutionNetworkShader`）识别电线、树叶、栅栏等细几何覆盖率；
   - `ComputeMoireError` 逐像素追踪时间梯度正负号翻转次数（`TotalVariation` / `IsFlicker`）：一旦检测到周期性高频闪烁，自动放宽拒绝盒并抑制历史清空；
   - 在 SMCS 空间执行 3×3 **互毁滤波（Mutual Annihilation `AnnihilateToGuide3x3`）**，仅保留真正无法被历史解释的照明变化，彻底根除“静止树叶闪点”。
5. **自适应 5-Tap 核加权历史更新（`UpdateHistoryCS`）与质数 Halton 抖动**：
   - 输入 5 采样同时乘以空间多项式核 $w_{\text{spatial}}(x) = \text{saturate}(0.9 x^4 - 1.9 x^2 + 1)$ 与 Karis 逆亮度权重 $\text{HdrWeight4}(c) = \frac{1}{\text{Luma4}(c) + 4}$；
   - Halton(2,3) 序列长度按 $8 / \text{ResScale}^2$ 放大并**向上取最近质数**（`11, 13, 17, ...`）打破与 2 次幂周期（如双帧棋盘或 8 帧噪声）的拍频共振，同时自动注入负贴图 Mip 偏移 $\Delta\text{mip} = \log_2(\text{ResScale})$。

### 2.2 `new_rust_engine` TAA 算法细节与对比

[post_taa_aces.slang](../../shaders/post_taa_aces.slang) `cs_taa` 采用单 Pass 全分辨率 Compute：
- **精确对齐部分**：
  - 完整采用 UE `LinearToGCS`（$c/(c+0.17)$）与反变换；
  - 5-Tap Catmull-Rom 双三次历史采样；
  - **天空解析相机旋转速度矢量**：天空像素（`alpha < 0.5`）沿 `viewDir * 2000m` 反算前后帧相机旋转 NDC 偏移，彻底消除天空与远山边缘拖影；
  - **静止细几何历史松弛**：以屏幕运动速度 `speed` 和 3×3 极差 `edgeContrast` 构造启发式代理，将方差裁剪倍率 $\gamma$ 从 `1.25` 平滑放宽至 `2.55`，混合权重最低压至 `0.055`，实测 1080p 静止闪烁率仅 **`0.02%`（Severe `0.00%` / 11 px）**。
- **精细差异**：
  - 3×3 方差裁剪直接在 **RGB GCS** 空间运行，并以 `[min(nbMin, mean-σγ), max(nbMax, mean+σγ)]` 兜底；
  - 缺少 `DilateVelocity`（前景物体高速移动时边缘会漏采背景速度）、无 `PrevAtomic` 视差解遮挡检测、无跨帧 Moire 闪烁历史图、无 History Resurrection、Halton 长度固定为 8（非质数）且不支持亚分辨率超分放大。

---

## 3. 自动曝光（Eye Adaptation）对比

| 维度 | UE 5.7+ (`PostProcessHistogram` / `EyeAdaptation`) | `new_rust_engine` ([auto_exposure.slang](../../shaders/auto_exposure.slang)) |
| :--- | :--- | :--- |
| **直方图归约架构** | 默认 `FHistogramAtomicCS`（13.19 定点 LDS 64-Bin → 64-bit 进位原子散射）；兼容组共享行归约，并可复用生成 32-Bin 3D **Local Exposure 双边网格** | `cs_histogram` 半分辨率步进（`tid.xy * 2`）→ `groupshared uint sHist[64]` → 全局 `InterlockedAdd` 至 BDA `exposure_buf[0..63]`，零独立中间图 |
| **分桶精度与权重** | **双桶线性插值分桶**（按小数位分摊至 `Bucket0` 与 `Bucket1`，杜绝桶边界曝光阶跃）；乘以空间 `MeterMaskTexture` 与 `BlackHistogramBucketInfluence` | 固定 `[-6, +6]` EV 区间单桶最近归整；`cs_adapt` 排除 Bin 0 并做固定 **10% 暗部 / 5% 亮部** 离群裁剪 |
| **曝光曲线与平滑动力学** | 中灰 `0.18` 标定 + EV100 驱动的美术补偿曲线 LUT；在 `log2(Exposure)` 空间采用**分段线性-指数平滑**（误差 `> 1.5 stops` 匀速追赶，进入 `1.5 stops` 内导数连续切入指数收尾）；支持 `Histogram / Basic / Manual` 物理相机 ISO/光圈/快门 + 局部曝光融合 | Key `0.24` 标定，围绕基准 EV 温和钳制 `±0.55 EV` 防大场景过曝；纯指数非对称适应（变亮 `1.8`、变暗 `2.6`）；**审计发现** [render-post/src/lib.rs](../../crates/render-post/src/lib.rs) 当前 `delta_time` 硬编码 `1.0 / 60.0` 而非实时帧 `dt` |

---

## 4. Bloom 与色调映射 / 锐化对比

### 4.1 Bloom 算法对比
- **UE 5.7+**：提供两套桌面管线：
  1. **6 级可分离高斯 Bloom**：先下采为 6 张独立 RDG 纹理（4-Tap 4×4 盒滤），再自底向上对每级做 `BloomX + BloomY` 双线性偏移合并高斯滤波（核宽可达 32–128 抽头，$\exp(-16.7(\Delta x/\sigma)^2)$），支持逐级美术色调 `Tint` 与十字星芒核 `Cross`，且与 Local Exposure 联动（荧光/萤火虫抑制交由前置 TSR `HdrWeight4` 完成）；
  2. **2D GPU FFT 卷积 Bloom**：缓存任意物理镜头 PSF 核的频域谱，在 `AsyncCompute` 上做 2D 可分离 FFT 卷积实现真实镜头衍射光晕。
- **`new_rust_engine`**（[bloom_pass.slang](../../shaders/bloom_pass.slang) + [render-post/src/lib.rs](../../crates/render-post/src/lib.rs)）：
  - **单张 6-Mip `BloomPyramid` 显存极致压缩**：全部 6 级存放在单张 `R16G16B16A16_SFLOAT` 纹理中并别名挂载在 **`RdgTransientHeap_B`**（与 `RawDirect`、`VolFogRaw` 零开销复用物理显存），由 RDG 按 `RdgImageAccess::mip` 逐级插入子资源屏障；
  - 预滤阶段（Mip 0）采用 **13-Tap Jimenez + 5 子块 Karis 逆亮度加权**（$w = \frac{1}{1 + L}$）+ 软膝阈值（`threshold = 1.15, knee = 0.65`）+ `16.0` 硬钳制，天然免萤火虫闪烁；
  - 下采 5 趟（13-Tap 能量守恒帐篷核）+ 上采 5 趟（9-Tap Dual-Kawase 叠加混合，权重 `[0.85, 0.85, 0.80, 0.75, 0.70]`），总纹理采样带宽远低于 12 趟宽核可分离高斯，但缺少逐级美术 Tint 与物理镜头 FFT PSF。

### 4.2 色调映射与锐化对比
- **UE 5.7+ 两级缓存 3D Grading LUT + ACES RRT/ODT**：
  - 将全部昂贵的色彩空间变换烘焙进 **`32³`（外层，PQ/Log 整形，挂在 `AsyncCompute` 且参数未变时完全跳过）+ `64³`（内层，ACES v1.3 / ACES 2.0 完整 RRT 辉光 + 红色修饰器 + 锚定 `0.18` 的对数五参数 S 曲线 `Slope/Toe/Shoulder/BlackClip/WhiteClip`）**，涵盖色温白平衡、AP1 色域扩展、Nuke 式暗/中/亮三段调色、蓝光校正与多标准 HDR 显示 EOTF（sRGB / BT.1886 / PQ 1000-2000 nit / ScRGB）；
  - Tonemap 阶段仅需单次硬件三线性查表，叠加 `BloomDirtMask`、暗角、按亮度加权的胶片颗粒、**HDR 边缘掩码 5-Tap 拉普拉斯锐化**（高对比 HDR 边缘自动压低锐化强度防白边），并在输出 10-bit `A2B10G10R10` 前注入**三角分布量化抖动（Triangular PDF Dithering）**消除天空色带。
- **`new_rust_engine`**：
  - 非天空像素执行 4 邻域 **Post-TAA CAS**（`sharpenAmt = 0.18 * (1 - 1.8 * contrast)`）；
  - 逐像素直接计算 **Narkowicz 2015 有理分式 ACES 近似**与纯幂 `pow(c, 1/2.2)` 编码至 `R8G8B8A8_UNORM`，零 3D LUT、无调色/白平衡、无 HDR 输出与量化抖动。

---

## 5. 空间/时域降噪对比（UE SSD / Lumen Denoiser vs `render-denoise`）

| 维度 | UE 5.7+ (`FDefaultScreenSpaceDenoiser` + Lumen/MegaLights Denoiser) | `new_rust_engine` ([denoise_atrous.slang](../../shaders/denoise_atrous.slang)) |
| :--- | :--- | :--- |
| **管线结构** | 6–7 阶段完整时空管线：`CompressMetadata (R32UI Depth+Normal)` → `Injest`（按命中距离算世界滤波半径）→ `Reconstruction`（旋转 Stackowiak / 各向异性椭圆 / Hexaweb + Karis 权）→ 多趟倍增步长 `PreConvolution`（`1, 2, 4...`）→ `TemporalAccumulation`（速度重投影 + 1/2 阶矩方差盒裁剪 `M1 ± 1.25σ` + 有效样本数追踪）→ `HistoryConvolution` | **单趟纯空间 3×3 À-Trous**（仅滤波 `raw_indirect`，`raw_direct` 透传），固定步长 `stride = 2`（尽管枚举名为 `RelaxAtrous`，尚无时域历史与方差引导） |
| **双边保边权重** | 6 种深度度量（漫反射/AO 用**切平面距离** $|n_0 \cdot (p_q - p_0)|$ 避免斜视角地板漏光）；法线 $\max(n_0 \cdot n_q, 0)^4$；**Tokoyashi 2015 球面高斯粗糙度瓣权重**（按粗糙度自适应收窄镜面滤波）；材质模型 ID 硬截断 | 空间帐篷核 `{0.25, 0.5, 0.25}`；八面体法线 $\max(n_0 \cdot n_q, 0)^{16}$；`vis64_buf` 重建世界坐标欧氏距离 $\exp(-1.5\|p_q - p_0\|^2)$。**审计发现**：着色器已解包 `r0`/`rq` 粗糙度，但尚未参与权重计算 |

---

## 6. Froxel 体积雾与物理大气（SkyAtmosphere）对比

### 6.1 Froxel 体积雾核心算法
- **UE 5.7+（`VolumetricFog.cpp` / `VolumetricFog.usf`）**：
  1. **原生 3D 纹理 + 对数 Z 切分**：`PF_FloatRGBA` 3D 纹理（默认 `160×90×64`），先生成 `ConservativeDepth` 最小深度图剔除被完全遮挡的体素并阻断历史跨墙渗透；
  2. **局部阴影光源光栅化 + 墙体防渗漏偏移**：先将带阴影的局部点/聚/面光包围球光栅入 `LocalShadowedLightScattering`；体素化 2 层指数高度雾 + 局部体积雾时执行 `ApplyDepthConstraintsToOffset`，杜绝室内墙后雾气穿墙；
  3. **3D Halton(2,3,5) 抖动 + `0.9` 时域重投影 + 4× 脱靶超采样**：每帧对体素中心施加 3D Halton 亚体素抖动，经 `UnjitteredPrevViewProj` 重投影并用 `PrevConservativeDepth` 2×2 双线性修正 UV（`FixupHistoryUV`），脱靶时自动 4× 超采样消除镜头旋转时的阶梯切块与丁达尔光柱锯齿；
  4. **多源散射 + Frostbite 能量守恒积分**：聚合太阳（CSM/VSM/云影/RT）HG 相函数 + Lumen 透明体 SH2 GI + 局部光，最后前向后解析积分 $\frac{S (1 - e^{-\sigma_t \Delta z})}{\sigma_t}$。
- **`new_rust_engine`（[volumetric_fog.slang](../../shaders/volumetric_fog.slang)）**：
  - 以 `1280×720` 2D 图集（`8×8` 瓦片）打包固定 `160×90×64` Froxel（分别别名在 **Heap B / Heap D**），几何指数深度 $z_d = 650^{z/64}$；
  - `cs_inject` 计算指数高度雾 + 3D 峡湾云雾噪声、**5 级 VSM 阴影丁达尔光柱**、HG 相函数（$g=0.62/0.45$）、`sky_sh` L0 环境底光及 `16×10×24` Clustered LightGrid 无阴影局部光；`cs_integrate` 采用与 UE 一致的 Frostbite 解析能量守恒积分；
  - **关键差距**：缺少 3D Halton 抖动、时域重投影历史缓冲、`ConservativeDepth` 剔除与防穿墙深度约束，高速旋转时 VSM 光柱可能出现体素网格锯齿。

### 6.2 SkyAtmosphere 与空中透视
- **UE 5.7+**：5 张 LUT（`Transmittance 256×64`、`MultiScatter 32×32`、`DistantSkyLight 1×1`、`SkyView 192×104`、`CameraAerialPerspective 32×32×16` 原生 3D 纹理覆盖 `96 km`，支持分离 Mie/Rayleigh、VSM/云影投射入空透及 360° 实时反射探针）。
- **`new_rust_engine`（[sky_atmosphere.slang](../../shaders/sky_atmosphere.slang) + [sky_effects.slang](../../shaders/sky_effects.slang)）**：完整 Bruneton/Hillaire 4-LUT（含 `32³` 打包 `1024×32` 覆盖 `32 km` 的空透图集）+ 实时 SkyLight L2 SH + 分帧 4 档八面体 GGX 预滤波 IBL，且**全部 6 个大气/IBL Pass 已挂在 `RdgQueue::AsyncCompute` 上与阴影/VSM 100% 硬件重叠**！差距在于尚未接入空透内 VSM 阴影与体积云。

---

## 7. `new_rust_engine` 后处理、降噪与大气高 ROI 演进路线（P2）

1. **P2.1 — Froxel 体积雾时域重投影 + `ConservativeDepth` 防漏光**
   - 脱离 Heap B/D 别名引入持久乒乓 `vol_fog_history[2]`，在 `cs_inject` 注入 3D Halton(2,3,5) 抖动与 `0.9` 时域混合（脱靶 4× 超采样），并从 `vis64_buf` 下采 `160×90` `R16F` 最小深度做被遮挡体素剔除与墙面防漏偏移。
2. **P2.2 — `32³` AsyncCompute 缓存式 Color Grading + ACES 3D LUT 与曝光修正**
   - 在 `AsyncCompute` 新增脏标记缓存的 `CombineLutPass`（PQ 整形 + 白平衡 + AP1 三段调色 + 五参数 Filmic/ACES RRT/ODT），`cs_tonemap` 改为单次 3D LUT 采样并加入三角分布量化抖动；
   - 将 `ExposurePush::delta_time` 替换为真实帧 `dt`，升级 `auto_exposure.slang` 为双桶小数分摊与分段线性-指数平滑。
3. **P2.3 — 多趟 TSR 核心架构（`DilateVelocity` + 视差解遮挡 + 质数 Halton）**
   - 将单趟 `cs_taa` 拆分为 `DilateVelocity`（3×3 最近深度速度膨胀 + `PrevAtomic` 遮挡体散射）→ `DecimateHistory` → `RejectShading`（SMCS 互毁 + 跨帧 Moire 闪烁历史）→ `UpdateHistory`（5-Tap 核加权支持亚分辨率超分），Halton 序列升级为质数长度并联动负贴图 Mip 偏移。
4. **P2.4 — 真 SVGF / ReLAX 时空方差引导降噪**
   - 为 `render-denoise` 新增间接光历史与 1/2 阶矩缓冲，执行速度重投影与 `M1 ± 1.25σ` 方差裁剪；将单趟 `stride=2` 扩展为 `1 / 2 / 4` 三趟倍增 À-Trous，深度权重升级为切平面距离 $|n_0 \cdot (p_q - p_0)|$ 并启用已解包的 `r0/rq` Tokoyashi 粗糙度瓣权重。
