# `SkyAtmosphere`、`VolumetricFog`、`VolumetricCloud`、`HairStrands` & `SingleLayerWater` — 物理大气、参与介质、发丝毛发与单层水体管线

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 相关模块：[Lumen](./lumen.md) · [MegaLights](./megalights.md) · [Substrate](./substrate.md) · [PostProcess / TSR](./postprocess-tsr-aces2.md) · NRE 对标：[`render-lighting`](../../modules/render-lighting.md) · [`render-effects`](../../modules/render-effects.md)

---

## 1. 模块定位与核心职责

本手册覆盖 Unreal Engine **Layer 5 环境、参与介质与特种表面渲染子系统群**，源码基线位于 `[UE5.10] Engine/Source/Runtime/Renderer/Private/` 及 `Engine/Plugins/Runtime/HairStrands/`，并在 `[UE6]` 阶段与 `MegaLights` / `Lumen` 完成深度光照挂钩（如 `[UE6]` `HAIR_VOLUMETRIC_SCATTERING` 与异步体积计算重叠）。五大子系统协同构成开放世界写实户外与角色渲染的核心物理视觉层：

| 子系统 | 核心定位 | 关键物理建模与工程突破 |
| :--- | :--- | :--- |
| **`SkyAtmosphere`** | 行星尺度大气散射与航空透视引擎 | 千米坐标系（`CM_TO_SKY_UNIT = 1e-5`）下模拟瑞利/米氏/臭氧介质；Hillaire 2020 + Bruneton 4 张极小 LUT 实时更新，支撑地表至太空无缝漫游 |
| **`VolumetricFog`** | 相机视锥 3D Froxel 局部参与介质雾 | 指数深度切片网格 + `Halton(2,3,5)` 时域抖动重投影 + Frostbite 解析 Beer-Lambert 积分；统一吸收动态阴影光、MegaLights 体积光与 Lumen `TranslucencyGISH` |
| **`VolumetricCloud`** | 行星球壳体积云光线步进与云影投射 | 双瓣 Henyey-Greenstein 相位 + Wrenninge 多散射倍频近似 + 空空间跳过 + 压缩 `CloudShadowMap` + 异步渲染目标重建（`ApplyFogLate=1`） |
| **`HairStrands`** | 亚像素发丝级毛发几何、阴影与纤维散射 | 解耦 Visibility Buffer + 4 层 DOM / 稀疏分页 3D 虚拟体素 + Marschner R/TT/TRT 纤维方程 + Dual Scattering + `[UE6]` `MegaLights` 体积各向异性散射 |
| **`SingleLayerWater`** | 单趟物理水体折射、吸收与单散射着色 | 水底 SceneDepth/SceneColor 快照 + 双边深度校验防岸线渗色 + Snell 折射 + Beer-Lambert 吸收 + Schlick 相位水下解析单散射 |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树

