# 风格化渲染管线与潜水钟草甸场景技术手册（Stylized Rendering & `scene-meadow`）

> **覆盖层级**：[`engine-assets`](./modules/engine-assets.md)（`MaterialFlags::WORLD_DISPLACEMENT` / `ShadingModel::TOON`）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（`GpuStylizedParams`）$\to$ [`render-geometry`](./modules/render-geometry.md) / [`render-material`](./modules/render-material.md) / [`render-lighting`](./modules/render-lighting.md) / [`render-effects`](./modules/render-effects.md) / [`render-post`](./modules/render-post.md) $\to$ [`engine-vfx`](../crates/engine-vfx/Cargo.toml) & [`engine-runtime`](./modules/engine-runtime.md) $\to$ [`scene-meadow`](./modules/scene-meadow.md)  
> **参考工作流**：UE5 风格化全流程（[BV1FHCczFEpZ](https://www.bilibili.com/video/BV1FHCczFEpZ/) · 概念设计源自 [ArtStation `4NBRnl`](https://www.artstation.com/artwork/4NBRnl)）  
> **关联专题**：[全 GPU Pass 算法手册](./gpu-passes-algorithms.md) · [场景包架构与实测基准](./scenes.md) · [`scene-meadow` 模块手册](./modules/scene-meadow.md)

本文档系统阐述 `NewRustEngine` 为支撑动画电影 / 吉卜力绘本风风格化渲染而新增的**通用数据驱动引擎能力**，以及在此基础上构建的独立场景包 **`scene-meadow`（Stylized Diving Bell Meadow）** 的全部算法原理、数学公式、着色器管线、程序化资产与实时交互实现。

所有引擎层扩展严格遵循**零场景硬编码、物理场景零开销**原则：`GpuStylizedParams` 默认强度全零，物理 PBR 场景（`afterlight`、`kovir`）在分支预判阶段即完全跳过风格化代码路径；而风格化场景无需修改渲染器主干，仅通过标准 ECS 资源与材质标志即可组合出完整的三季动态切换与交互体验。

---

## 1. 整体架构与 UE5 风格化工作流对照

### 1.1 与参考工作流（`BV1FHCczFEpZ`）的逐项工程映射

| 参考章节 / UE5 技术点 | 本引擎实现位置 | 核心工程方案与数据驱动契约 |
| :--- | :--- | :--- |
| **卡通软明暗与绘本受光** | [`shaders/direct_brdf.slang`](../shaders/direct_brdf.slang) | `SHADING_TOON` 软过渡明暗交界带 + 暖色半影边缘微光 + 粗糙度阈值高光 + 掠射天光 Rim |
| **后处理高饱和半影 (`M_PP_SaturatedPenumbra`)** | [`crates/render-post/src/lib.rs`](../crates/render-post/src/lib.rs) · [`shaders/post_taa_aces.slang`](../shaders/post_taa_aces.slang) | 在 `cs_tonemap`（Post-TAA CAS 后、ACES 前）从 `GBuffer::Albedo` 解耦辐照度，定位半影窄带并施加饱和度增益与冷暖色调分离 |
| **积云雕塑轮廓与 `CA_Ramp` 阶梯着色** | [`crates/render-effects/src/lib.rs`](../crates/render-effects/src/lib.rs) · [`shaders/sky_effects.slang`](../shaders/sky_effects.slang) | 7 组多球瓣花椰菜积云塔极坐标 SDF + 双频 FBM + 沿太阳方向有限差分梯度 + 底部空腔 AO $\to$ 三段式 `CA_Ramp` 查找与地平线雾融合 |
| **植被统一顶点法线 + SDF 叶簇剔除** | [`scenes/meadow/src/assets.rs`](../scenes/meadow/src/assets.rs) · [`scenes/meadow/src/textures.rs`](../scenes/meadow/src/textures.rs) | 交叉叶面片顶点法线从外包光滑穹顶解析传递；256×256 九瓣有机花簇 SDF Alpha-Cutout 贴图（`alpha_cutoff = 0.48`） |
| **世界空间草地大色块融合（类 RVT）** | [`shaders/material_eval.slang`](../shaders/material_eval.slang) | `SHADING_TOON + MAT_FLAG_VERTEX_PALETTE` 基于世界 XZ 4-octave FBM 混合双主色，让地形与 760 簇交互草地共享完全一致的色彩斑块 |
| **自上而下季节积雪罩衣** | [`shaders/material_eval.slang`](../shaders/material_eval.slang) | `MAT_FLAG_TOP_COAT` 按世界法线 $n_y$ 与世界噪声动态覆盖潜水钟、巨岩、木柱、围栏与起伏山丘顶面 |
| **季节总控 (`SeasonController`) 与三级渐进落叶** | [`scenes/meadow/src/season.rs`](../scenes/meadow/src/season.rs) · [`crates/engine-runtime/src/runtime/frame.rs`](../crates/engine-runtime/src/runtime/frame.rs) | 18 秒平滑演进（夏 $\to$ 秋 $\to$ 冬）；实时同步 ECS 环境资源、2% 量化热更材质调色板、`Stage2 -> Stage1 -> Stage0 -> 裸枝` 逐级减叶与冬季雪人出场 |
| **场景交互：草地实时压倒轨迹** | [`scenes/meadow/src/season.rs`](../scenes/meadow/src/season.rs) | `GroundTrailField` 环形足迹队列驱动 760 簇草丛定向压弯（最高 $73.3^\circ$）并在 $5.0\text{ s}$ 内弹性复原，叠加世界行波微风 |
| **场景交互：冬季 GPU 位移贴图雪地足迹** | [`shaders/virtual_texture.slang`](../shaders/virtual_texture.slang) · [`shaders/geometry_vis.slang`](../shaders/geometry_vis.slang) · [`shaders/material_resolve.slang`](../shaders/material_resolve.slang) | 通用 `MaterialFlags::WORLD_DISPLACEMENT` + 聚焦 `192×192` 地形网格 + 实时 `128×128` 高度图热上传，实现真 3D 顶点凹陷靴坑、挤出雪垄与 4-tap 法线扰动 |
| **四季天气粒子与脚印扬雪特效** | [`crates/engine-vfx/`](../crates/engine-vfx/Cargo.toml) · [`scenes/meadow/src/season.rs`](../scenes/meadow/src/season.rs) | UE6 Niagara 风格 GPU 粒子系统：夏日花粉、秋季 `AlphaBlend` 枯橙落叶、冬季飞雪与脚步雪雾喷溅 |

### 1.2 单帧全链路数据流

```mermaid
flowchart LR
    subgraph GT["Game Thread (Phase::LateTransform)"]
        Runner["UAF Explorer + Mover 2.0\n(Pico 骨架 + GunCase Socket)"]
        Ctrl["SeasonController (18s 三季演进)\n• 更新 GpuStylizedParams / WorldSurface / Atmosphere\n• 2% 量化热更材质调色板\n• 3 级落叶 / 晾衣风摆 / 冬季雪人\n• 发布 Niagara 天气与脚步扬雪突发"]
        Trail["GroundTrailField & SnowDisplacementMap\n• 760 簇草地实时压弯与 5s 回弹\n• 冬季 128×128 线性高度图雕刻靴坑+雪垄"]
        Runner --> Trail
        Trail --> Ctrl
    end

    subgraph Sync["快照提取与热上传 (EngineRuntime::extract_render_snapshot)"]
        ResSync["同步 ECS 资源到 RenderConfig\n(world_surface / atmosphere / stylized)"]
        AssetHot["AssetRegistry::insert_with_id\n热更 MaterialAsset & 128×128 Direct-Bindless 贴图"]
    end

    subgraph GPU["GPU 渲染管线 (Vulkan 1.3 RDG)"]
        Vis["1. GeometryVis (vs_main)\nWORLD_DISPLACEMENT 顶点法向位移\n写入 64-bit Vis64"]
        Mat["2. MaterialResolve + material_eval\n• skinVertexDual 同步位移保精确运动向量\n• 4-tap 有限差分法线扰动 + 钴蓝凹坑 AO\n• TOON 世界 FBM 草块 & TOP_COAT 顶面积雪"]
        Light["3. DirectLighting (direct_brdf)\nSHADING_TOON 软明暗交界 + 半影微光 + Rim"]
        Sky["4. AtmosphereComposite (sky_effects)\n7 塔 SDF 积云 + 有限差分光照 + CA_Ramp + 地平线雾"]
        Vfx["5. NiagaraStage (render-effects)\n花粉 / AlphaBlend 落叶 / 飞雪 / 脚步雪雾"]
        Post["6. TAA -> Post-TAA CAS -> cs_tonemap\nM_PP_SaturatedPenumbra 半影饱和增强\n-> Dual-Kawase Bloom -> 自动曝光 -> ACES sRGB"]

        Vis --> Mat --> Light --> Sky --> Vfx --> Post
    end

    Ctrl --> ResSync
    Ctrl --> AssetHot
    ResSync --> Sky
    ResSync --> Post
    AssetHot --> Vis
    AssetHot --> Mat
```

---

## 2. 引擎层通用风格化渲染技术详解

### 2.1 `GpuStylizedParams`（112 B ABI）与零耦合环境资源同步

为了在不破坏 `engine-render-core` 对 `scene-*` 零依赖的前提下支持运行时实时季相演进，引擎新增了 112 字节 C-ABI 结构体 `GpuStylizedParams`（定义于 [`crates/engine-render-core/src/snapshot/atmosphere.rs`](../crates/engine-render-core/src/snapshot/atmosphere.rs)，并通过 [`crates/engine-shader-build/src/structs.rs`](../crates/engine-shader-build/src/structs.rs) 自动同步生成至 `shaders/generated/engine_layout.slang`）：

| 字段名 | 偏移 / 尺寸 | 分量语义与默认值 |
| :--- | :---: | :--- |
| `penumbra_params` | `+0` / 16 B | `x`: 半影强度（默认 `0.0` 即完全关闭；典型 `0.8..2.8`），`y`: 半影中心 `center` (`0.35`)，`z`: 半影半宽 `area_size` (`0.22`)，`w`: 柔化系数 `area_soft` (`0.60`) |
| `penumbra_color_range` | `+16` / 16 B | `rgb`: 半影过渡带色相染色，`w`: 辐照度归一化量程 `light_range` (`0.65`) |
| `shadow_tint_sky` | `+32` / 16 B | `rgb`: 暗部冷色阴影染色，`w`: 风格化天空混合权重 `stylized_sky_strength`（默认 `0.0` = 物理天空，`1.0` = 全风格化天空） |
| `sky_zenith_cloud` | `+48` / 16 B | `rgb`: 天顶钴蓝/靛蓝辐射度，`w`: 积云覆盖率 `coverage` (`0..1`) |
| `sky_horizon_haze` | `+64` / 16 B | `rgb`: 地平线与远景雾气辐射度，`w`: 风格化地平线雾强度 (`0..1`) |
| `cloud_lit_params` | `+80` / 16 B | `rgb`: `CA_Ramp` 亮部云色，`w`: 积云蓬松高度倍率 `puffiness` (`0.4..1.5`) |
| `cloud_shadow_drift` | `+96` / 16 B | `rgb`: `CA_Ramp` 背光/空腔暗部云色，`w`: 云层水平漂移相位 `drift` |

**双缓冲与自动同步链路**：
1. **逻辑层写入**：任意场景系统（如 `SeasonController`）在 `Phase::LateTransform` 向 ECS `World` 写入可选资源 `GpuWorldSurfaceParams`、`GpuAtmosphereParams`、`GpuStylizedParams`。
2. **快照提取同步**：[`EngineRuntime::extract_render_snapshot`](../crates/engine-runtime/src/runtime/frame.rs) 在生成 `RenderSnapshot` 前读取这三项可选资源并覆盖至 `self.render_config`。
3. **每帧双缓冲上传**：`DynamicFrameBuffers`（[`frame_buffers.rs`](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) / [`view.rs`](../crates/engine-render-core/src/gpu_scene/view.rs)）维护 2 帧槽 `stylized_buf`，以 Buffer Device Address (`stylized_bda`) 零描述符绑定开销传入 `AtmosphereComposite` 与 `Tonemap`。

---

### 2.2 绘本风柔和卡通 BRDF（`SHADING_TOON`）

位置：[`shaders/direct_brdf.slang`](../shaders/direct_brdf.slang)（`evalBrdfAreaNorm` 中的 `shading == SHADING_TOON` 分支）。

写实 Lambert / Cook-Torrance 在漫反射上呈余弦缓变，直接用于卡通场景容易显脏、缺乏大块清爽明暗面；而硬阈值二阶赛璐珞又会在起伏地形与建筑曲面上产生锯齿。本引擎实现的 `SHADING_TOON` 采用**柔化明暗交界带 + 暖色半影微光 + 粗糙度门限高光 + 掠射天光 Rim**：

令 $d = \mathbf{N} \cdot \mathbf{L}_{\text{diff}}$，$v_s \in [0, 1]$ 为光追/VSM 阴影可见度，$\mathbf{H} = \operatorname{normalize}(\mathbf{V} + \mathbf{L}_{\text{spec}})$：

$$
b_{\text{ndl}} = \operatorname{smoothstep}(-0.08,\; 0.24,\; d), \qquad
b_{\text{shd}} = \operatorname{smoothstep}(0.10,\; 0.72,\; v_s), \qquad
\ell = b_{\text{ndl}} \cdot b_{\text{shd}}
$$

在明暗交界线中心 $d \approx 0.06$ 处叠加一个窄高斯半影抬升项，使过渡带略微提亮并与后处理饱和半影衔接：

$$
g_{\text{pen}} = \exp\!\left(-\left(\frac{d - 0.06}{0.18}\right)^2\right) b_{\text{shd}}, \qquad
B = \operatorname{lerp}(0.18,\; 0.96,\; \ell) + 0.08\,g_{\text{pen}}
$$

镜面高光与边缘 Rim 采用平滑阶跃并保持 $1/\pi$ 漫反射能量归一化，避免与全局光探针和自动曝光冲突：

$$
\tau_s = \operatorname{lerp}(0.84,\; 0.96,\; r), \qquad
S = \operatorname{smoothstep}(\tau_s - 0.05,\; \tau_s + 0.04,\; \mathbf{N}\cdot\mathbf{H})\cdot (1 - r)^{1.4} \cdot 0.32\,b_{\text{shd}}
$$

$$
R_{\text{rim}} = \bigl(1 - \max(\mathbf{N}\cdot\mathbf{V}, 0)\bigr)^{3.2}\cdot (0.10 + 0.14\,\ell)
$$

$$
\mathbf{L}_{\text{diff,out}} = \mathbf{a}\cdot \frac{B}{\pi}\cdot \mathbf{E}_L, \qquad
\mathbf{L}_{\text{spec,out}} = 0.28\,(S + R_{\text{rim}})\cdot \mathbf{E}_L
$$

---

### 2.3 后处理高饱和半影（`M_PP_SaturatedPenumbra`）

位置：[`crates/render-post/src/lib.rs`](../crates/render-post/src/lib.rs)（`PostPush` 72 B，为 `Tonemap` Pass 增加 `prod::GBuffer::NAME` 采样读取与 `stylized_buf` 只读追踪）及 [`shaders/post_taa_aces.slang`](../shaders/post_taa_aces.slang)（`cs_tonemap`）。

**设计动机**：参考视频中核心的视觉风格来源之一是名为 `M_PP_SaturatedPenumbra` 的后处理材质——手绘动画在阴影边缘（半影区）不会像线性光传输那样退化为浑浊的灰暗色，而是会出现**局部高饱和度色相偏移**（例如夏日草地影边泛翠绿、秋日泛暖橙、冬日泛清透钴蓝），且暗部整体向冷靛蓝偏移以拉开冷暖对比。

**精确算法流程**（置于 Post-TAA CAS 锐化之后、Bloom 与 ACES 之前，保证零时域闪烁且天空像素 `isSky` 自动排除；当 `strength <= 0.001` 时直接跳过）：

1. **反照率解耦辐照度估计**：从 GBuffer 读取像素固有色 $\mathbf{a}_{\text{gbuf}}$，以 Rec.709 亮度比值剥离材质明暗差异，还原纯光照强度 $L_{\text{val}} \in [0, 1]$：

$$
Y_{\text{hdr}} = \mathbf{L}_{\text{sharp}} \cdot (0.2126, 0.7152, 0.0722), \qquad
Y_{\text{alb}} = \max\!\bigl(\mathbf{a}_{\text{gbuf}} \cdot (0.2126, 0.7152, 0.0722),\; 0.05\bigr)
$$

$$
L_{\text{val}} = \operatorname{saturate}\!\left(\frac{Y_{\text{hdr}} / Y_{\text{alb}}}{\max(\text{lightRange},\; 0.08)}\right)
$$

2. **半影带掩码与阴影区掩码**：围绕中心 $c = \text{center}$、半宽 $w = \max(\text{areaSize}, 0.02)$、柔化度 $s = \operatorname{saturate}(\text{areaSoft})$ 构造对称钟形半影带与单调阴影区掩码：

$$
m_{\text{pen}} = 1 - \operatorname{smoothstep}\!\bigl(w(1 - s),\; w,\; |L_{\text{val}} - c|\bigr)
$$

$$
m_{\text{shd}} = 1 - \operatorname{smoothstep}\!\bigl(\max(c - 0.65\,w, 0),\; c + 0.45\,w,\; L_{\text{val}}\bigr)
$$

3. **饱和度提纯、双色阶染色与暗部压深**：设强度为 $k = \text{strength}$，半影染色为 $\mathbf{c}_{\text{pen}}$，暗部冷色为 $\mathbf{c}_{\text{shd}}$：

$$
\alpha_{\text{sat}} = 1 + 0.48\,m_{\text{pen}}\min(k, 2.8) + 0.18\,m_{\text{shd}}, \qquad
\mathbf{L}_{\text{vivid}} = \max\!\Bigl(\operatorname{lerp}\!\bigl(Y_{\text{hdr}}\mathbf{1},\; \mathbf{L}_{\text{sharp}},\; \alpha_{\text{sat}}\bigr),\; \mathbf{0}\Bigr)
$$

$$
\mathbf{T}_{\text{pen}} = \operatorname{lerp}\!\bigl(\mathbf{1},\; \mathbf{c}_{\text{pen}},\; \operatorname{saturate}(0.38\,k\,m_{\text{pen}})\bigr), \qquad
\mathbf{T}_{\text{shd}} = \operatorname{lerp}\!\bigl(\mathbf{1},\; \mathbf{c}_{\text{shd}},\; \operatorname{saturate}(0.44\min(k, 2.2)\,m_{\text{shd}})\bigr)
$$

$$
\mathbf{L}'_{\text{sharp}} = \mathbf{L}_{\text{vivid}} \odot \mathbf{T}_{\text{pen}} \odot \mathbf{T}_{\text{shd}} \cdot \operatorname{lerp}\!\bigl(1.0,\; 0.72,\; m_{\text{shd}}\operatorname{saturate}(0.45\,k)\bigr)
$$

---

### 2.4 Ramp 驱动吉卜力积云天空与无缝地平线雾

位置：[`crates/render-effects/src/lib.rs`](../crates/render-effects/src/lib.rs)（`EffectsPush` 56 B，挂载 `stylized_buf`）及 [`shaders/sky_effects.slang`](../shaders/sky_effects.slang)（`evalCumulusDensity`、`evalStylizedSky`、`cs_main`）。

1. **三段式天穹梯度与太阳光晕**：对视线仰角 $e = \operatorname{saturate}(d_y)$ 构建由地平线 $\mathbf{C}_{\text{hor}}$、中天 $\mathbf{C}_{\text{mid}} = \operatorname{lerp}(\mathbf{C}_{\text{hor}}, \mathbf{C}_{\text{zen}}, 0.56)$ 至天顶 $\mathbf{C}_{\text{zen}}$ 的非线性绘本渐变，并叠加向阳柔和散射光晕（$\cos^{12}\theta$ 宽光晕 + $\cos^{128}\theta$ 太阳核）。
2. **多球瓣积云塔 SDF + 花椰菜 FBM 轮廓**：在水平极坐标 $\mathbf{q} = (\operatorname{atan2}(d_x, -d_z),\; d_y)$ 上放置 7 座环绕地平线的积云塔（主峰固定于 $\text{az} \approx +0.02$ 正对潜水钟后方形成视觉构图焦点），每座云塔由主瓣、顶瓣与左右肩瓣四个椭球取并集，并叠加两层旋转 4-octave FBM（低频 `5.8×11.5` 塑性翻卷 + 高频 `15.0×28.0` 边缘笔触）：

$$
\rho(\mathbf{q}) = \Bigl(\max_{i=0..6} T_i(\mathbf{q} + (\text{drift}, 0)) + 0.56(f_{\text{billow}} - 0.48) + 0.20(f_{\text{detail}} - 0.50)\Bigr)\cdot \operatorname{smoothstep}(-0.005, 0.045, q_y) - \operatorname{lerp}(0.56, 0.04, \text{cov})
$$

3. **有限差分方向光梯度 + 空腔 AO $\to$ `CA_Ramp` 三段色阶**（复刻参考视频中将方向光照与空腔写入 R/G 通道再查 `CA_Ramp` 的思路）：沿太阳方位/仰角方向 $\hat{\mathbf{s}}_2$ 与竖直向上方向各做一次 $\varepsilon = 0.020$ 有限差分估计云团受光厚度变化，并乘以云底空腔遮蔽 `cavityAo`：

$$
I_{\text{dir}} = \operatorname{saturate}\!\Bigl(0.50 + 4.4\bigl(\rho(\mathbf{q}) - \rho(\mathbf{q} + \varepsilon\hat{\mathbf{s}}_2)\bigr) + 1.8\bigl(\rho(\mathbf{q}) - \rho(\mathbf{q} + (0, \varepsilon))\bigr)\Bigr)
$$

$$
\text{AO}_{\text{cav}} = \operatorname{smoothstep}(-0.01, 0.20, d_y)\cdot \operatorname{saturate}(0.58 + 0.58\,\rho), \qquad
u_{\text{ramp}} = \operatorname{saturate}\!\bigl(I_{\text{dir}} \cdot \operatorname{lerp}(0.45, 1.0, \text{AO}_{\text{cav}})\bigr)
$$

以 $u_{\text{ramp}}$ 在 $(\mathbf{C}_{\text{shd}}, \mathbf{C}_{\text{mid}}, \mathbf{C}_{\text{lit}})$ 三段 Ramp 间执行双 Smoothstep 插值，并在云缘（$1 - \operatorname{saturate}(2.5\,\rho)$）叠加 16% 银边轮廓光，再叠加高空稀薄卷云细丝。
4. **地平线远景无缝融雾**：在 `cs_main` 几何像素路径中，当距离超过 `haze_start` 且启用风格化天空（`stySkyW > 0.001`）时，远景山丘平滑混合至 `sky_horizon_haze.rgb`，使远山轮廓自然隐入天空水汽中。

---

### 2.5 世界空间草地色块融合与自上而下积雪覆盖

位置：[`shaders/material_eval.slang`](../shaders/material_eval.slang)（`SHADING_TOON` 的 `palette` 与 `MAT_FLAG_TOP_COAT` 路径）。

1. **世界空间 FBM 色块统一（类 UE5 RVT 草地融地）**：当地形与草丛同时使用 `SHADING_TOON | MAT_FLAG_VERTEX_PALETTE` 且共享同一套 `(base_color, vertex_palette_secondary, vertex_palette_tip)` 时，着色器基于绝对世界坐标 $\mathbf{p}_{\text{abs}} = \mathbf{p}_{\text{rel}} + \mathbf{p}_{\text{cam}}$ 采样相同频率的世界空间 4-octave FBM：

$$
n_{\text{patch}} = \operatorname{fbm}_2\bigl(0.055\,\mathbf{p}_{\text{abs}, xz} + (4.2, 1.9)\bigr), \qquad
w_{\text{patch}} = \operatorname{smoothstep}(0.24,\; 0.76,\; n_{\text{patch}}) \cdot s_{\text{var}}
$$

$$
\mathbf{c}_{\text{base}} = \operatorname{lerp}(\mathbf{c}_{\text{pri}},\; \mathbf{c}_{\text{sec}},\; w_{\text{patch}}), \qquad
\mathbf{a} = \operatorname{lerp}\!\bigl(\mathbf{c}_{\text{base}},\; \mathbf{c}_{\text{tip}},\; \operatorname{smoothstep}(0.45, 0.98, v)\cdot s_{\text{tip}}\bigr) \cdot \operatorname{clamp}(u, 0.22, 1.0)
$$

其中草叶 UV 编码了根部到梢部的烘焙遮蔽 $u \in [0.58, 1.0]$ 与高度因子 $v \in [0, 1]$，地形 UV 编码了山脊微亮变化。由此草丛底部与脚下草坡的颜色实现**数学级完全一致**，彻底消除草片与地面的接缝割裂感。

2. **自上而下季节积雪（`MAT_FLAG_TOP_COAT`）**：对所有标记 `TOP_COAT` 的 `SHADING_TOON` 材质（包含纹理化的潜水钟铁皮、树枝、岩石、栏杆、警示牌以及顶点调色板地形与草丛），着色器依据世界法线 $n_y$ 与世界噪声动态计算顶面积雪覆盖度：

$$
m_{\text{snow}} = \operatorname{smoothstep}(0.48,\; 0.74,\; n_y + 0.20(n_{\text{coat}} - 0.5))\cdot \operatorname{smoothstep}(y_0, y_1, p_{\text{abs}, y})\cdot \operatorname{saturate}(w_{\text{winter}} \cdot c_{\text{mat}})
$$

入冬时 `SeasonController` 只需将 `GpuWorldSurfaceParams::coat_altitude.z` 从 `0.0` 平滑推至 `1.0`，全场景所有朝上表面便同步自动积起具有手绘边缘抖动的洁白雪盖，且粗糙度同步切换为雪面参数 `0.36`。

---

### 2.6 通用 GPU 世界空间高度位移贴图（`MaterialFlags::WORLD_DISPLACEMENT`）

为响应**冬季雪地足迹必须使用真实位移贴图（Displacement Map）而非平面贴花**的要求，引擎在资产层与着色器层实现了完全场景无关的通用世界空间高度位移能力：

- **资产标志与契约**：[`crates/engine-assets/src/types.rs`](../crates/engine-assets/src/types.rs) 与 [`shaders/common.slang`](../shaders/common.slang) 新增 `MaterialFlags::WORLD_DISPLACEMENT = 1 << 7`。
  - 高度图槽位：`detail_tex_a`（`mat.extra_slots.x`），需为 Direct-Bindless 线性 UNORM 纹理（尺寸 $\le 128\times 128$，满足 `VT_FLAG_RESIDENT != 0 && VT_FLAG_TILED_SVT == 0`），编码规则为：`R = 0.5` 表示中性地面（$0\text{ m}$），`R < 0.5` 为凹陷雪坑，`R > 0.5` 为挤出雪垄，`A` 通道存储凹槽空腔 AO。
  - 世界范围与振幅：`mat.parameter = [origin_x, origin_z, 1/size_x, 1/size_z]`，`mat.displacement.y = max_local_displacement`（单位：米）。

- **双阶段对称顶点位移（保证 Vis64 / GBuffer / Motion Vector 零错位）**：
  在 [`shaders/geometry_vis.slang`](../shaders/geometry_vis.slang)（`vs_main`）和 [`shaders/material_resolve.slang`](../shaders/material_resolve.slang)（`skinVertexDual`）两处完全同步调用 [`shaders/virtual_texture.slang`](../shaders/virtual_texture.slang) 中的 `sampleWorldDisplacementHeight`：

$$
\mathbf{u} = (\mathbf{p}_{\text{abs}, xz} - \mathbf{o}_{xz}) \odot \mathbf{s}^{-1}_{xz}, \qquad
e(\mathbf{u}) = \prod_{k \in \{x, y\}} \operatorname{smoothstep}(0.005, 0.04, u_k)\cdot \operatorname{smoothstep}(0.995, 0.96, u_k)
$$

$$
\Delta h = 2(h(\mathbf{u}) - 0.5)\cdot A_{\max}\cdot e(\mathbf{u}), \qquad
\mathbf{p}_{\text{local}}' = \mathbf{p}_{\text{local}} + \mathbf{n}_{\text{local}}\cdot \Delta h
$$

  边缘 4% 柔化窗 $e(\mathbf{u})$ 确保位移区域与外部大地形零接缝过渡；两阶段严格使用完全相同的位移方程，使得光栅化写出的 `Vis64` 深度与计算着色器 `MaterialResolve` 反演的三维重心世界坐标、视差梯度以及历史重投影运动向量**逐像素精确对齐**。

- **逐像素 4-Tap 有限差分法线扰动与凹坑钴蓝着色**：
  在 [`shaders/material_eval.slang`](../shaders/material_eval.slang) 中（非 `PROBE_FAST` 主视口路径）调用 `applyWorldDisplacementDetail`，对高度图执行 4-tap 中心差分（步长 $\Delta x = \text{size}_x / W$、$\Delta z = \text{size}_z / H$），以 1.45 倍增益增强斜阳下雪坑边缘的立体受光反差：

$$
\frac{\partial h}{\partial x} = \frac{(h_R - h_L)\,A_{\max}\,e(\mathbf{u})}{\Delta x}, \qquad
\frac{\partial h}{\partial z} = \frac{(h_U - h_D)\,A_{\max}\,e(\mathbf{u})}{\Delta z}
$$

$$
\mathbf{n}'_w = \operatorname{normalize}\!\Bigl(\mathbf{n}_w + \bigl(-1.45\,\tfrac{\partial h}{\partial x},\; 0,\; -1.45\,\tfrac{\partial h}{\partial z}\bigr)\Bigr)
$$

  同时依据凹坑深度 $d_{\text{trench}} = \operatorname{saturate}\!\bigl(-\Delta h / (0.48\,A_{\max})\bigr)$ 与 `A` 通道空腔 AO，对被踩实压深的雪槽叠加手绘风格冰蓝阴影色调：

$$
\mathbf{a}' = \mathbf{a} \odot \operatorname{lerp}\!\bigl((1, 1, 1),\; (0.66, 0.78, 1.12),\; 0.85\,d_{\text{trench}}\bigr) \cdot \operatorname{lerp}(0.74,\; 1.0,\; \text{ao})
$$

---

## 3. `scene-meadow` 场景架构与核心算法

### 3.1 非均匀聚焦 `192×192` 柔和起伏地形（`terrain.rs`）

风格化草甸地貌需要同时满足两个看似矛盾的目标：
1. **宏大柔和的远山起伏**（$\pm 120\text{ m}$ 宽幅视野、远处 $-165\text{ m}$ 绵延丘陵，且无写实高频碎噪以保持大块清爽投影）；
2. **足够密集的近景顶点以承载 3D 位移贴图雪地足迹**（若在整个 $240\text{ m}$ 地形上均匀划分 $192\times 192$ 网格，顶点间距将高达 $1.25\text{ m}$，完全无法雕刻出宽 $0.5\text{ m}$ 的靴印和雪垄）。

`terrain.rs` 通过分段坐标映射 `map_focused_axis` 优雅解决了这一矛盾：令网格参数 $u \in [0, 1]$，将中央区间 $u \in [0.18, 0.82]$（占 64% 顶点数，约 123 个分段）**线性映射**至交互核心区 $x \in [-10, +10]\text{ m}$、$z \in [-8, +10]\text{ m}$，实现约 **$0.15\text{ m}$ 顶点 pitch**；区间外则以混合三次项 $0.20\,t + 0.80\,t^3$ 平滑拉伸至远方山脊：

$$
f(u) = \begin{cases}
c_{\text{lo}} - (c_{\text{lo}} - x_{\text{neg}})\bigl(0.20\,t_1 + 0.80\,t_1^3\bigr), & u < 0.18,\; t_1 = \frac{0.18 - u}{0.18} \\
c_{\text{lo}} + (c_{\text{hi}} - c_{\text{lo}})\frac{u - 0.18}{0.64}, & 0.18 \le u \le 0.82 \\
c_{\text{hi}} + (x_{\text{pos}} - c_{\text{hi}})\bigl(0.20\,t_2 + 0.80\,t_2^3\bigr), & u > 0.82,\; t_2 = \frac{u - 0.82}{0.18}
\end{cases}
$$

此外，解析高度场 `terrain_height(x, z)` 在中央活动区半径 $r = \sqrt{x^2 + (z - 1.2)^2} < 6.2\text{ m}$ 内引入 Smoothstep 阻尼 `clear_damp` 将起伏主波平滑归零至 $y = 0.0\text{ m}$，并与场景静态物理底板完全齐平，从而消除角色奔跑时脚掌陷入斜坡或悬空的问题，确保 Mover 2.0 碰撞、UAF 脚步落点、草丛压倒与 GPU 雪地足迹毫米级贴合。

### 3.2 程序化地标资产与手绘纹理（`assets.rs` & `textures.rs`）

`scene-meadow` 除复用工作区已有角色骨架 `assets/afterlight/dispatch.glb`（以 `ShadingModel::TOON` 重配色）外，全部环境几何与纹理均由纯 Rust 确定性代码在场景加载期即时合成，零外部大型模型依赖：

| 资产类别 | 生成函数与规格 | 风格化视觉特征 |
| :--- | :--- | :--- |
| **倾斜锈蚀潜水钟主地标** | `build_diving_bell_hull_mesh` / `build_diving_bell_glass_and_cavity_mesh` | 13 环 40 段旋成体（底裙半径 `3.45 m`、冠顶高 `5.95 m`）、左上角破口（$y \in [3.55, 5.65],\; \theta \in [2.25, 3.65]$）供大树冲破而出、3 道铆钉加强肋、32 段环形钢走道与微塌护栏、前置钢梯、8 辐圆形舷窗玻璃与深色内腔 |
| **厚涂锈蚀钢板纹理** | `build_rusted_metal_texture` (`512×512` sRGB) | 低频 FBM 笔触色块（深氧化铁 $\to$ 基锈 $\to$ 暖橘锈 $\to$ 浅灰铜绿）、竖向雨水冲刷痕、`8×4` 船板接缝暗线、双排铆钉与底部 AO |
| **九瓣有机 SDF 叶簇贴图** | `build_leaf_cluster_alpha_texture` (`256×256` sRGB) | 9 个旋转椭圆花瓣取最大 SDF + 4.5 频 FBM 笔刷扇贝边缘，RGB 承载柔美内外明暗层次（`0.55..1.0`），Alpha 供 `alpha_cutoff = 0.48` 裁切，由 `MaterialAsset::base_color` 实时驱动夏绿 $\to$ 秋橙变色 |
| **叙事道具与警示标牌** | `build_warning_sign_texture` / `build_no_walk_sign_texture` / `build_chainlink_fence_texture` (`256×256`) | 右前景倾斜警示柱（黄色 `!` 警告三角 + 红色禁止行人圆牌，带边角掉漆锈斑）、4 段低矮倾斜菱形铁丝网围栏、半埋次级锈蚀舱盖、左中景晾衣绳与 4 件随风摇曳的彩衣、14 组切面棱角巨岩、冬季专属雪人（红围巾+胡萝卜鼻）与旅行背包 |

### 3.3 统一球顶法线传递与三级渐进落叶

普通交叉面片植被的每个面片各自朝向不同，导致卡通 BRDF 下呈现杂乱碎块。`push_unified_normal_leaf_cluster` 将每簇树叶建模为两张正交交错的 SDF 花簇面片，并**放弃面片自身几何法线**，改由其所属蓬松树冠球顶代理中心 $\mathbf{c}_{\text{dome}}$ 解析传递统一法线：

$$
\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|,\; 0.05)} + (0,\; 0.22,\; 0)\right)
$$

