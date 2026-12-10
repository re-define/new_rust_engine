# 06. Unreal Engine 5.7+ 光照系统（Direct / MegaLights / VSM / Lumen / 大气与体积）源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 六大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）光照体系源码架构

Unreal Engine `ue5-main`（5.10.0）的光照系统已演化为一个覆盖**直接多光源、虚拟阴影、实时动态全局光照与反射、以及物理大气与体积光散射**的完整 GPU-Driven 闭环，由五大协同子系统组成：**分层直接光照与 Clustered LightGrid**、**MegaLights 随机多光源**、**Virtual Shadow Maps（VSM + SMRT）**、**Lumen GI & 反射**，以及 **SkyAtmosphere / 实时 SkyLight IBL / Froxel 体积雾与体积云**。

### 1.1 分层直接光照、Clustered LightGrid 与物理面光源（LTC）

```mermaid
flowchart LR
    Lights["FSortedLightSetSceneInfo\n(Simple / Clustered / Standard / Unbatched / MegaLights)"] --> Grid["LightGridInjection.cpp\n64x64x32 对数 Froxel 网格\n(两级层次剔除 + 反向链表 + HZB + 8级 3D WorldLightGrid)"]
    Grid --> Path1["1. VSM One-Pass 投影\nShadowMaskBits (uint4, 32灯x4b)"]
    Grid --> Path2["2. ClusteredDeferredShading\n(单 Pass 局部光 + Substrate/IES)"]
    Grid --> Path3["3. Standard / Unbatched Deferred\n(方向光 / 模板体 / 接触阴影 / 光函数图集)"]
    Grid --> Path4["4. MegaLights (随机多光源)\n分层 RIS + 光可见性哈希引导 + HWRT/VSM + 去调制降噪"]
    Path1 --> Path2
    Path2 --> SceneColor["SceneColor (HDR)"]
    Path3 --> SceneColor
    Path4 --> SceneColor
```

- **四级直接光分流**（`Engine/Source/Runtime/Renderer/Private/LightRendering.cpp::RenderLights`）：预排序为 `SimpleLights`、`Clustered`（`ClusteredDeferredShadingPixelShader.usf` 单 Pass 批量求值，并结合 VSM One-Pass `ShadowMaskBits`）、`Standard/Unbatched`（方向光、模板几何体、带非图集 Light Function 或独立阴影的光源；Substrate 下外层按 `ESubstrateTileType` 排序减少 PSO 切换）与 `MegaLights`。
- **Froxel Clustered LightGrid + 3D WorldLightGrid**（`LightGridInjection.cpp`、`LightGridCommon.ush`、`LightGridCulling.ush`、`WorldLightGridInjection.usf`）：
  - 96 字节 GPU 光源记录 `FForwardLightData`（6×`float4`，含 16-bit `VirtualShadowMapId` 与 `PrevLocalLightIndex`、IES 与 Rect 贴图索引）。
  - 屏幕视锥网格默认 `64×64 px × 32` 对数深度片，支持 16-bit 索引（最高 65k 盏灯）与全局反向链表（`OutputReversedLinkedList` 消除单格硬上限并保持排序）；光源数 `> 128` 自动开启两级层次剔除（4× 粗网格预剔除），叠加每格 HZB 遮挡剔除、能量下限剪枝、锐角聚光灯分离平面测试与矩形光 4 平面测试。
  - 同步构建 **8 级相机中心 `16³` 3D `WorldLightGrid` Clipmap**，供光追 HitLighting 在世界任意空间点 O(1) 查询局部光源。
- **物理面光源解析积分**（`RectLight.ush`、`RectLightIntegrate.ush`、`CapsuleLight.ush`）：
  - **矩形光（RectLight）**：支持解析挡光板裁剪（Barn-Door Clipping）、精确多边形漫反射向量辐照度（`RectIrradianceLambert`）、**Heitz 2016 LTC**（`64×64` `GGXLTCMat/Amp` + `32×32` `SheenLTC` LUT + Hill 2016 边积分）、Mipmapped `RectLightAtlasTexture` 源贴图，以及 Ureña 2013 球面矩形等面积立体角采样（供 MegaLights/MIS 使用）。
  - **球/管状光（CapsuleLight）**：解析 `LineIrradiance` + `SphereHorizonCosWrap` 漫反射，以及沿反射射线 `R` 求最近点（`ClosestPointLineToRay`）+ 面积粗糙度归一化（`SphereSinAlpha`）的高光积分。