```text
[UE5.10] Engine/Source/Runtime/Renderer/Private/
├── SkyAtmosphereRendering.{h,cpp}            # 4 张大气 LUT 编排、状态版本化、主天空与航空透视渲染
├── VolumetricFog.{h,cpp}                     # Froxel 视锥网格、Halton(2,3,5) 抖动、光照散射与解析积分
├── VolumetricFog{Shared.h,Voxelization.cpp,LightFunction.cpp}
├── VolumetricCloudRendering.{h,cpp}          # 球壳云光线步进、CloudShadowMap、VolumetricRenderTarget 重建
├── SingleLayerWaterRendering.{h,cpp}         # 水体 PrePass、SceneColor/Depth 快照拷贝、水体反射与合成
├── MobileSingleLayerWaterRendering.cpp       # 移动端单层水体精简路径
└── HairStrands/
    ├── HairStrandsRendering.{h,cpp}          # 发丝总调度与管线入口
    ├── HairStrandsVisibility.{h,cpp}         # 亚像素发丝可见性节点链表与 MSAA 解析
    ├── HairStrandsVoxelization.{h,cpp}       # 稀疏分页 3D 虚拟体素化（PageIndex + 物理页池）
    ├── HairStrandsDeepShadow.{h,cpp}         # 4 层 Deep Opacity Map (DOM) 生成
    ├── HairStrandsTransmittance.{h,cpp}      # 深度透射评估（衔接 [UE6] MegaLights 体积散射）
    ├── HairStrandsLUT.{h,cpp}                # 3D Dual Scattering 平均散射 LUT 预计算
    └── HairStrands{Composition,Data,Environment,MacroGroup,Tile,RasterCommon}.{h,cpp}

[UE5.10] Engine/Shaders/Private/
├── ParticipatingMediaCommon.ush              # FParticipatingMedia、HG / Rayleigh / Schlick 相位函数、Kulla-Conty 映射
├── SkyAtmosphereCommon.ush                   # Bruneton 参数化、平方深度航空透视采样、常量定义
├── SkyAtmosphere.usf                         # Transmittance / MultiScat / SkyView / CameraAPVolume LUT 计算
├── VolumetricFog.usf                         # 材质体素化、LocalFogVolume 注入、LightScatteringCS、FinalIntegrationCS
├── VolumetricCloudCommon.ush                 # CloudShadowMap 解码、GetCloudLuminanceTransmittanceOverFog
├── VolumetricCloud.usf                       # 双瓣 HG、SetupParticipatingMediaContext 倍频、二次阴影追踪
├── SingleLayerWaterShading.ush               # 双边深度采样、Snell 折射、WaterVolumeLighting 解析积分
├── HairBsdf.ush                              # Marschner R/TT/TRT、Hair_F、KajiyaKayDiffuseAttenuation
└── HairStrands/
    ├── HairStrandsDeepTransmittanceDualScattering.ush  # ComputeDualScatteringTerms 完整双散射方程
    ├── HairStrandsDeepShadowCommon.ush                 # 4 层 DOM 采样与 PCF/PCSS
    └── HairStrandsVoxelPage{Common,Traversal}.ush      # 稀疏分页虚拟体素步进（支持 [UE6] 各向异性遍历）

[UE6] Engine/Shaders/Private/MegaLights/
└── MegaLights.usf (HairTransmittanceCS)      # [UE6] HAIR_VOLUMETRIC_SCATTERING 各向异性体素散射挂钩
```

### 2.2 五大子系统核心 GPU 资源与数据布局

| 子系统 | 核心 GPU 资源 | 格式 / 维度与精确布局语义 |
| :--- | :--- | :--- |
| **`SkyAtmosphere`** | `TransmittanceLUT`、`MultiScatteredLuminanceLUT`、`SkyViewLUT`、`CameraAerialPerspectiveVolume` | `TransmittanceLUT` 存 $\sqrt{e^{-\tau}}$ 提升低精度地平线暗部精度；`MultiScatLUT` 索引 `(CosSunZenith, Altitude)`；`SkyViewLUT` 围绕地平线角平方根非线性加密；`AP Volume` 默认每切片 `AP_KM_PER_SLICE = 4.0 km`（平方深度分布） |
| **`VolumetricFog`** | `VBufferA`、`VBufferB`、`LightScattering` (双缓冲)、`IntegratedLightScattering`、`PrevConservativeDepthTexture` | 默认 `GridPixelSize = 16 px`、`GridSizeZ = 64`、`DepthDistributionScale = 32.0`；`VBufferA = float4(Scattering.rgb, Extinction)`；`VBufferB = float4(Emissive.rgb, PhaseG)`；`IntegratedLightScattering = float4(InScatteredLuminance, Transmittance)` |
| **`VolumetricCloud`** | `CloudShadowMapTexture`、`StartTracingDistanceTexture`、`VolumetricRenderTarget` (Color + Depth) | `CloudShadowMap` (`float3`)：`.r = ShadowFrontDepthKm`（km）、`.g = MeanExtinction`（$\text{m}^{-1}$）、`.b = MaxOpticalDepth`（无量纲）；支持 `CLOUD_MIN_AND_MAX_DEPTH` 双深度分离颜色以精确处理半透明穿插 |
| **`HairStrands`** | `HairSampleOffset` / `HairSampleData`（链表）、4 层 `DeepOpacityMap`、`VirtualVoxel.PageIndexBuffer` / `PageTexture` / `PageAttributeTexture`、`HairLUTTexture` (3D) | `HairSampleData` 存储压缩发丝切线、基础色、粗糙度与 `8-bit Coverage`；虚拟体素按 MacroGroup 分配 `FVirtualVoxelNodeDesc` 稀疏页索引；`[UE6]` 新增 `PageAttributeTexture`、`HairAlbedoLUTTexture` 与 `HairVolumetricCollisionTexture` |
| **`SingleLayerWater`** | `SceneDepthWithoutSingleLayerWaterTexture`、`SceneColorWithoutSingleLayerWaterTexture`、`RefractionMaskTexture` | 在水体 Pass 前通过 RDG 拷贝冻结不含水体的背景深度与场景颜色，供双边深度校验与 Snell 折射查表 |