上偏项 $(0, 0.22, 0)$ 令树冠顶部更易获得大面积温暖受光面，而底缘过渡出统一饱满的冷色球体暗部。大树树冠由 7 个错落球顶代理共 535 簇叶丛组成，按 `i % 10` 确定性切分为三个可独立显隐的网格实体：
- **`Stage2`（外层 35%）**：于早秋 `t ∈ [6.2, 7.3] s` 率先脱落；
- **`Stage1`（中层 35%）**：于深秋 `t ∈ [8.6, 9.8] s` 脱落；
- **`Stage0`（核心 30%）**：于入冬 `t ∈ [11.1, 12.1] s` 完全脱净，最终露出由 7 条主枝、28 条二级枝与 28 条三级细枝构成且被 `MAT_FLAG_TOP_COAT` 自动积雪覆盖的冬季枯树骨架。
18 株前景与远坡灌木同理拆分为裸枝 + `Stage0` + `Stage1` 同步渐进落叶。

### 3.4 `SeasonController` 18 秒三季演化时间轴

`SeasonController` 作为自定义 ECS 系统运行于 `Phase::LateTransform`，与 9 关键帧 18 秒环绕相机轨道（[`scenes/meadow/scene.json`](../scenes/meadow/scene.json)）以及 `MeadowRunnerBehavior` 严格共享同一个无锁 `MeadowClock`（并在录制尾帧 $t \in [17.999, 18.05]\text{ s}$ 钳位至 $17.999\text{ s}$ 消除 18 秒整点回绕跳闪）：