### 1.2 MegaLights（随机重要性采样多光源）

源码位于 `Engine/Source/Runtime/Renderer/Private/MegaLights/` 与 `Engine/Shaders/Private/MegaLights/`，用于将成百上千盏可投阴影的面光源/聚光灯压缩到固定预算（默认半分辨率 `2×2` × 4 样本 = **每全分辨率像素平均 1 条阴影射线**），支持 Opaque GBuffer/Substrate、Hair Strands、Front-Layer Translucency 与 Volumetric Fog；**注：UE 5.10 中 `MegaLights::IsEnabled` 强制要求 HWRT + Inline Ray Tracing（无 Mesh SDF 软追回退）**。

1. **13 模式 Tile 分类**（`MegaLights.ush`）：按 Substrate 4 档复杂度 × `{Standard, Rect, RectTextured}` 分类 8×8 Tile，避免简单像素承受矩形贴图光的高 VGPR 开销。
2. **分层 RIS 采样 + 可见性哈希历史引导**（`MegaLightsSampling.usf`、`MegaLightsLightTargetPDF.ush`）：
   - 对 LightGrid 中的 MegaLights 区间做 Wave 标量化遍历，以完整 BRDF + IES + LightFunction 求取感知对数目标权重 `Weight = log2(Lum + 1.0)`。
   - **历史可见性引导（`GuideByHistory`）**：重投影上一帧每 Tile **128-bit Bloom Filter（`VisibleLightHashHistory`）** + `LightPowerHistoryRatioBuffer`（检测亮度突增光源）与 **64-bit `HiddenLightHashHistory`**（标记半影区）；历史不可见光源降权至 `0.1`（历史缺失 `0.4`），并对非半影同源连续样本执行 **Ray Merging** 跳过重复追踪。
3. **混合阴影追踪**（`MegaLightsRayTracing.cpp`）：Z-Order 32×32 Wave 压缩工作队列 → 可选 VSM 按需标页 + 1 射线 VSM SMRT → 50 步 HZB 屏幕空间接触光追 → **Inline RT / RayGen（支持 `AHS` 与双 Pass `RetraceAHS` Alpha 镂空植被）** + FarField TLAS + Hair Voxel 追踪 + 远距屏幕追踪。
4. **全分辨率去调制着色与双像素向量化时空降噪**（`MegaLightsShading.usf`、`MegaLightsDenoiserTemporal.usf`、`MegaLightsDenoiserSpatial.usf`）：
   - 全分辨率按深度/法线选择有效半分辨率样本并钳制萤火虫噪点（`MaxShadingWeight = 20`），按 `GetDenoisingModulateFactors` **去调制**为漫反射与高光光照分量。
   - 时域降噪采用 `half3x2` 双像素向量化 YCoCg 5×5 邻域方差钳制（受 `ShadingConfidence` 放松）、最高 12 帧累积与 4 通道一/二阶矩；空域降噪按归一化标准差与遮挡失效自适应执行 4–8 次 Hammersley 同心圆盘双边滤波（高光按粗糙度瓣角加权），最后重新调制并入 `SceneColor`。

### 1.3 Virtual Shadow Maps（VSM + 动静分离缓存 + SMRT）

源码位于 `Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/` 与 `Engine/Shaders/Private/VirtualShadowMaps/`：

- **虚拟地址空间与 17 级方向光 Clipmap**：单张 VSM 为 **`16384 × 16384`**（`128×128` 页 × `128²` 纹素，8 级 Mip）；方向光默认 17 级 Clipmap（Level `6..22`，按页对齐平移保留缓存 `PageAddressOffset`，粗级 `15..18` 抑制动态失效），点光分配 6 立方体面、聚光/矩形光 1 面，远距局部光支持最多 `8192` 张单页 VSM。
- **双切片物理页池与动静分离缓存**（`VirtualShadowMapArray.cpp`、`VirtualShadowMapCacheManager.cpp`）：
  - 物理池默认 2,048 页 `PF_R32_UINT` **2D TextureArray（2 切片）**：**Slice 0 = Dynamic/Merged 深度**，**Slice 1 = Static-Only 深度**，配 4 链表 GPU LRU 分配器（`LRU`/`AVAILABLE`/`EMPTY`/`REQUESTED`，页保留长达 1,000 帧）。
  - **直接光栅化到脏页 + 动静合并**：Nanite 与非 Nanite 几何体结合每页 HZB 与 `8×8` `PageReceiverMasks` 剔除后，**直接原子光栅化进未缓存的物理页**（动态写 Slice 0，静态写 Slice 1），仅对脏页执行 `MergeStaticPhysicalPagesIndirectCS`（`Pool[0] = max(Pool[0], Pool[1])`）。
  - **CPU + GPU 实例级精细失效**：静止满 `FramesStaticThreshold = 100` 帧的图元晋升静态缓存；移动/形变实例经 `VSMUpdateViewInstanceStateCS` + `ProcessInvalidationQueueGPUCS`（带 HZB 遮挡剔除）仅置位重叠页的 `INVALIDATE_DYNAMIC`（静态切片完全免重画！）。