---

## 3. 核心算法原理与数学公式

### 3.1 `SkyAtmosphere`：Bruneton 参数化与多散射几何级数

核实自 `[UE5.10] SkyAtmosphereCommon.ush:157-180` 与 `SkyAtmosphere.usf:782-795, 1280-1330`：

1. **Transmittance LUT 的 Bruneton 非线性映射**：设行星半径 $R_b$、大气顶半径 $R_t$、海拔半径 $r$、天顶角余弦 $\mu$，令地平线切线距 $H = \sqrt{R_t^2 - R_b^2}$、观察点切线距 $\rho = \sqrt{r^2 - R_b^2}$，则射线至大气顶距离区间 $[d_{\min}, d_{\max}] = [R_t - r,\; \rho + H]$，LUT 坐标为：

$$x_r = \frac{\rho}{H}, \qquad x_\mu = \frac{d - d_{\min}}{d_{\max} - d_{\min}}$$

   写入时对透射率取平方根编码 $\sqrt{e^{-\tau}}$，大幅保留黄昏地平线低透射率色彩过渡。
2. **Multi-Scattering 几何级数与 5 阶幂级数安全展开**：在 `(r, \mu_s)` 网格点对球面均匀方向积分，计算单位各向同性散射转移因子 $F_{\text{ms}}$（源码变量 `MultiScatAs1`）与单阶内散射辐射度 $L_{\text{2nd}}$（`InScatteredLuminance`）。理论上无限阶各向同性多散射构成无穷几何级数：

$$f_{\text{ms}} = \frac{1}{1 - F_{\text{ms}}}, \qquad \psi_{\text{ms}} = L_{\text{2nd}} \cdot \frac{1}{1 - F_{\text{ms}}} \cdot \text{MultiScatteringFactor}$$

   **源码核实细节**：`SkyAtmosphere.usf:786, 1322-1330` 中当宏 `MULTI_SCATTERING_POWER_SERIE != 0` 时使用解析闭式 $1 / (1 - F_{\text{ms}})$（并配合 Frostbite 解析步进积分保证 $F_{\text{ms}} < 1$）；而默认 `#define MULTI_SCATTERING_POWER_SERIE 0` 则展开至 **5 项截断幂级数** $1 + F_{\text{ms}} + F_{\text{ms}}^2 + F_{\text{ms}}^3 + F_{\text{ms}}^4$，防止美术设置极端非物理高散射系数导致 $F_{\text{ms}} \ge 1$ 引发分母发散爆炸。
3. **Aerial Perspective 3D Froxel 平方深度分布**（`SkyAtmosphereCommon.ush:68-82`）：令线性切片坐标 $w_{\text{lin}} = \max(0, d - d_{\text{start}}) / (4.0 \cdot N_z)$，采用平方根非线性映射 $w_{\text{nonlin}} = \sqrt{w_{\text{lin}}}$ 加密近景分辨率；当切片号 $s < \sqrt{0.5}$ 时施加二次淡入权重 $W = \operatorname{sat}(2 s^2)$ 消除相机近平面突变。

### 3.2 `VolumetricFog`：Halton(2,3,5) 抖动与 Frostbite 解析积分

核实自 `[UE5.10] VolumetricFog.cpp:112-140, 281` 与 `VolumetricFog.usf:235-268, 1175-1200`：

1. **Halton(2,3,5) 3D 亚体素抖动**：每帧按 $\mathbf{j} = \bigl(\operatorname{Halton}(f \bmod 1024, 2),\; \operatorname{Halton}(f \bmod 1024, 3),\; \operatorname{Halton}(f \bmod 1024, 5)\bigr)$ 叠加 16 帧抖动偏移对指数深度切片体素内采样点去锯齿；时域重投影使用无抖动体素中心经 `UnjitteredPrevTranslatedWorldToClip` 映射至上帧，并借助 `PrevConservativeDepthTexture` 修正 UV 防前景漏雾，历史未命中时自动触发 `HistoryMissSuperSampleCount` 超采样。
2. **多源光照与局部雾体积注入**：单个体素聚合四大光源贡献——① 本地雾体积（LocalFogVolume，通过双指数融合 $\sigma_t = -\ln(A - AB + B)$ 将高度与径向衰减合并）；② 传统阴影/非阴影局域光与方向光（经 Henyey-Greenstein 相位函数 $P_{\text{HG}}(g, \cos\theta)$ 调制）；③ **`MegaLightsVolume`**（异步计算随机多光源体积散射，还原预曝光后直接相加）；④ **Lumen `TranslucencyGISH`**（2 阶球谐与旋转 HG 区域谐波点积）。
3. **Frostbite 能量守恒解析 Beer-Lambert 前向积分（`FinalIntegrationCS`）**：逐切片累加厚度 $\Delta s$、消光 $\sigma_t$、内散射 $L_{\text{scat}}$，相比朴素欧拉法 $L_{\text{scat}}\Delta s$ 彻底消除大光学厚度下的能量超调：