| 时间区间 | 季相权重 (`autumn_w`, `winter_w`) | 画面色彩、几何状态与交互编排 |
| :--- | :---: | :--- |
| **`0.0 – 5.4 s` 盛夏** | `(0.0, 0.0)` | 钴蓝天顶 + 高耸白金积云（覆盖率 `0.72`、蓬松度 `1.24`）；翠绿/嫩黄草甸与野花盛开；翠绿半影染边；UAF 角色自 `t = 1.6 s` 起从右前景奔向左前方压倒草丛；夏日金色花粉漂浮 |
| **`5.4 – 11.2 s` 金秋** | `(0 -> 1, 0.0)` | `5.4..6.8 s` 平滑转入暖橙琥珀草甸与火红/赭橙树冠；暖橙半影；野花淡出；云量降至 `0.42` 染暖夕光；`Stage2 -> Stage1` 渐进落叶；Niagara `AlphaBlend` 橙红落叶随强涡流阵风翻飞；角色暂退左侧山脊外让出秋景主画面 |
| **`11.2 – 18.0 s` 隆冬** | `(1.0, 0 -> 1)` | `11.2..12.6 s` 切入深靛蓝冬空与冷钴蓝半影/暗部；`coat_altitude.z -> 1.0` 全场景顶面自动覆盖厚雪；`Stage0` 脱尽现出雪覆枯枝；晾衣收起、草丛埋入雪下；潜水钟旁浮现红围巾雪人与背包；角色自 `t = 12.6 s` 起斜穿前景雪原，每步触发 `SnowDisplacementMap` 3D 雪坑雕刻 + `MeadowSnowStepPuff` 脚步扬雪 |