- **One-Pass 投影与 SMRT 阴影光线步进**（`VirtualShadowMapProjection.usf`、`VirtualShadowMapSMRTTemplate.ush`）：
  - 局部光通过 One-Pass 打包最多 32 盏灯 × 4-bit 至 `ShadowMaskBits`；高质量软阴影采用 **SMRT**（默认 7 条蓝噪 R2 锥/盘射线 × 8 次二次分布步进 + 自适应射线数 + 4 步屏幕接触光追 + **斜率外推深度历史 `SMRT_EXTRAPOLATE_SLOPE`** 与最优斜率偏移），并在 UE 5.10 提供可选方向光 **SPCSS** 与 **Prefiltered Distant** 远距预滤波 Clipmap。

### 1.4 Lumen 动态全局光照与反射

```mermaid
flowchart TB
    subgraph SceneCache["1. Lumen Scene 表达 (Surface Cache / World Cache)"]
        Cards["FLumenMeshCards (6 向 OBB 卡片)\n-> 4096x4096 虚拟图集 + 64 子页 Bin\n(UAV 格式别名实时压缩 BC7/BC5/BC6H)"]
        CardLight["分帧优先级直方图 (16 桶)\n1/32 直接光 + 1/64 多反弹 Radiosity (4x4 探针)"]
        Cards --> CardLight
    end

    subgraph WorldRC["2. 持久世界空间 Radiance Cache"]
        RC["4 级相机 Clipmap (48^3) -> 128x128 探针图集\n每帧 100 探针预算 (32x32 追踪) + 时空滤波"]
    end

    subgraph Gather["3. Screen Probe Final Gather + Short-Range AO"]
        SP["16x16 均匀探针 + 自适应边缘探针\n8x8 BRDF/Lighting PDF 结构化重要性采样"]
        Trace["级联追踪: HZB 屏幕追踪 ->\nSWRT (MeshSDF + 252^3 GlobalSDF) 或\nHWRT (Inline/RayGen + SER + HitLighting)"]
        SRAO["半分辨率 HZB Short-Range AO / Bent Normal\n(GTAO 2x3 切片 + 可选 32-bit VisibilityBitmask)"]
        SP --> Trace --> Filter["3-Pass 探针空域滤波 -> SH3/八面体辐照度\n-> Tile 分类积分 + 10 帧时域 FastUpdateMode"]
    end

    subgraph Refl["4. Lumen Reflections"]
        R1["8x8 Tile 分类 + Visible GGX 射线 -> HZB/SWRT/HWRT\n-> 3 阶段降噪 (BRDF Resolve / YCoCg 时域 / 方差双边空域)"]
    end

    CardLight --> Trace
    CardLight --> RC
    RC --> Trace
    CardLight --> R1
    SRAO --> Filter
```

- **Surface Cache 与新一代 World Cache**（`LumenSceneData.h`、`LumenSurfaceCache.cpp`、`LumenSurfaceCacheFeedback.cpp`、`LumenWorldCache.h`）：
  - `4096×4096` 虚拟图集按 `128×128` 物理页 + 64 档子页 `FPageBin`（最小 `8×8`）分配；通过 UAV 格式别名实时压缩为 `BC7`（Albedo）、`BC5`（Normal）、`BC6H`（Emissive）；追踪着色器以 `16×16` 逆 Morton 抖动写反馈，经 GPU 哈希表压缩异步读回驱动 LRU 流式捕获。`ue5-main` 同时新增了可选空间哈希网格 **`FLumenWorldCacheViewContext`** 替代 Surface Cache 光照。
  - **分帧直接光 + 无限次反弹 Radiosity**（`LumenSceneLighting.cpp`、`LumenRadiosity.cpp`）：16 桶优先级直方图每帧更新 `1/32` 直接光与 `1/64` Radiosity（每 4 纹素放半球 `4×4` 探针，4 帧时域累积），实现多反弹漫反射能量传播。