$$T_i = e^{-\sigma_t \Delta s}, \qquad S_{\text{int}} = \text{Fade} \cdot \frac{L_{\text{scat}}(1 - T_i)}{\max(\sigma_t, 10^{-5})}$$

$$L_{\text{acc}} \leftarrow L_{\text{acc}} + S_{\text{int}}\,T_{\text{acc}}, \qquad T_{\text{acc}} \leftarrow T_{\text{acc}} \cdot \operatorname{lerp}(1,\, T_i,\, \text{Fade})$$

### 3.3 `VolumetricCloud`：双瓣 HG、Wrenninge 多散射倍频与云影积分

核实自 `[UE5.10] ParticipatingMediaCommon.ush:92-99`、`VolumetricCloudCommon.ush:55-69` 与 `VolumetricCloud.usf:328-433, 1070-1109, 1360-1441`：

1. **双瓣 Henyey-Greenstein 相位函数（`SamplePhaseFunction`）**：同时表征太阳周围锐利前向银边（$g_1 > 0$）与柔和背向散射（$g_2 < 0$）：

$$P_{\text{HG}}(g, \mu) = \frac{1 - g^2}{4\pi\,(1 + g^2 + 2g\mu)^{3/2}}, \qquad P(\cos\theta) = (1 - w)\,P_{\text{HG}}(g_1, -\cos\theta) + w\,P_{\text{HG}}(g_2, -\cos\theta)$$

2. **Wrenninge 多散射倍频近似（`MSCOUNT = 1 + OCTAVE_COUNT`）**：`SetupParticipatingMediaContext` 与 `SetupParticipatingMediaPhaseContext` 为第 $m \in \{1, \dots, \text{MSCOUNT}-1\}$ 阶倍频构造逐级衰减的散射系数、消光系数与趋于各向同性的相位函数（注意源码循环内对因子本身执行平方累乘 $a_s \leftarrow a_s^2,\; a_e \leftarrow a_e^2,\; a_p \leftarrow a_p^2$，形成超指数衰减保护）：

$$\sigma_{s,m} = \sigma_{s,m-1}\,a_s^{(m)}, \qquad \sigma_{t,m} = \sigma_{t,m-1}\,a_e^{(m)}, \qquad P_m = \operatorname{lerp}\!\left(\frac{1}{4\pi},\, P_0,\, a_p^{(m)}\right)$$

3. **Beer-Lambert 云影、二次阴影步进与能量守恒累加**：
   - 当使用预渲染 `CloudShadowMap`（`GetCloudVolumetricShadow`）时，依据采样深度 $d_{\text{km}}$ 与云体前端深度 $d_{\text{front}}$ 计算光学厚度 $\tau = \min\!\bigl(\tau_{\max},\; \bar{\sigma}_t \cdot \max(0, d_{\text{km}} - d_{\text{front}})\cdot 1000\bigr)$，第 $m$ 阶倍频透射率为 $e^{-\tau \cdot a_e^m}$；若启用实时体积阴影光线步进，则沿光源方向以非线性 $x^2$ 步长（$\Delta u_k = u_k^2 - u_{k-1}^2$）加密近点采样以模拟 Beer-Powder 边缘暗化与高阶穿透，材质端亦可结合多散射倍频参数进一步调谐云底暗度。
   - 主视线步进逆序累加全部倍频的 Frostbite 解析增量，而视线总透射率**严格仅由基频 $m=0$ 更新**，达到 `StopTracingTransmittanceThreshold` 即早停：

$$T_m = e^{-\max(\sigma_{t,m}, 10^{-6})\,\Delta s}, \qquad \Delta L_m = T_{\text{view}} \cdot \frac{S_m (1 - T_m)}{\max(\sigma_{t,m}, 10^{-6})}, \qquad T_{\text{view}} \leftarrow T_{\text{view}} \cdot T_0$$