为避免逐帧提交材质 asset 造成不必要 GPU 描述符与着色器缓存抖动，季节材质调色板更新以 `2%` 精度量化键 `((autumn_w * 50).round(), (winter_w * 50).round())` 节流——静态季相期间材质零重复上传。

### 3.5 `GroundTrailField` 交互草地与 `SnowDisplacementMap` 3D 雪地足迹

1. **草地实时压倒与弹性回弹**：
   - 前景与潜水钟周边分布约 **760 簇** 9 叶片柔和弧形草丛（法线 `~90% +Y` 与地形无缝融合）。
   - 角色每移动 $0.32\text{ m}$，`GroundTrailField` 向最多 64 槽的环形队列压入一条 `TrailStamp { pos, dir, age_s }`，存活超过 $5.0\text{ s}$ 自动淘汰。
   - 每帧对每簇草评估半径 $R = 1.15\text{ m}$ 内的最大压倒权重 $w$：

$$
r = 1 - \frac{\|\mathbf{p}_{\text{tuft}} - \mathbf{p}_{\text{stamp}}\|}{1.15}, \qquad
w = r^2(3 - 2r)\cdot \operatorname{clamp}\!\left(1 - \frac{\text{age}}{5.0},\; 0,\; 1\right)
$$

   - 推倒方向取向外散开 72% 与步进前向 28% 的合成向量 $\hat{\mathbf{d}}_{\text{bend}}$，绕正交水平轴旋转 $1.28\,w\text{ rad}$（最大约 **$73.3^\circ$**），同时竖直缩放压缩 $1 - 0.35\,w$，再与世界空间行波微风 $\sin(2.1t + 0.35x + 0.28z + \phi)\cdot 0.14$ 复合。