- **SWRT vs HWRT**：SWRT 按 `HZB 屏幕追踪 → Wave 压缩 MeshSDF+高度场 → 252³ GlobalSDF Clipmap → Radiance Cache/SkyLight` 级联；HWRT 支持 Inline RT / Indirect RayGen、**SER（Shader Execution Reordering）** 及 3 档 `HitLightingMode`（`SurfaceCache` / `HitLighting` / `HitLightingForReflections`）。
- **Screen Probes + Radiance Cache + Short-Range AO + Reflections**（`LumenScreenProbeGather.cpp`、`LumenRadianceCache.cpp`、`LumenScreenSpaceBentNormal.cpp`、`LumenReflections.cpp`）：
  - `16×16` 均匀探针 + 自适应边缘探针，按 `8×8` BRDF/Lighting PDF 做结构化重要性采样；远距光线查询 4 级 `48³` 持久世界空间 `Radiance Cache`（最多 `16,384` 探针，100 探针/帧预算）。
  - 半分辨率 `LumenScreenSpaceBentNormal.usf` 以 HZB GTAO（或 HWRT）补齐 `16×16` 探针丢失的高频接触遮蔽与 Bent Normal（含可选 32-bit `VisibilityBitmask` 处理薄遮挡物与多反弹反照率补偿）。
  - 反射对粗糙度合格的 8×8 Tile 执行 Visible GGX 追踪 + 3 阶段降噪（5 样本 BRDF 重加权 Resolve → 双重虚拟命中深度重投影的 YCoCg 5×5 时域累积 → 方差驱动 Hammersley 同心盘空域滤波）。

### 1.5 SkyAtmosphere、实时 SkyLight IBL、Froxel 体积雾与体积云

- **Bruneton / Hillaire 5-LUT 物理大气**（`SkyAtmosphereRendering.cpp`、`SkyAtmosphere.usf`）：完整瑞利/米氏/双层臭氧吸收与行星曲率，计算 5 张 LUT（异步计算 + 状态版本化）：① Transmittance (`256×64`)、② Multi-Scattering (`32×32`，无穷几何级数)、③ Distant Sky Light (`1×1`，6 km 高度 64 方向积分)、④ Sky-View (`192×104`，含 VSM/云阴影)、⑤ Camera Aerial Perspective 3D 体积 (`32×32×16`，96 km 平方分布)。
- **12 状态分帧实时 SkyLight 捕获**（`ReflectionEnvironmentRealTimeCapture.cpp`）：实时将大气、天空盒、半分辨率体积云与高度雾捕获至 `PF_FloatRGBA` 立方体贴图，分 12 帧完成 Mip 降采样、GGX 粗糙度预滤波卷积（`FConvolveSpecularFaceCS`）与 3 阶球谐漫反射辐照度（`FComputeSkyEnvMapDiffuseIrradianceCS`）并原子翻转双缓冲。
- **Froxel 体积雾**（`VolumetricFog.cpp`、`VolumetricFog.usf`）：`16px × 64` 指数 Z 切片视锥 Froxel 网格 + 最小保守深度防穿墙漏光；汇聚高度雾、局部雾体、局部阴影光、LightGrid、**MegaLightsVolume**、**Lumen 透明 GI 体积**与云阴影，经 3D Halton 抖动 + `0.9` 时域重投影（历史失效 4× 超采样）+ Frostbite 能量守恒前向后积分。
- **物理体积云**（`VolumetricCloudRendering.cpp`、`VolumetricCloud.usf`）：行星云壳光线步进（Wrenninge 多散射倍频程 + 双瓣 Henyey-Greenstein 相函数 + 空空间跳过），经四分之一分辨率时域重建目标（VRT）渲染，并投射 `2048²` `VolumetricCloudShadowMap` 与 `VolumetricCloudSkyAO` 回馈大气、体积雾与地表光照。

---

## 2. `new_rust_engine` 光照、阴影、降噪与大气管线源码现状

管线编排位于 [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs)（`DirectionalShadowAlgorithm → PhysicalLightingAlgorithm → RelaxAtrousDenoiser → AerialSkyEffectsModule → TaaAndAcesPostStage`）：

