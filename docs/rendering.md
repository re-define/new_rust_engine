# 渲染管线全景架构（Rendering Pipeline Panorama）

> **覆盖层级**：Layer 1 [`engine-rhi`](./modules/engine-rhi.md) $\to$ Layer 2 [`engine-rhi-vulkan`](./modules/engine-rhi-vulkan.md) $\to$ Layer 3 [`engine-render-core`](./modules/engine-render-core.md) $\to$ Layer 4 全部 8 个 `render-*` 特性渲染包  
> **关联专题**：[**全 GPU Pass 算法与数学手册**](./gpu-passes-algorithms.md) · [系统图与 RDG 编译器](./system-graphs.md) · [GPU 显存与瞬态别名](./gpu-memory.md) · [几何 / 材质 / 纹理管线](./geometry-material-texture.md) · [连续 LOD（CLOD）](./clod.md) · [NDAG 裁剪与光栅化](./ndag-culling.md) · [统一遍历状态机](./traversal.md) · [场景基准](./scenes.md)

`NewRustEngine` 采用以 **64 位可见性缓冲（Visibility Buffer 64）**、**统一三角 + SGGX 稀疏体素虚拟几何（NDAG v12）**、**声明式四阶段自动编译 RDG（`GpuSystemGraph`）** 与 **硬件内联光线追踪（NV CLAS / 跨厂商 KHR BLAS）** 为核心的现代 GPU-Driven 延迟渲染架构。全管线由 `engine-runtime` 在 [`crates/engine-runtime/src/render_systems.rs`](../crates/engine-runtime/src/render_systems.rs) 的 `default_render_systems()` 中按纯数据契约装配，全部 8 个 `render-*` 特性包之间严格**零直接依赖**，其中 6 个包在生产依赖中**零直连 Vulkan / `ash`**。

---

## 1. 四层解耦架构与代码布局