2. **冬季 3D 位移贴图雪地足迹雕刻（`SnowDisplacementMap`）**：
   - 覆盖范围：`origin = [-10.0, -8.0]`、`size = [20.0, 18.0]`，分辨率 `128×128` 线性 RGBA8（单像素 $\approx 0.156\text{ m} \times 0.141\text{ m}$，与聚焦地形中心顶点密度精确匹配），最大位移振幅 $A_{\max} = 0.32\text{ m}$。
   - 当 `winter_w > 0.55` 且角色步进超过 $0.48\text{ m}$ 时，交替偏置左右脚（侧偏 $\pm 0.22\text{ m}$），沿步进方向 $\hat{\mathbf{d}}$ 与侧向 $\hat{\mathbf{s}}$ 计算椭圆靴印归一化半径：

$$
r_{\text{boot}} = \sqrt{\left(\frac{(\mathbf{x} - \mathbf{c})\cdot \hat{\mathbf{d}}}{0.38}\right)^2 + \left(\frac{(\mathbf{x} - \mathbf{c})\cdot \hat{\mathbf{s}}}{0.25}\right)^2}
$$

   - 对区域内每个纹素执行凹坑下压与周围积雪挤出隆起，并以单调 `min`/`max` 保留多步重叠雕刻痕迹：