- **光源实体与 GPU 布局**（[light.rs](../../crates/engine-world/src/light.rs)、[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs)、[common.slang](../../shaders/common.slang)）：
  - 原生实现**光源即实体**（7 种 `LightKind`：`Directional` / `Point` / `Spot` / `RectArea` / `DiskArea` / `TubeArea` / `Hemisphere`），打包为 64 字节缓存行对齐 `GpuLight`（上限 512 盏），坐标全部转换至相机相对 `f32`；主太阳/月亮方向光固定占槽位 `0` 对齐 `ShadowMaskSlot`。
  - *真实缺口*：`LightComponent` 上已声明的 `ies_profile` 与 `cookie_tex` 从未上传或采样。
- **直接光照、SGGX 植被与解析天空 IBL**（[render-lighting/src/lib.rs](../../crates/render-lighting/src/lib.rs)、[lighting_direct.slang](../../shaders/lighting_direct.slang)）：
  - **亮点**：完整移植了 UE5 解析 **SGGX 微表面双面植被 BRDF**（`evalSggxFoliageBrdf`），从 `GBuf_Normal.xyz` 向量长度零额外通道还原体素 `ndf_alpha` 并输出背光透射与各向同性环境光融合；同步支持 GGX PBR、2 段 Toon、双面植被与自发光。
  - **真实缺口**：
    1. **无任何光源剔除**：单一 `[8,8,1]` 全屏 Pass 对每像素线性遍历全部 `lightCount` 盏灯；仅槽位 `0`（主方向光）采样 `ShadowMaskSlot`，其余方向光与**全部局部光均无阴影**。
    2. **面光源为经验近似**：`Point`/`Spot` 忽略 `radius`；`RectArea`/`DiskArea` 忽略 `height` 并使用 `areaBoost` 点光启发式（无 LTC/多边形积分）；`TubeArea` 取线段到 `P`（而非反射射线 `R`）的最近点且忽略 `radius`。
    3. **无动态 GI、无场景反射、无接触 AO、无预滤波 IBL**：间接漫反射直接每像素调用解析 `evalCelestialSky()` + 常量 `groundBounce` + 简单世界高度渐变 `cavityAo`（仅体素植被自带烘焙 26 邻域 AO）；间接高光仅按完美镜面 `reflect(-V, N)` 查一次天空并线性乘 `lerp(1.0, 0.28, rough)`。
- **双级联 + 5 级 VSM 与体素砖阴影**（[render-shadow/src/lib.rs](../../crates/render-shadow/src/lib.rs)、[vsm_mark.slang](../../shaders/vsm_mark.slang)、[vsm_allocate.slang](../../shaders/vsm_allocate.slang)、[vsm_populate.slang](../../shaders/vsm_populate.slang)、[shadow_mask.slang](../../shaders/shadow_mask.slang)、[brick_shadow_mesh.slang](../../shaders/brick_shadow_mesh.slang)、[brick_shadow_frag.slang](../../shaders/brick_shadow_frag.slang)）：
  - **亮点**：支持 3 路阴影投射器并行光栅化（传统网格 Worker Secondary CmdBuf + `VK_EXT_mesh_shader` 粗 Cluster DAG + 远景 `4×4×4` 稀疏体素砖 `ReverseBrickBits` 3D DDA 阴影）；5 级世界页对齐 VSM（实际分配 `2048×2048` `R32_SFLOAT` = 256 块 `128²` 物理页，160 脏页/帧配额，注：部分源码注释仍写旧值 `2048×1024`/128 页）配合 12-bit 量化太阳方向哈希使静态太阳达 100% 命中且零漂移。
  - **关键架构断层**：
    1. **`vsm_populate.slang` 是从级联重采样而非直接光栅化**：每帧仍全量光栅化 `2048²` Near（±100m）与 Far（±720m）两张级联，`vsm_populate` 仅以静态 `[16,16,160]` 派发把级联深度重投影拷贝到脏物理页——未能通过缓存省掉阴影几何绘制，且 L0 实际精度被 Near 级联的 `~9.8 cm/texel` 卡住（低于标称 `6.25 cm`）。
    2. **无动静切片分离与动态物体失效**：当相机和太阳静止时，移动的 NPC、物理刚体与风动树木会在已缓存的 VSM 页中残留旧影；`vsm_allocate.slang` 的分配/淘汰主循环仍由单线程 `lane == 0` 串行执行；`shadow_mask.slang` 仅做页内 `[0..127]` 钳制的 9-Tap Poisson PCF（无跨页采样、无接触硬化 SMRT）。