| 架构层级 | Crate / 模块手册 | 核心职责 | 关键源文件 |
| :--- | :--- | :--- | :--- |
| **Layer 1: 后端无关 RHI 契约** | [`engine-rhi`](./modules/engine-rhi.md) | 8 类透明 64-bit 句柄、位掩码半格代数、4 级光追能力分级 `RayTracingTier`、4B LE 特化常量、Dynamic Rendering 与 Sync2 `BarrierPlan`、外部内核 `ExternalDispatch` | [`crates/engine-rhi/src/lib.rs`](../crates/engine-rhi/src/lib.rs) |
| **Layer 2: Vulkan 1.3 显式后端** | [`engine-rhi-vulkan`](./modules/engine-rhi-vulkan.md) | 三硬件队列 + 四时间线信号量（$T_G, T_C, T_X, T_F$）DAG 提交、Sync2 全局内存屏障折叠（-48~50%）、跨厂商 KHR BLAS + NV CLAS 共享模板、100 ms 防拖放死锁交换链、单调代次 `ResourceValidation` | [`crates/engine-rhi-vulkan/src/device.rs`](../crates/engine-rhi-vulkan/src/device.rs)、[`rhi_thread/submit.rs`](../crates/engine-rhi-vulkan/src/rhi_thread/submit.rs)、[`convert/barriers.rs`](../crates/engine-rhi-vulkan/src/convert/barriers.rs) |
| **Layer 3: 渲染内核与 Render ECS** | [`engine-render-core`](./modules/engine-render-core.md) | 双 ECS 增量快照、1024 m LWC `GpuSceneCache`、$8\times 8\times 8$ 空间哈希多视图粗剔除、`RayScene` 双后端光追 + `FarFieldTlas`、16 节点 `RenderSystemGraph` + 四阶段 `GpuSystemGraph`、`.ndag` 几何流送、SVT/RVT 虚拟纹理、STBN/BRDF/LTC 查找表 | [`crates/engine-render-core/src/systems.rs`](../crates/engine-render-core/src/systems.rs)、[`gpu_scene.rs`](../crates/engine-render-core/src/gpu_scene.rs)、[`rdg.rs`](../crates/engine-render-core/src/rdg.rs)、[`ray_scene.rs`](../crates/engine-render-core/src/ray_scene.rs) |
| **Layer 4.1: 几何可见性** | [`render-geometry`](./modules/render-geometry.md) | 两趟 Reverse-Z Hi-Z 遮挡剔除、8-Way BVH 双层融合遍历、硬光栅 Mesh Shader + 24.8 定点软件光栅、对数深度分桶 SGGX 体素砖 DDA，输出 `vis64_buf` 与双金字塔 `HiZFinal` | [`crates/render-geometry/src/schedule.rs`](../crates/render-geometry/src/schedule.rs)、[`culling.rs`](../crates/render-geometry/src/culling.rs)、[`raster.rs`](../crates/render-geometry/src/raster.rs) |
| **Layer 4.2: 材质分桶与解析** | [`render-material`](./modules/render-material.md) | $8\times 8$ 莫顿瓦片 Per-Pixel Shading Bins（7 个特化材质分桶）、0.5 B/px `ShadingMask`、解析重心坐标与屏幕偏导数、有界 16 寄存器 SSA 字节码解释器、16 B/px 精简 GBuffer 与深度锚定双帧运动矢量 | [`crates/render-material/src/lib.rs`](../crates/render-material/src/lib.rs)、[`shaders/material_resolve.slang`](../shaders/material_resolve.slang)、[`shaders/material_eval.slang`](../shaders/material_eval.slang) |
| **Layer 4.3: 主方向光阴影** | [`render-shadow`](./modules/render-shadow.md) | 运行时互斥双路径：硬件 Inline RayQuery 主阴影（零 VSM 显存、精确锥形足迹 Alpha-Cutout）vs 5 级相机中心 VSM Clipmap + 远景级联（绝对光空间滚动复用、6×3 SMRT + 12-tap PCF + 4 步接触阴影） | [`crates/render-shadow/src/schedule.rs`](../crates/render-shadow/src/schedule.rs)、[`vsm_state.rs`](../crates/render-shadow/src/vsm_state.rs)、[`shaders/shadow_mask.slang`](../shaders/shadow_mask.slang) |
| **Layer 4.4: 全场景物理光照** | [`render-lighting`](./modules/render-lighting.md) | 物理大气 LUT + L2 SH + 分帧 GGX IBL、半分辨率 HZB GTAO、16×10×24 视锥光簇、MegaLights 随机局部光（RIS + 时间导向 + 屏幕预追踪 + 解调滤波）、24 级世界哈希辐射度缓存 `WorldCache` + `Gi12` / `RadianceCache` 或 6 级 `IrradianceField` | [`crates/render-lighting/src/schedule.rs`](../crates/render-lighting/src/schedule.rs)、[`direct.rs`](../crates/render-lighting/src/direct.rs)、[`cache.rs`](../crates/render-lighting/src/cache.rs)、[`gi.rs`](../crates/render-lighting/src/gi.rs) |
| **Layer 4.5: 模块化时空降噪** | [`render-denoise`](./modules/render-denoise.md) | 三缝合点热切换降噪：`TemporalShadow`（切平面验证 + 4 邻域方差裁剪）、`RelaxAtrous`（步长 2 间接漫反射 À-Trous 滤波与光照合成）、`TemporalReflections`（3×3 波瓣重构 + 虚像视差重投影 + 3D 终点校验） | [`crates/render-denoise/src/schedule.rs`](../crates/render-denoise/src/schedule.rs)、[`lib.rs`](../crates/render-denoise/src/lib.rs)、[`temporal.rs`](../crates/render-denoise/src/temporal.rs) |
| **Layer 4.6: 光学效应与介质** | [`render-effects`](./modules/render-effects.md) | 4 切片周期平流云、Wavefront 混合反射（SSR + RT + 远场缓存 + 可选 ReSTIR）、物理电介质折射透射（Snell/Fresnel/Beer-Lambert/TIR）、大气合成与 $13^3$ PCG 顺序无关粒子 | [`crates/render-effects/src/schedule.rs`](../crates/render-effects/src/schedule.rs)、[`reflections.rs`](../crates/render-effects/src/reflections.rs)、[`transmission.rs`](../crates/render-effects/src/transmission.rs) |
| **Layer 4.7: 重建与后处理** | [`render-post`](./modules/render-post.md) | 外部超分引导导出 `ReconstructionGuides`、感知 GCS 空间 Catmull-Rom TAA / 外部 `ExternalDispatch` 适配、64 桶 24 EV 自动曝光、6 级 Dual-Kawase/Jimenez 辉光金字塔、Post-TAA CAS 锐化 + ACES Filmic + sRGB 输出 | [`crates/render-post/src/lib.rs`](../crates/render-post/src/lib.rs)、[`reconstruct.rs`](../crates/render-post/src/reconstruct.rs)、[`shaders/post_taa_aces.slang`](../shaders/post_taa_aces.slang) |
| **Layer 4.8: 可选神经重建** | [`render-ngx`](./modules/render-ngx.md) | 可选 Win64 MSVC NVIDIA NGX C++17 桥接（`--features dlss`）：DLAA / DLSS-SR / DLSS-RR（32 相位 Halton、Preset E），三级自动原生回退（无 SDK $\to$ 启动失败 $\to$ 帧内 `SpatialResolve` 零黑帧回退） | [`crates/render-ngx/src/lib.rs`](../crates/render-ngx/src/lib.rs)、[`native.rs`](../crates/render-ngx/src/native.rs)、[`bridge.cpp`](../crates/render-ngx/src/bridge.cpp) |