$$
h_{\text{norm}}(r_{\text{boot}}) = \begin{cases}
-0.96\,(1 - r_{\text{boot}}^2)^{0.80} \;\; (\text{坑深 } \approx -0.31\text{ m}), & r_{\text{boot}} < 1.0 \\
+0.38\,\sin^{1.15}\!\left(\pi\,\frac{r_{\text{boot}} - 1.0}{0.85}\right) \;\; (\text{雪垄 } \approx +0.12\text{ m}), & 1.0 \le r_{\text{boot}} < 1.85 \land h_{\text{cur}} \ge -0.05
\end{cases}
$$

   - 凹坑内部同步写入空腔遮蔽 $\text{ao} = \min(\text{ao},\; 1 - 0.62(1 - r_{\text{boot}}^2)^{0.80})$。仅当 `dirty == true` 时将 `128×128` 纹理经 `assets.insert_with_id` 原地热更上传至 GPU（64 KiB/次，仅在踩出新脚印的帧触发，零 GC 与管线重建开销）。

### 3.6 UE6 Niagara 四季天气粒子与 UAF 风格化角色

- **四季天气与脚步扬雪粒子**（注册于 ECS `VfxWorld` 资源，由 `render-effects::NiagaraStage` GPU 模拟与光栅）：
  - `MeadowSummerPollen`（每 `0.35 s` 14 粒）：`SoftGlow` + `Additive` 柔和暖金光尘，配合 `curl_strength = 0.85` 慢速漂浮。
  - `MeadowAutumnLeaves`（每 `0.18 s` 26 粒）：`SparkNeedle` + `VelocityAligned` + **`SpriteBlend::AlphaBlend`**（避免高光天穹下加法混合漂白），高涡流 `curl_strength = 2.2` 与地面弹跳 `ground_bounce_y = 0.15`。
  - `MeadowWinterSnow`（每 `0.14 s` 48 粒）：大范围 `24 m × 21 m` 立体降雪区，`SoftGlow` 冷白雪片随斜风飘落。
  - `MeadowSnowStepPuff`（每次冬季落脚触发 14 粒）：锥形角 $68^\circ$ 向上喷溅的 `SmokePuff` 半透明雪尘，受重力 `-3.5 m/s²` 与空气阻力 `2.2` 快速沉降。