- **降噪、大气云雾与后处理**（[denoise_atrous.slang](../../shaders/denoise_atrous.slang)、[sky_effects.slang](../../shaders/sky_effects.slang)、[day_night.rs](../../apps/citadel-studio/src/day_night.rs)、[post_taa_aces.slang](../../shaders/post_taa_aces.slang)）：
  - `RelaxAtrousDenoiser` 目前仅为单次固定步长 `step = 2px` 的 3×3 空域滤波（仅过滤 `RawIndirect`），无时域累积与方差引导。
  - 天空为解析渐变 + 星点；峡湾高度雾无阴影与局部光散射；悬崖云雾为全分辨率 8 步 `cloudFbm`（静态屏幕哈希抖动、硬编码峡谷墙偏置 `abs(wp.x)`、无自阴影/投射阴影）。
  - `day_night.rs` 具备平滑的 24 小时 6 阶段天体轨道；`post_taa_aces.slang` 将 5-Tap Catmull-Rom TAA、单 Pass `3×3`（1px 半径）Bloom、4-Tap CAS、固定 EV 与 Narkowicz ACES 融合于单 Pass，但缺少多级 Bloom 金字塔、亮度直方图自动曝光，且天空像素 `vel = 0` 导致旋转相机时云雾/星点无法重投影。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`）光照体系 | `new_rust_engine`（当前实现） |
| :--- | :--- | :--- |
| **光源结构与剔除** | 96B `FForwardLightData`（上限 65k+，含 IES/光函数/Rect 图集）+ `64×64×32` 两级层次 Froxel LightGrid + 8 级 `16³` 3D `WorldLightGrid` | 64B `GpuLight`（上限 512，IES/Cookie 未接 GPU）+ **无空间剔除**，全屏每像素 `O(N_lights)` 线性循环 |
| **面光源与多光源** | Heitz 2016 LTC 矩形光 + 挡光板 + 球面矩形采样 + `CapsuleLight` 射线最近点；**MegaLights**（13 Tile 模式 / 分层 RIS / 128-bit 可见性哈希引导 / HWRT+VSM / 去调制时空降噪） | `Point`/`Spot`/`Tube` 忽略半径、`Rect`/`Disk` 为经验点光近似且忽略高度；无 MegaLights 随机多光源路径 |
| **阴影系统（VSM）** | `16384²` 虚拟图（17 级方向光 + 局部点/聚/矩光 + 8192 单页远光）+ **双切片动静物理池** + 直接 Nanite/非 Nanite 脏页光栅化 + GPU 失效 + One-Pass `ShadowMaskBits` + **SMRT / SPCSS** | 5 级方向光 VSM（`2048²` 单切片 256 页）+ Far 级联回退（**无局部光阴影**）；由每帧全量光栅化的 Near/Far 级联重投影填充（无动静分离与动态失效）；页内钳制 9-Tap PCF |
| **间接 GI 与反射** | **Lumen**：4K BC7/BC5/BC6H Surface Cache（或 World Cache）+ 分帧直光/Radiosity 多反弹 + `16×16` 屏幕探针 & 重要性采样 + 4 级 `48³` Radiance Cache + SWRT/HWRT(SER) + 3 阶段反射降噪 | 解析天空函数 `evalCelestialSky()` + 常量地面反弹 + 单镜面天空采样（无反弹 GI、无场景反射、无预滤波 IBL 立方体/SH） |
| **接触 AO 与降噪** | 半分辨率 HZB GTAO / HWRT Bent Normal（32-bit 位掩码）+ 专用 GI 10 帧时域（`FastUpdateMode`）+ 反射 YCoCg 5×5 方差时空降噪 | 简单世界高度线性渐变 `cavityAo`（仅体素有烘焙 26 邻域 AO）；`denoise_atrous.slang` 仅 1 次 `step=2px` 空域滤波 |
| **大气、体积雾与云** | Bruneton/Hillaire 5-LUT 物理大气 + 12 帧分片实时 SkyLight 立方体/SH + `16px×64` Froxel 体积雾（阴影/局部光/Lumen/MegaLights 注入）+ Wrenninge 多散射 VRT 体积云与 `2048²` 云影图 | 解析天空梯度 + 无阴影指数高度雾 + 全分辨率 8 步 `cloudFbm` 悬崖雾（静态抖动、硬编码峡谷掩码、无投射阴影） |
| **曝光与后处理** | TSR/TAA + 亮度直方图自动曝光 + 多级金字塔/FFT Bloom + ACES/AgX | 单 Pass 5-Tap Catmull-Rom TAA + 1px `3×3` Bloom + CAS + 固定 EV + ACES；天空速度归零 |

---

## 4. `new_rust_engine` 演进路线建议

### P0 — 立刻显著提升画质与正确性（低复杂度、高收益）
1. **半分辨率 HZB Short-Range AO + Bent Normal**：复用现有 `HiZPyramidBuf` 实现对标 `LumenScreenSpaceBentNormal.usf` 的 2×3 切片 GTAO 水平线搜索 + 时域 3×3 方差钳制，彻底消除三角形架构/角色脚底“漂浮感”。
2. **修复后处理三大短板（[post_taa_aces.slang](../../shaders/post_taa_aces.slang)）**：用 `view_proj`/`prev_view_proj` 为天空像素补算解析相机旋转速度矢量（消除云雾/星点拖影）；将 1px `3×3` Bloom 拆为 6 级 Dual-Kawase 升降采样金字塔；增加 64-Bin 对数亮度直方图实现 24 小时昼夜平滑自动曝光。
3. **补齐物理面光源（LTC + Capsule）与 IES/Cookie**：为 `RectArea`/`DiskArea` 接入 64×64 Heitz LTC LUT，为 `Point`/`Spot`/`TubeArea` 实现 `ClosestPointLineToRay` 与半径粗糙度归一化，并将 `LightComponent` 已有的 `ies_profile`/`cookie_tex` 接入 Bindless 槽。

### P1 — 真正解锁 VSM 缓存红利、多光源扩展与物理大气/体积雾
4. **将 VSM 升级为真正直接脏页光栅化 + 动静双切片 + SMRT**：
   - 将 `vsm_pool` 升为 2 层 `R32_UINT` 2D 数组（Slice 0 动态、Slice 1 静态），复用 `snapshot.rs` 已追踪的 `is_dynamic_transform` 驱动 GPU 脏页失效；将粗 DAG / 体素砖 / 传统阴影直接光栅化进未缓存物理页（淘汰每帧全量双级联渲染），并将 `vsm_allocate` 并行化、`vsm_populate`/合并改用真正 `vkCmdDispatchIndirect`。
   - 取消 `shadow_mask.slang` 的页内钳制，支持跨页查询 + 4 步屏幕 HZB 接触阴影 + 4–7 射线 **SMRT** 实现真实接触硬化软影。
5. **3D Froxel Clustered LightGrid + 局部光 VSM One-Pass**：构建 `64×64×32` 视锥光源网格（复用 `HiZPyramidBuf` 做格级剔除）共享给直接光与体积雾，并将点/聚/矩形光接入 VSM One-Pass `ShadowMaskBits`。
6. **Bruneton/Hillaire 4-LUT 物理大气 + 实时分帧 SkyLight 立方体/SH + Froxel 体积雾**：替换 `evalCelestialSky()` 为 4 张物理 LUT + 64³–128³ 动态天空立方体贴图（GGX 预滤波 + 3 阶 SH + Split-Sum BRDF LUT），并构建 `160×90×64` 视锥 Froxel 体积雾采样 VSM 与 LightGrid（在圣殿拱门与峡湾绝壁间呈现真实丁达尔光束）。

### P2 — 迈向 Lumen / MegaLights 级次世代全局光照与体积云
7. **升级 `render-denoise` 为真实 SVGF/ReLAX 时空方差降噪器**，先基于现有 `HiZPyramidBuf` + 上帧 `TaaHistory` 落地 **HZB 屏幕空间反射（SSR）与 SSGI**（立即可让 Kovir 峡湾水面与雪崖呈现真实反射与弹射色溢）。
8. **世界空间辐射缓存 / `VK_KHR_ray_query` 内联光追 + 轻量化 MegaLights**：在 Froxel LightGrid + 时空降噪基础上，引入半分辨率分层 RIS + 可见性哈希引导多光源，以及相机中心 3D 辐射缓存 / 内联光追补齐屏幕外多反弹 GI；同步将悬崖云雾升级为四分之一分辨率 4×4 时域重建体积云（24–48 步 + 多散射近似 + `512²` 云影图）。