---

## 2. 端到端全帧渲染管线图（Mermaid）

下图完整刻画一帧数据从游戏线程快照提取，经 `RenderSystemGraph` 16 个核心前置系统与全部 8 个 `render-*` 特性包录制，最终在 `GpuSystemGraph` 与 `RhiThread` 上跨三硬件队列执行的完整拓扑：

```mermaid
flowchart TD
    subgraph GT["Game Thread (engine-world -> engine-render-core)"]
        Snap["ExtractionCache::extract (块版本复用 / FastGeo / StaticFrame + Handoffs) -> Immutable RenderSnapshot"]
    end

    subgraph CorePre["RenderSystemGraph 内建帧前系统 (engine-render-core)"]
        FB["FeedbackReceive (收回 N-2 反馈 & 已用页位图)"]
        Pools["AssetChanges -> GeometryPool -> SurfacePool"]
        Sync["SkinUpload & LightUpload -> InstanceSync (1024m LWC + 128B 补丁 + 8x8x8 空间哈希)"]
        Stream["GeometryPrefetch -> ViewUniforms -> SceneTransfer -> TextureStreaming (SVT/RVT) & GeometryStreaming (FixupChunk)"]
        Ray["RayScene (NV CLAS SharedWind / KHR BLAS + FarFieldTlas)"]
        Bind["BindTargets (1D 动态瞬态堆 TransientTargetPool + Blackboard)"]
        FB --> Pools --> Sync --> Stream --> Bind
        Sync --> Ray --> Bind
    end

    subgraph GeoMat["1. 可见性与材质阶段 (render-geometry & render-material)"]
        P1["Phase::Main (上帧 HiZFinal -> BVH8 -> HW Mesh + SW 24.8 + 分桶 SGGX 砖 -> HiZMid)"]
        P2["Phase::Recovery (本帧 HiZMid -> 延迟恢复 -> HW/SW 增量叠加 -> HiZFinal + nearest)"]
        Bins["Per-Pixel Shading Bins (8x8 Morton Count -> Reserve -> Scatter -> 7 路 Indirect 材质解析)"]
        P1 --> P2 --> Bins
    end

    subgraph ShadEnv["2. 阴影与异步环境计算 (render-shadow & render-lighting & render-denoise)"]
        Env["AsyncCompute Wave (CloudField -> SkyLUT/IBL, 半分辨率 GTAO, 16x10x24 LightGrid)"]
        Shad{"RayShadows vs 5级 VSM"}
        TShad["TemporalShadow (切平面校验 + 4邻域方差裁剪 -> FilteredShadow)"]
        WGrid["WorldLightGrid + WorldOccluders (3轴修订前缀)"]
        Shad --> TShad
    end

    subgraph Light["3. 直接光、MegaLights 与多层级 GI (render-lighting & render-denoise)"]
        Direct["MegaLights (4槽分层CDF RIS + 屏幕预追踪/RT -> DirectLighting -> 解调双叶时空滤波)"]
        WC["WorldCache (24级对数哈希 + 3跳路径追踪传播)"]
        GI{"IndirectMode: Gi12+RadianceCache vs 6级 IrradianceField"}
        Atrous["RelaxAtrous (步长2间接漫反射 À-Trous 滤波 + 合成 -> ResolvedLighting)"]
        Direct --> WC --> GI --> Atrous
    end

    subgraph Effects["4. 光学反射、透射与大气合成 (render-effects & render-denoise)"]
        Refl["ReflectionTrace (SSR + RT + 远场缓存 + 可选 ReSTIR) -> TemporalReflections (虚像视差重投影)"]
        Surf["ReflectionComposite -> Transmission (Snell/Fresnel/Beer-Lambert/TIR)"]
        Guides["ReconstructionGuides (AsyncCompute 导出深度/反向运动/瘦身 6 路 RR 引导)"]
        Atmo["AtmosphereComposite (SkyView + 3D 空中透视) -> PCG WorldScatter & Order-Independent Particles -> HdrColor"]
        Refl --> Surf --> Guides --> Atmo
    end

    subgraph Post["5. 重建、自动曝光与显示输出 (render-post & render-ngx)"]
        Rec{"Native TAA (GCS + Catmull-Rom) vs render-ngx ExternalDispatch (DLAA/DLSS-SR/DLSS-RR)"}
        Exp["ExposureHistogram (64桶 24EV) -> ExposureAdapt (非对称时间适应)"]
        Bloom["6级 BloomPyramid (Mip0 13-tap Karis -> Down1..5 -> Up4..0 Dual-Kawase)"]
        TM["CasBloomAcesTonemap (Post-TAA CAS + 0.065*Bloom + 2^EV + ACES Filmic + sRGB -> LdrOutput)"]
        Rec --> Exp --> TM
        Rec --> Bloom --> TM
    end

    subgraph Submit["6. RDG 编译与 RHI 多队列异步提交"]
        RDG["GpuSystemGraph::compile (死Pass裁剪 -> Fork/Join -> 瞬态别名 -> Barrier/Merge)"]
        RHI["RhiThread (QX DMA + QG Graphics + QC AsyncCompute + Sync2 全局屏障折叠 -> Present)"]
        RDG --> RHI
    end

    Snap --> CorePre --> GeoMat
    Bins --> Shad
    Bins --> Env
    Bins --> WGrid
    TShad --> Direct
    Env --> Direct
    WGrid --> WC
    Atrous --> Refl
    Atmo --> Rec
    Guides --> Rec
    TM --> Submit
```