- **风格化 UAF 探索者角色**：加载 `assets/afterlight/dispatch.glb` 骨架与 `MotionBank`，所有部件切换为 `ShadingModel::TOON` 与猩红/炭黑/象牙白二次元旅人配色，并在 `spine` 骨骼上通过通用 `BoneSocketAttachment` 挂载斜背式暗色战术武器箱（`MeadowExplorer_GunCase`）。

---

## 4. 视觉迭代复盘、验证与 RTX 5070 实测数据

### 4.1 关键视觉问题排查与解决记录

| 迭代中发现的现象 | 根因分析 | 最终工程修复 |
| :--- | :--- | :--- |
| 树冠边缘呈生硬棱角菱形块 | 初期叶簇使用无透明贴图的纯几何菱形面片 | 生成 256×256 九瓣有机 SDF Alpha-Cutout 贴图（`alpha_cutoff = 0.48`），配合统一球顶法线形成松软手绘云团感 |
| 天空与积云在自动曝光下泛白发灰 | 天空辐射度设置过高，压高全屏直方图亮度拉低曝光 | 将天穹/云层 HDR 辐射度与 `MeadowSun = 9.5` 精确平衡，拉大天顶深钴蓝与云顶明暗反差 |
| 秋季落叶飞过亮空时呈现纯白色块 | `Additive` 混合将高亮度落叶直接叠加到亮天背景上过曝截断 | 将 `MeadowAutumnLeaves` 改为 `SpriteBlend::AlphaBlend`，保留饱满焦橙/赭红秋叶剪影 |
| 场景受光偏平、缺乏立体光影层次 | 初期太阳偏正面平射 | 调整为戏剧性 3/4 左上方斜阳 `normalize(-0.78, 0.46, 0.42)`（`exposure_ev = -0.65`），投下宽阔清透的右后方冷阴影 |
| 角色在前景奔跑时双脚下陷约 `0.55 m` | 静态物理底板位于 $y = 0.0$ 而前期前景丘陵延伸至角色路径 | `terrain_height` 在中央活动区 $r < 6.2\text{ m}$ 平滑阻尼归零至 $y = 0.0$，并确保前景土坡避开奔跑轨迹 |
| 18 秒离线录屏最末帧出现单帧跳回盛夏 | 精确 `t = 18.000 s` 时 `elapsed % 18.0 == 0.0` | `MeadowClock::cycle_time` 对 `[17.999, 18.05] s` 钳位返回 `17.999 s` |