### 3.4 `HairStrands`：Marschner 纤维方程、Dual Scattering 与 `[UE6]` 体积各向异性散射

核实自 `[UE5.10] HairBsdf.ush:278-370`、`HairStrandsDeepTransmittanceDualScattering.ush:27-123` 与 `[UE6] MegaLights.usf:324-396`：

1. **Marschner 三波瓣纤维 BSDF（`HairShading`）**：发丝折射率 $n = 1.55$，修正横向折射率 $n' = 1.19 / \cos\theta_d + 0.36\cos\theta_d$；毛鳞片倾角 $s = 0.035$，纵向偏移 $\alpha = \{-2s,\, s,\, 4s\}$，纵向粗糙度展宽 $B = \{\text{Area} + r^2,\; \text{Area} + r^2/2,\; \text{Area} + 2r^2\}$，高斯纵向分布 $M_p = \frac{1}{\sqrt{2\pi}\max(B_p, 0.01)}\exp\!\left(-\frac{(\sin\theta_l + \sin\theta_v - \alpha_p)^2}{2 B_p^2}\right)$：
   - **R 瓣（表层直接反射）**：$N_R = 0.25\cos(\phi/2)$，$F_R = F_{\text{Schlick}}(F_0, \sqrt{0.5 + 0.5\,V\!\cdot\!L})$（$F_0 = \bigl((1-n)/(1+n)\bigr)^2 \approx 0.0465$）；
   - **TT 瓣（单次穿透透射）**：偏移参数 $h = \cos(\phi/2)\bigl(1 + \frac{1}{n'}(0.6 - 0.8\cos\phi)\bigr)$，$F_{TT} = (1 - f)^2$，$N_{TT} = e^{-3.65\cos\phi - 3.98}$ 叠加发丝吸收 $T_{TT}$；
   - **TRT 瓣（内部反射出射）**：$f = F(0.5\cos\theta_d)$，$F_{TRT} = (1-f)^2 f$，$T_{TRT} = C^{0.8/\cos\theta_d}$，$N_{TRT} = e^{17\cos\phi - 16.78}$。
2. **Dual Scattering 多散射近似（`ComputeDualScatteringTerms`）**：从 3D LUT 采样平均前向/后向散射 $(a_f, a_b) \le 0.99$，粗糙度钳制在 `[0.18, 0.6]`，固定密度因子 $d_f = d_b = 0.7$，穿透发丝数扣减自身 $N = \max(0, \text{HairCount} - 1)$：

$$A_b = \frac{a_b a_f^2}{1 - a_f^2} + \frac{a_b^3 a_f^2}{(1 - a_f^2)^3}, \qquad T_f = a_f^N, \qquad S_f = \frac{G(\beta_f^2 \max(1, N),\, \theta_h)}{\pi}$$

$$S_b = \frac{G(\sigma_f^2 + \sigma_b^2,\, \theta_h - \delta_b)}{\pi}, \qquad G_{\text{global}} = \operatorname{lerp}(1,\, T_f S_f d_f,\, \operatorname{sat}(N)), \qquad L_{\text{local}} = 2 A_b S_b d_b$$

   最终合成方程：`EvaluateHairMultipleScattering = GlobalScattering * (Fs + LocalScattering) * OpaqueVisibility`（辅以 `KajiyaKayDiffuseAttenuation`）。
3. **`[UE6]` `MegaLights` `HAIR_VOLUMETRIC_SCATTERING`**：在 UE 6.0 `MegaLights.usf` 的 `HairTransmittanceCS` 中，直接透射追踪启用各向异性体素遍历 `InitHairTraversalSettings(true)` 并设早停阈值 `CountThreshold = 6`（因为 $e^{-(6-1)} < 1\%$），同时从 `HairVolumetricCollisionTexture` 加载体积碰撞点并结合 `PageAttributeTexture` 与 `HairAlbedoLUTTexture` 内联求值 `ShadowHairVolumetricCollision`（参考模式下运行 `ComputeHairVolumetricScattering`），打包至 `FPackedHairTransmittanceMask` 交由 MegaLights 统一降噪。

### 3.5 `SingleLayerWater`：双边深度折射与 Beer-Lambert 解析单散射

核实自 `[UE5.10] SingleLayerWaterShading.ush:97-242`：
1. **防岸线渗色双边折射**：由水体 Specular 反算折射率 $n_w = \text{DielectricF0ToIor}(\text{DielectricSpecularToF0}(\text{Specular}))$，按岸边水深衰减 UV 折射偏移 $\Delta\mathbf{u} \leftarrow \Delta\mathbf{u} \cdot \operatorname{sat}((d_{\text{behind}} - d_{\text{water}}) / 30.0)$；随后在折射后 UV 处执行 4-tap 双边深度权重采样，若全部 4 个权重均为 0（折射击中水面上方前景物体），安全回退至未折射 `ViewportUV`。
2. **水下吸收与 Schlick 相位解析单散射**：设水体总消光 $\sigma_t = \sigma_s + \sigma_a$，视线水下光程 $d_{\text{water}}$，水底至水面近似垂直深度 $\Delta z$，则视线透射率 $T = e^{-\sigma_t d_{\text{water}}}$，光源至水底透射率 $T_{\text{light}} = e^{-\sigma_t \Delta z}$；折射光线经 `WaterRefract` 使用 Schlick 相位函数（$k = 1.55 g - 0.55 g^3$，$P_{\text{Schlick}} = \frac{1 - k^2}{4\pi(1 + k\cos\theta)^2}$）求得入射光 $L_{\text{in}}$，并施加菲涅尔透射因子 $(1 - \text{EnvBRDF})$（水下视角反转应用至背景透射）：

$$L_{\text{scat}} = L_{\text{in}} \cdot \operatorname{sat}\!\left(\frac{\sigma_s (1 - T)}{\max(\sigma_t, 10^{-5})}\right)(1 - \text{EnvBRDF}), \qquad L_{\text{out}} = L_{\text{scat}} + T \cdot T_{\text{light}} \cdot L_{\text{behind}} \cdot \text{ColorScale}$$

---

## 4. 运行逻辑与执行流

### 4.1 五大环境与特种表面子系统单帧依赖拓扑

```mermaid
flowchart TD
    Base["BasePass / Nanite / Substrate\n输出 SceneDepth, HZB, GBuffer, HairVisibility + HairVirtualVoxels"] --> Sky["SkyAtmosphere LUTs (状态版本化)\nTransmittance(sqrt) -> MultiScat(5项/几何级数) -> SkyView & AP 3D Volume"]
    Base --> CloudShadow["VolumetricCloud ShadowMap\n生成 (FrontDepthKm, MeanExtinction, MaxOpticalDepth)"]
    Base --> HairShadow["HairStrands 4层 DOM + 虚拟体素 PageIndex\n(供 Deferred Lights / [UE6] MegaLights HAIR_VOLUMETRIC_SCATTERING)"]

    Sky --> DirectLight["主直接光 (Deferred / MegaLights) & 间接光 (Lumen / LumenPT)\n消费 SunTransmittance, CloudShadow, HairVoxel/DOM"]
    CloudShadow --> DirectLight
    HairShadow --> DirectLight

    CloudShadow --> VFog["VolumetricFog (Froxel 16px x 64Z)\nVBuffer 材质/LFV 注入 -> Halton(2,3,5) 重投影\n+ MegaLightsVolume + Lumen TranslucencyGISH\n-> Frostbite 解析 Beer-Lambert 积分"]
    Sky --> VFog

    Base --> CloudTrace["VolumetricCloud 球壳光线步进 (可选 AsyncCompute)\n双瓣 HG + Wrenninge 倍频 + Empty-Space Skipping -> 渲染目标重建"]
    Sky --> CloudTrace
    VFog -. "ApplyFogLate=1 延迟叠加体雾" .-> CloudTrace

    DirectLight --> HairComp["HairStrands 着色 (Marschner + Dual Scattering) & MSAA 合成 -> SceneColor"]
    HairShadow --> HairComp

    HairComp --> WaterCopy["SingleLayerWater 快照拷贝\n冻结 SceneDepthWithoutWater & SceneColorWithoutWater"]
    VFog --> WaterCopy
    CloudTrace --> WaterCopy
    WaterCopy --> WaterPass["SingleLayerWater 单趟渲染\n双边深度 Snell 折射 + Beer-Lambert/Schlick 单散射 + 水面反射(Lumen/SSR)"]
    WaterPass --> Trans["常规半透明 Pass (消费 IntegratedVolumetricFog & AP) -> 后处理 TSR"]
```

### 4.2 异步体积云与延迟叠加体积雾的时序协同（`r.VolumetricCloud.ApplyFogLate=1`）

核实自 `[UE5.10] VolumetricCloudRendering.cpp:98-106` 注释与调度顺序，当同时开启 Lumen 与 `r.VolumetricRenderTarget.PreferAsyncCompute = 1` 时，引擎通过延迟体积雾合成打破循环依赖：

```mermaid
sequenceDiagram
    autonumber
    participant Gfx as Graphics Queue
    participant Async as AsyncCompute Queue

    Gfx->>Gfx: BasePass + SkyAtmosphere LUTs + CloudShadowMap
    par 异步云光线步进与 Lumen 体积更新并行
        Async->>Async: VolumetricCloud 球壳光线步进 (不含当帧 VFog)
    and
        Gfx->>Gfx: Lumen ComputeTranslucencyGIVolume + MegaLightsVolume
    end
    Gfx->>Gfx: VolumetricFog LightScatteringCS + FinalIntegrationCS (消费 Lumen GISH)
    Gfx->>Gfx: VolumetricCloud 上采样重建 (ApplyFogLate=1: 此处实时叠加当帧 VFog 零延迟)
    Gfx->>Gfx: 合成 Sky + Clouds -> SceneColor -> SingleLayerWater
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表

核实自 `[UE5.10] Renderer.Build.cs` 与 `Engine/Plugins/Runtime/HairStrands/Source/HairStrandsCore/HairStrandsCore.Build.cs`：

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames` |
| :--- | :--- | :--- |
| **`Renderer`**（承载 SkyAtmosphere / VolumetricFog / VolumetricCloud / SingleLayerWater 及 HairStrands 渲染端） | `Core`、`Engine` | `TargetPlatform`、`GeometryCore`、`NaniteUtilities`、`CoreUObject`、`ApplicationCore`、`RenderCore`、`ImageWriteQueue`、`RHI`、`MaterialShaderQualitySettings`、`StateStream`、`TraceLog` |
| **`HairStrandsCore`**（Groom 发丝资产、GPU 模拟与体素数据端） | `Niagara`、`ChaosCaching` | `Core`、`CoreUObject`、`Engine`、`GeometryCache`、`Projects`、`MeshDescription`、`MovieScene`、`NiagaraCore`、`NiagaraShader`、`DataflowCore`、`DataflowEngine`、`RenderCore`、`Renderer`、`VectorVM`、`RHI`、`TraceLog`、`StaticMeshDescription`、`Eigen`、`ChaosCore`、`Chaos`、`GeometryCore`（编辑器加 `DerivedDataCache`、`MeshBuilder`、`NaniteBuilder`） |

### 5.2 上下游交互与跨线程同步边界

1. **GT → RT 代理与版本化同步**：`USkyAtmosphereComponent` / `UVolumetricCloudComponent` / `UExponentialHeightFogComponent` / `UGroomComponent` 通过场景代理（`FSkyAtmosphereSceneProxy`、`FVolumetricCloudSceneProxy`、`FHairGroupInstance`）将参数推送至 RT；`SkyAtmosphere` 通过 `r.SkyAtmosphere.StateVersioning = true` 在大气参数未变帧跳过 `Transmittance` 与 `MultiScat` LUT 重绘。
2. **View Uniform Buffer 全局只读契约**：`SkyAtmosphere` LUT、`VolumetricFog.IntegratedLightScattering` 与 `CloudShadowMap` 均绑定到 View / Fog / Cloud Uniform Buffer，供 [Lumen](./lumen.md)、[LumenPT](./lumen-pt.md)、[MegaLights](./megalights.md)、BasePass 及半透明材质零额外拷贝只读采样。
3. **跨帧历史状态与 RDG 拷贝同步点**：
   - `VolumetricFog` 历史散射体与保守深度、`VolumetricCloud` 时域重建缓冲均保存在 `FSceneViewState`；
   - `SingleLayerWater` 必须在主不透明光照与发丝合成完全写入 `SceneColor` 之后触发 RDG 纹理拷贝（`SceneColorWithoutSingleLayerWater` / `SceneDepthWithoutSingleLayerWater`），随后再渲染水体并更新主深度缓冲，确保后续景深、运动模糊与 [TSR](./postprocess-tsr-aces2.md) 获得正确的水面深度与速度矢量。

> **NewRustEngine 对标入口**：NRE 中大气、体积雾云与特效/水体/毛发模块演进方案见 [`render-lighting`](../../modules/render-lighting.md) 与 [`render-effects`](../../modules/render-effects.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（核实自 `[UE5.10]` 源码）

| 子系统 | CVar 名称 | 默认值 | 工程作用 |
| :--- | :--- | :---: | :--- |
| **SkyAtmosphere** | `r.SkyAtmosphere` / `r.SupportSkyAtmosphere` | `1` / `1` | 运行时开关 / 只读项目编译支持 |
| **SkyAtmosphere** | `r.SkyAtmosphere.StateVersioning` / `.FastSkyLUT` | `true` / `1` | 参数未变跳过 Transmittance/MultiScat LUT；启用 SkyViewLUT 快速路径 |
| **SkyAtmosphere** | `r.SkyAtmosphere.SampleCountMin` / `.SampleCountMax` / `.DistanceToSampleCountMax` | `2.0` / `32.0` / `150.0 km` | 逐像素大气步进最小/最大采样数与达峰距离 |
| **VolumetricFog** | `r.VolumetricFog` / `.TemporalReprojection` | `1` / `1` | 总开关与体素时域重投影开关 |
| **VolumetricFog** | `r.VolumetricFog.GridPixelSize` / `.GridSizeZ` / `.DepthDistributionScale` | `16` / `64` / `32.0` | Froxel 屏幕像素步长、深度切片数与指数分布拉伸系数 |
| **VolumetricFog** | `r.VolumetricFog.InjectShadowedLightsSeparately` | `1` | 阴影局部光独立 Pass 注入，避免主注入着色器寄存器膨胀 |
| **VolumetricCloud** | `r.VolumetricCloud` / `.ViewRaySampleMaxCount` / `.Shadow.ViewRaySampleMaxCount` | `1` / `768` / `80` | 总开关、主视线步进上限与阴影步进上限 |
| **VolumetricCloud** | `r.VolumetricCloud.ApplyFogLate` / `.StepSizeOnZeroConservativeDensity` | `1` / `1` | 在上采样期延迟叠体雾以兼容 AsyncCompute + Lumen；零保守密度跳过步长 |
| **SingleLayerWater** | `r.Water.SingleLayer` / `.Reflection` / `.TiledComposite` | `1` / `1` / `1` | 单层水体开关、反射模式（`1` 跟随场景 Lumen/SSR）与瓦片化反射合成 |
| **SingleLayerWater** | `r.Water.SingleLayer.DistanceFieldShadow` / `.ShadersSupportVSMFiltering` | `1` / `0` | 水下主方向光距离场软阴影与可选 VSM 独立缓冲支持 |

### 6.2 关键编译宏与源码核实索引

- **编译宏**：`CM_TO_SKY_UNIT = 1e-5`、`AP_KM_PER_SLICE = 4.0`、`MULTI_SCATTERING_POWER_SERIE`（默认 `0`）、`MSCOUNT = 1 + MATERIAL_VOLUMETRIC_ADVANCED_MULTISCATTERING_OCTAVE_COUNT`、`CLOUD_MIN_AND_MAX_DEPTH`、`USE_MEGA_LIGHTS`、`HAIR_COMPONENT_R / TT / TRT / GS / LS`、`[UE6]` `HAIR_VOLUMETRIC_SCATTERING`、`SUBSTRATE_INLINE_SINGLELAYERWATER`、`SINGLE_LAYER_WATER_SHADING_QUALITY`。
- **源码核实锚点**：
  - `SkyAtmosphere`：`[UE5.10] SkyAtmosphereRendering.cpp:87-140`、`SkyAtmosphereCommon.ush:24-180`、`SkyAtmosphere.usf:782-795, 1280-1332`
  - `VolumetricFog`：`[UE5.10] VolumetricFog.cpp:96-140, 281`、`VolumetricFog.usf:235-278, 1100-1200`
  - `VolumetricCloud`：`[UE5.10] VolumetricCloudRendering.cpp:42-130`、`ParticipatingMediaCommon.ush:92-118`、`VolumetricCloudCommon.ush:55-69`、`VolumetricCloud.usf:328-433, 1070-1115, 1359-1449`
  - `HairStrands`：`[UE5.10] HairBsdf.ush:11-53, 278-350`、`HairStrandsDeepTransmittanceDualScattering.ush:27-150`、`[UE6] MegaLights.usf:244-398`
  - `SingleLayerWater`：`[UE5.10] SingleLayerWaterRendering.cpp:42-130`、`SingleLayerWaterShading.ush:46-247`