---

## 3. 全链路核心数学模型与物理推导

### 3.1 坐标精度、Reverse-Z 投影与 `VisBuffer64` 原子竞争

1. **大世界坐标（LWC）1024 m 量化与相机相对投影**：[`GpuSceneCache::sync_instances`](../crates/engine-render-core/src/gpu_scene/sync.rs) 在双精度下计算相对平移并维护步长 $1024\text{ m}$ 的量化场景原点 $\mathbf{O}_{\text{scene}}$，使静态实例 112 B `GpuDrawInstance` 在同一 $1024\text{ m}$ 格内严格 bit-identical；相机采用 Vulkan Reverse-Z 无限远投影（$z_{\text{near}} \mapsto 1,\; z_\infty \mapsto 0$），将 23 位浮点尾数指数级分布于远距空间：

$$
P_{\text{revZ}} = \begin{bmatrix}
\frac{f}{\text{aspect}} & 0 & j_x & 0 \\
0 & -f & j_y & 0 \\
0 & 0 & 0 & n \\
0 & 0 & -1 & 0
\end{bmatrix}, \qquad f = \frac{1}{\tan(\text{fov}_y / 2)}, \qquad n = \max(\text{near}, 0.05)
$$

2. **统一 64 位可见性缓冲（`vis64_buf`）**：由于 $[0,1]$ 内非负 IEEE-754 单精度浮点按位解释为 `u32` 严格单调保序，硬件光栅器（传统 FS、Mesh Shader FS）与计算软件光栅器（24.8 定点微三角形 CS、3D DDA 体素砖 CS）通过同一原子最大值完成深度测试与图元写入：