### 4.2 运行、录屏与全量校验命令

```powershell
# 1. 启动交互式 GPUI Studio 实时观赏四季切换与角色交互
cargo run --release -p citadel-studio -- --scene meadow

# 2. 运行 Vulkan 资源生命周期与 Sync2 屏障完整性校验（零泄漏 / faults: 0）
.\target\release\citadel-studio.exe --scene meadow --validate-resources

# 3. 录制完整 18 秒三季演进与冬季 3D 雪地足迹展示视频（1280×720 @ 30 FPS）
.\target\release\citadel-studio.exe --scene meadow --record-video captures/stylized_meadow_showcase.mp4 --fps 30 --seconds 18

# 4. 静态代码检查与场景发现单测
cargo clippy -p engine-assets -p engine-shader-build -p engine-render-core -p render-effects -p render-post -p engine-runtime -p scene-meadow -p citadel-studio --all-targets -- -D warnings
cargo test -p citadel-studio --bin citadel-studio packages::tests
```

### 4.3 RTX 5070 真机实测数据（1280×720 · 18 s 完整三季实录）

| 实测指标 | 实测结果 | 说明 |
| :--- | :---: | :--- |
| **平均 Game Thread 耗时 (`GT`)** | **`0.35 ms`** | 含 `SeasonController`、760 簇交互草地、`SnowDisplacementMap` 雕刻与 UAF 动画 |
| **平均 Render Thread 耗时 (`RT`)** | **`3.19 ms`** | 含双缓冲 `GpuStylizedParams`、`SnowDisplacementMap` 增量上传与 RDG 编排 |
| **平均 RHI / GPU 提交耗时 (`RHI`)** | **`4.24 ms`（≈ 235 FPS）** | 全开启光追阴影、GI、风格化积云天空、Niagara 天气粒子与 `M_PP_SaturatedPenumbra` |
| **帧间亮度稳定性 (`Avg dLuma`)** | **`0.180 / 255`** | 跨越三季大幅色调/光照切换全程平滑无闪烁 |
| **资源生命周期验证 (`--validate-resources`)** | **`faults: 0`** | `created: 666, live: 0, destroyed: 666, checked_references: 35688` |
| **静态检查与单元测试** | **全部通过** | `clippy -D warnings` 零警告；`packages::tests` 3 场景发现断言通过 |