$$
K(z, \text{vis\_id}) = (\operatorname{asuint}(z) \ll 32) \mid \text{vis\_id}, \qquad \text{vis64}[p] \leftarrow \max\bigl(\text{vis64}[p],\; K(z, \text{vis\_id})\bigr)
$$

低 32 位 `vis_id` 按最高 2 位区分 4 类图元：`00` 为 DAG 三角形（1b pass + 22b cluster_slot + 7b tri）、`01` 为 $4\times 4\times 4$ SGGX 体素砖（1b pass + 1b soft + 19b job + 3b brick + 6b voxel bit）、`10` 为传统宽索引网格、`11` 为传统直连网格（`prim_id < 8192`）。

### 3.2 两趟 Hi-Z、NDAG 切线误差与软/硬融合光栅

- **两趟 Reverse-Z 保守 Hi-Z**：Pass 1 消费上一帧 `HiZFinal`（对动态/蒙皮体经 `previousPart` 与相机平移差 $\mathbf{p}_{\text{cam}}^{(t)} - \mathbf{p}_{\text{cam}}^{(t-1)}$ 重投影）并将被判遮挡条目（$z_{\text{obj}} + 1.2\times 10^{-5} < z_{\text{hiz}}$）推入延迟队列；Pass 1 光栅完成后立刻构建 `HiZMid`，Pass 2 对本帧 `HiZMid` 重测延迟队列并增量叠加，最后构建 `HiZFinal`（启用 `screen_first` 时同步构建最大值金字塔 `nearest`）。
- **精确屏幕投影误差与流式反馈**：对 LOD 包围球 $(\mathbf{c}, r)$ 计算径向轮廓切线角余弦 $\cos\theta_{\mp} = \frac{z t \mp \ell r}{\max(d^2, 10^{-12})}$ 与近平面裁剪有效距离 $D_{\min,\max}$，结合 Gram 矩阵无穷范数尺度上界 $s_{\text{lod}} = \operatorname{extentScale}(\mathbf{M})$ 得到像素误差 $\varepsilon_{\text{px}} = \varepsilon_{\text{world}} \cdot \frac{s_{\text{lod}} f_{\text{px}}}{\max(D_{\min}, 10^{-6})}$（详见 [连续 LOD](./clod.md) 与 [NDAG 裁剪](./ndag-culling.md)）。
- **三路三角 + 双路体素砖动态分流**：不透明、位于近平面前且包围盒工作量 $W_{\text{box}} = s_{\text{px}}^2 f_{\text{footprint}} \le 9.0$（刚体）/ $6.0$（蒙皮）的微三角簇交由 `.precise()` 编译的 24.8 定点边缘方程软件光栅（`cluster_soft_rast.slang`）；大三角、跨近平面及 Alpha/HLOD 簇走 `VK_EXT_mesh_shader` 双端共享缓冲（分离 `[earlydepthstencil]` 不透明与 `discard` 覆盖测试）；体素砖经 64 桶对数深度前到后排序后按屏幕像素直径分流至 SW 64 槽队列 3D DDA 或 HW Mesh Shader（`ReverseBrickBits` 单指令符号位测试 $\operatorname{int64}(\text{rev64} \ll \text{bit}) < 0$）。

### 3.3 Per-Pixel Shading Bins 与解析屏幕偏导数

`render-material` 通过 $8\times 8$ 莫顿扫描将可见像素分箱至 **7 个特化计算分桶**（`0:Pbr`、`1:Toon`、`2:Foliage`、`3:Water`、`4:Emitter`、`5:Terrain`、`6:PbrExtended`），每像素仅写 4-bit `ShadingMask`（3 位桶号 + 1 位投影标记），使下游 7 路 `DispatchIndirect` 维持接近 100% SIMD 同质波前利用率。

由裁剪空间三顶点 $\mathbf{c}_0, \mathbf{c}_1, \mathbf{c}_2$ 解析求得透视校正重心坐标 $\boldsymbol{\lambda} = \mathbf{n}/S$ 及精确像素偏导数：

$$
\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} D_{w,i}}{S} \cdot \frac{2}{W}, \qquad
\frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} E_{w,i}}{S} \cdot \frac{2}{H}
$$

将其乘以超分梯度缩放 $\mathbf{s}_{\text{grad}} = (W_{\text{in}}/W_{\text{out}}, H_{\text{in}}/H_{\text{out}})$ 后直接驱动 8× 各向异性 SVT 采样、无切线缓冲的余切框架法线扰动，以及合并几何曲率方差、法线 Mip 方差与 SGGX 坡度方差的高光抗锯齿：

$$
r_{\text{filtered}} = \sqrt{\operatorname{sat}\!\Big(r^2 + \min\bigl(2\sigma_{\text{geo}}^2 + \sigma_{\text{cell}}^2 + \sigma_{\text{sggx}}^2,\; 0.18\bigr)\Big)}
$$

最终写出 16 B/px 精简 GBuffer（`GBuf_Albedo` + `GBuf_Normal`）与深度锚定去抖动双帧运动矢量 `motion_vectors`。

### 3.4 阴影、物理 BRDF、MegaLights 与多层级 GI

1. **双路径主方向光阴影（`render-shadow`）**：
   - **硬件 `RayShadows`**：沿太阳盘抖动方向 $\mathbf{d} = \operatorname{normalize}(\mathbf{L} + \tan\theta_{\text{sun}}\cdot\operatorname{sampleDisk})$ 发起内联 `RayQuery`，对非不透明命中以精确局部正交基底推导光线锥投影足迹 $(\mathbf{t}_x, \mathbf{t}_y)$ 执行与主光栅同源的 `coverage()` 测试；VSM 状态永不分配（零字节显存）。
   - **5 级相机中心 VSM + 远景级联**：5 级 $8\times 8$ 虚拟页（页宽 $[8, 16, 32, 64, 128]\text{ m}$，320 虚拟页映射到 256 物理槽），凭绝对光空间标签逆映射实现零拷贝平移滚动复用，以静态内容哈希分离 `Static Slice 0` 与 `Merged Dynamic Slice 1`，着色端执行 6-ray × 3-step 跨页接触硬化 SMRT + 远景 12-tap 旋转 Poisson PCF + 4 步屏幕接触阴影。
2. **大气、GTAO 与统一 PBR 反射方程（`render-lighting`）**：
   - Bruneton 透射率 LUT + Hillaire 几何级数多散射 LUT $\boldsymbol{\Psi}_{\text{ms}} = \mathbf{L}_{2\text{nd}}/\max(\mathbf{1} - 0.92\mathbf{f}_{\text{ms}}, 0.08)$ + 非线性仰角 `SkyView` + 二次深度分布 3D `SkyAerial` + 64 向 L2 SH + 分帧 4 粗糙度带八面体 GGX IBL；
   - 半分辨率 HZB GTAO 闭式可见立体角积分 $I(h_1, h_2, n)$ + Jimenez 三次多项式多跳 AO + Lagarde 镜面遮蔽；
   - 统一反射方程覆盖 Cook-Torrance GGX、椭圆各向异性、双程清漆、SGGX 植被微面元卷积 $\alpha_{\text{spec}}^2 = \frac{\alpha_g^2+\alpha_g\alpha_m+\alpha_m^2}{1+\alpha_g\alpha_m+\alpha_g^2\alpha_m^2}$ 及 Heitz 2016 解析 LTC 多边形面光。
3. **MegaLights 随机局部光**：在 $16\times 10\times 24$ 对数深度视锥光簇中以 4 槽分层 CDF RIS 结合跨帧 $8\times 8$ 瓦片时间可见性导向（可见权重 `1.0` / 遮挡降权 `0.25`）抽样局部光，经 `nearest` 最大深度金字塔屏幕预追踪 + 硬件射线验证后，对解调后的漫反射/镜面双叶执行时空滤波。
4. **多层级全局光照**：
   - **24 级世界哈希辐射度缓存 `WorldCache`**：体素边长 $w_l = 0.128 \cdot 2^l\text{ m}$，$2^{20}$ 目录槽 + 4 步无分支 XXHash32 探测，每 $8\times 8$ 瓦片追踪 1 条 3 跳路径并做切平面抖动读取；
   - **屏幕自适应探针 `Gi12` + 4 级 $48^3$ `RadianceCache`**：$16\times 16$ 均匀+边缘自适应探针，64 射线预算经 BRDF×历史/远场联合重要性分裂聚焦亮口，远场采用参考球面视差重投影与立体角雅可比修正 $J = t^2 / \max(R h, 10^{-6})$；
   - **可选 6 级 $64^3$ `IrradianceField`**：支持防穿墙重定位与单边切比雪夫防漏光可见性 $V(d) = \max\bigl(0.05, (\frac{\sigma^2}{\sigma^2 + (d-\mu)^2})^3\bigr)$。

### 3.5 模块化降噪、混合反射/透射与后处理重建

1. **三缝合点时空降噪（`render-denoise`）**：所有时间历史以抖动补偿坐标与切平面深度容差验真；`TemporalShadow` 做 4 邻域方差裁剪与 4/10 帧速度自适应累积；`RelaxAtrous` 仅对解调间接漫反射执行步长 2 的 $3\times 3$ 法线/距离 À-Trous 滤波后乘回反照率；`TemporalReflections` 结合 3×3 投影波瓣预重构与虚像视差重投影 $\mathbf{p}_{\text{virt}} = \mathbf{h}_{\text{old}} - 2\mathbf{n}\bigl((\mathbf{h}_{\text{old}} - \mathbf{p}_{\text{recv,prev}})\cdot\mathbf{n}\bigr)$ 及 3D 终点校验。
2. **混合反射、电介质透射与大气合成（`render-effects`）**：
   - Wavefront 混合反射结合可选截断 GGX ReSTIR、硬件 RT + `DirectionalCache`/`WorldCache` 与单射线 RIS 离屏着色，按置信度就地替换 `SkySpecular`；
   - 电介质透射严格求解非偏振 Snell/Fresnel、全内反射（TIR）与 Beer-Lambert 体内吸收 $\exp(-\boldsymbol{\sigma}_{\text{abs}} d)$；
   - `AtmosphereComposite` 合成物理天空与 3D 空中透视 LUT，随后叠加 $13^3$ PCG 顺序无关粒子。
3. **自动曝光、TAA / DLSS、Bloom 与 ACES（`render-post` & `render-ngx`）**：
   - 64 桶 24 EV（$\log_2 Y \in [-12, +12]$）半分辨率对数直方图，剔除最暗 10% / 最亮 5%，按暗慢明快非对称速率（$1.8 / 2.6\text{ s}^{-1}$）指数平滑 $\text{EV}(t)$；
   - 原生 TAA 在感知压缩空间 $\mathbf{g}(\mathbf{c}) = \mathbf{c}/(\mathbf{c} + 0.17)$ 执行 3×3 抖动相位高斯重构、5-tap Catmull-Rom 历史采样、自适应方差裁剪与 `fp16` Alpha 静止细线保护；启用 `render-ngx` 时经由 `ExternalDispatch` 委托 DLAA / DLSS-SR / DLSS-RR（32 相位 Halton），评估失败即时切换 `SpatialResolve` 零黑帧回退；
   - 6 级 `B10G11R11Ufloat` `BloomPyramid`（Mip 0 13-tap Karis 软膝抗萤火虫 + Mip 1..5 Jimenez 降采样 + 9-tap Dual-Kawase 帐篷升采样）叠加 Post-TAA CAS 锐化与 Narkowicz ACES Filmic 曲线输出 `bb.ldr_output`。

---

## 4. 线程所有权、同步契约与 CI 边界

- **四级并发帧流水线**：`GT(N+1) || RT(N) || RHI(N) || GPU(N-1)`，并发在途槽数 `MAX_FRAMES_IN_FLIGHT = 2`，物理线程独立异步重叠求解，工作池严格拆分为 `engine-game-worker` 与 `engine-render-worker`。
- **硬件多队列与四时间线信号量**：`RhiThread` 独占提交，利用 $T_X$（Transfer）、$T_G$（Graphics，严格每帧 +1 锚定延迟回收）、$T_F$（Fork）与 $T_C$（AsyncCompute）实现无死锁跨队列重叠。
- **CI 依赖防线（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）**：
  1. `engine-rhi` 零 `ash` / `engine-rhi-vulkan` 依赖；
  2. `engine-render-core` 与全部 8 个 `render-*` 之间零横向互依、零反向依赖 `scene-*`；
  3. `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 生产依赖禁止出现 `engine-rhi-vulkan` 或 `ash`（`render-geometry` 亦保持零直连；仅 `render-shadow` 延迟管理 VSM 物理池与 `render-ngx` 原生 FFI 桥合法依赖 `engine-rhi-vulkan`）。

---

## 5. RTX 5070 真机实测基线与验证命令

在 **NVIDIA GeForce RTX 5070（1280×720、`--gpu-overlap --validate-resources` 60 帧稳态基准，Wave 1–4 优化后）** 下，全功能渲染管线实测指标如下（各 Pass 详细耗时与公式见 [全 GPU Pass 算法与数学手册](./gpu-passes-algorithms.md)）：

| 场景 | 整帧吞吐 | Graphics / AsyncCompute GPU 耗时 | Sync2 屏障折叠 (`in -> sub`) | 瞬态显存别名节省 | 资源/屏障审计 |
| :--- | :---: | :---: | :---: | :---: | :---: |
| **Afterlight（Port Meridian，原生 720p）** | **110.3 FPS** (`9.07 ms`) | **`6.320 ms` / `1.462 ms`** | `308 -> 163`（**-47.1%**） | **138.94 MiB** | `faults: 0` |
| **Kovir（Valdrest Fjord，DLSS-RR Quality）** | **228.7 FPS** (`4.37 ms`) | **`3.439 ms` / `0.914 ms`** *(不含 DLSS-RR `2.306 ms`)* | `297 -> 167`（**-43.8%**） | **62.77 MiB** | `faults: 0` |

```powershell
# 编译检查全部渲染层 crate（含 Slang -> SPIR-V 着色器编译）
cargo check -p engine-rhi -p engine-rhi-vulkan -p engine-render-core -p render-geometry -p render-material -p render-shadow -p render-lighting -p render-denoise -p render-effects -p render-post -p render-ngx --offline --locked

# 验证工作区模块边界与默认渲染图拓扑
cargo test -p engine-runtime --test module_boundaries --offline --locked
cargo test -p engine-runtime render_systems --offline --locked

# 运行 RTX 5070 全功能零回读基准与资源生命周期验证
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources
```
