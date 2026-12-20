# `render-lighting` 模块技术文档

## 1. 模块定位与核心职责

`render-lighting` 是引擎渲染特性层规模最大、物理模型最完整的**全场景光照求解核心**，涵盖从宏观行星大气与环境光烘焙，到微米级屏幕空间接触遮蔽、千级动态局部光随机采样（MegaLights），再到多层级全局光照（世界空间哈希辐射度缓存 + 屏幕自适应探针 + 方向性辐射度缓存 / 辐照度场）的全部辐射输运阶段。

模块以 3 组可独立编排与替换的注册入口向 `RenderSystemGraph` 暴露全部能力：
1. **`add_environment_systems`（环境与空间索引层）**：在 `AsyncCompute` 与 `Graphics` 队列异步计算物理大气 LUT（透射率/多散射/天空视图/3D 空中透视/实时 L2 SH 球谐/分帧 GGX 预滤波环境图）、半分辨率 HZB GTAO + Bent Normal、相机视锥 Clustered Light Grid（16×10×24 视锥簇）以及世界空间局部光与动态遮挡修订网格（`WorldLightGrid` / `WorldOccluders`）。
2. **`add_direct_systems`（直接光与 MegaLights 层）**：执行主方向光与全局环境光 Cook-Torrance / 椭圆各向异性 / 清漆 / SGGX 植被 / LTC 面光源 BRDF 求解，并针对局部光源提供**随机 RIS 重要性采样 + 跨帧时间可见性导向 + 屏幕空间预追踪/硬件射线可见性 + 解调时空滤波**（MegaLights）或确定性全遍历参考模式（ClusteredDirect）。
3. **`add_indirect_systems`（多层级全局光照层）**：维护持久化世界空间辐射度哈希缓存 `WorldCache`（3 跳路径传播），并按配置互斥运行两套间接漫反射求解器之一——**屏幕自适应探针采集（`IndirectMode::Gi12` + 4 级方向性 `RadianceCache`）** 或 **6 级世界空间辐照度场（`IndirectMode::Irradiance`）**。

> **架构设计边界**：`render-lighting` 被 `module_boundaries.rs` 严格锁定为**零生产 `engine-rhi-vulkan` / `ash` 依赖**与**零兄弟 `render-*` 依赖**（`engine-rhi-vulkan` 仅作为 `[dev-dependencies]` 供离线单元测试使用），所有缓冲区与历史双缓冲均通过 `RenderContext` 托管分配并借 `RenderBlackboard` / `RenderRequests` 解耦互通。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-lighting/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-lighting/Cargo.toml`](../../crates/render-lighting/Cargo.toml) | 生产仅依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`；构建依赖 `engine-shader-build`；`[dev-dependencies]` 引入 `engine-rhi-vulkan` 用于 `light_grid/tests.rs`。 |
| [`crates/render-lighting/build.rs`](../../crates/render-lighting/build.rs) | 编译 **66 个 SPIR-V Compute 入口**（58 个全平台计算内核 + 8 个带硬件 Inline RayQuery 的光追特化内核）。 |
| [`crates/render-lighting/src/lib.rs`](../../crates/render-lighting/src/lib.rs) | 实现 `SkyLut`（7 阶段大气与 IBL，含 `SkyLutDirtyKey` 脏跳过与单次烘焙保护）与 `Gtao`（半分辨率采样 + 3×3 双边滤波），导出 3 个注册函数及 `LightGrid`/`DirectLighting`。 |
| [`crates/render-lighting/src/schedule.rs`](../../crates/render-lighting/src/schedule.rs) | 导出 [`add_environment_systems`](../../crates/render-lighting/src/schedule.rs#L10-L95)、[`add_direct_systems`](../../crates/render-lighting/src/schedule.rs#L98-L191) 与 [`add_indirect_systems`](../../crates/render-lighting/src/schedule.rs#L194-L200)，声明超过 55 个细粒度逻辑系统节点。 |
| [`crates/render-lighting/src/pipelines.rs`](../../crates/render-lighting/src/pipelines.rs) | 通过 `lighting_pipelines!` 宏定义 `LightingPipelines`（66 个管线句柄），在无 `supports_ray_queries()` 设备上跳过 8 个光追变体编译。 |
| [`crates/render-lighting/src/light_grid.rs`](../../crates/render-lighting/src/light_grid.rs) + [`tests.rs`](../../crates/render-lighting/src/light_grid/tests.rs) | 实现 `LightGrid`（>128 盏灯自动开启 4×4×4 父级两层裁剪，发布 `CameraLightGrid` 至黑板）及单元测试。 |
| [`crates/render-lighting/src/world_grid.rs`](../../crates/render-lighting/src/world_grid.rs) | 实现 `WorldLightGrid`（相机背后二次命中点局部光网格）与 `WorldOccluders`（含 X/Y/Z 三轴前缀修订扫描，用于历史失效检测）。 |
| [`crates/render-lighting/src/direct.rs`](../../crates/render-lighting/src/direct.rs) + [`src/direct/filter.rs`](../../crates/render-lighting/src/direct/filter.rs) | 实现 `DirectLighting::{Generate, Visibility, Shade}`、`FilterLightVisibility` 与解调双叶时空滤波器 `DirectFilter::{Temporal, Spatial}`；发布 `SkySpecular` 与可选 `DiffuseExitance`。 |
| [`crates/render-lighting/src/cache.rs`](../../crates/render-lighting/src/cache.rs) | 实现持久化世界空间哈希缓存 `LightingCache`（7 阶段：`Prepare`/`Retire`/`Defrag`/`Trace`/`Direct`/`Propagate`/`Publish`），发布只读 `LightingCacheFrame`。 |
| [`crates/render-lighting/src/gi.rs`](../../crates/render-lighting/src/gi.rs) | 实现屏幕自适应探针管线 `Gi12`（14 个独立计时阶段）与 `ScreenBrdf` / `DiffuseSignal`（给 Ray Reconstruction 的首跳命中距离引导）。 |
| [`crates/render-lighting/src/radiance.rs`](../../crates/render-lighting/src/radiance.rs) | 泛型世界探针体调度器 `ProbeUpdate<const IRRADIANCE: bool>`（10 阶段）：`false` 实例化 4 级 $48^3$ 方向性 `RadianceCache`（发布 `DirectionalCache`）；`true` 实例化 6 级 $64^3$ `IrradianceVolume`（发布 `FieldAtlas`）。 |
| [`crates/render-lighting/src/irradiance.rs`](../../crates/render-lighting/src/irradiance.rs) | 实现 `IrradianceField::{Integrate, Occlusion, Interpolate, Resolve}`（八面体辐照度积分、距离矩计算、2×2 半分辨率收集与全分辨率时间解析）。 |
| [`crates/render-lighting/src/dispatch.rs`](../../crates/render-lighting/src/dispatch.rs) | 将一维大任务列表安全折叠至符合 Vulkan `DISPATCH_ROW_GROUPS = 65535` 单轴限制的 2D 分派维度（附单元测试）。 |

#### 关键 Push Constant ABI 尺寸契约

| 结构体 | 大小 | 定义位置 | 绑定阶段 |
| :--- | :---: | :--- | :--- |
| `SkyLutPush` | 48 B | `src/lib.rs` | 7 个大气与天空 IBL 计算内核 |
| `GtaoPush` | 48 B | `src/lib.rs` | `cs_gtao`、`cs_blur` |
| `LightGridPush` | 24 B | `src/light_grid.rs` | `light_grid_cull.slang` |
| `LightingPush` | 128 B | `src/direct.rs` | `MegaLightsGenerate`/`Visibility`、`lighting_direct`/`lighting_rt` |
| `FilterPush` | 80 B | `src/direct/filter.rs` | `TemporalDirect`、`SpatialDirect` |
| `WorldUpdate` | 112 B | `src/cache.rs` | `world_cache_update` / `world_cache_trace` / `world_cache_rt` |
| `GiPush` | 128 B | `src/gi.rs` | `Gi12` 全部 13 个计算内核 |
| `Push` (ProbeUpdate) | 128 B | `src/radiance.rs` | `Radiance*` 与 `Irradiance*` 共享 10 阶段探针体调度器 |
| `FieldPush` | 80 B | `src/irradiance.rs` | `IrradianceInterpolate`、`IrradianceResolve` |

### 2.2 核心 Slang 着色器清单（`shaders/`）

| 着色器分组 | 核心文件 | 职责摘要 |
| :--- | :--- | :--- |
| 大气与环境光 | [`sky_atmosphere.slang`](../../shaders/sky_atmosphere.slang)、[`cloud_field.slang`](../../shaders/cloud_field.slang)、[`weather.slang`](../../shaders/weather.slang) | Bruneton 透射率、Hillaire 多散射/天空视图/3D 空中透视、4 层周期云场、64 向 L2 SH 与分帧 4 带八面体 GGX 预滤波。 |
| 屏幕空间 AO | [`gtao_pass.slang`](../../shaders/gtao_pass.slang) | 半分辨率 2×3 步地平线积分 GTAO + 世界空间 Bent Normal + 3×3 深度法线双边滤波。 |
| 光源空间网格 | [`light_grid_cull.slang`](../../shaders/light_grid_cull.slang)、[`world_light_grid.slang`](../../shaders/world_light_grid.slang)、[`world_occluders.slang`](../../shaders/world_occluders.slang)、[`world_lights.slang`](../../shaders/world_lights.slang) | 相机 16×10×24 对数深度视锥簇裁剪（支持两级父块裁剪）、世界空间 48×24×48 光源与遮挡修订网格。 |
| PBR 与直接光 | [`bsdf.slang`](../../shaders/bsdf.slang)、[`direct_brdf.slang`](../../shaders/direct_brdf.slang)、[`lighting_direct.slang`](../../shaders/lighting_direct.slang)、[`lighting_rt.slang`](../../shaders/lighting_rt.slang)、[`direct_receiver.slang`](../../shaders/direct_receiver.slang)、[`lighting_exposure.slang`](../../shaders/lighting_exposure.slang) | Cook-Torrance GGX、椭圆各向异性、清漆层、SGGX 植被微面元、Heitz LTC 多边形面光、Karis 球/管光代表点及主方向光合成。 |
| MegaLights 随机直光 | [`mega_lights.slang`](../../shaders/mega_lights.slang)、[`mega_visibility.slang`](../../shaders/mega_visibility.slang)、[`mega_quality.slang`](../../shaders/mega_quality.slang)、[`light_proposal.slang`](../../shaders/light_proposal.slang)、[`light_screen_guide.slang`](../../shaders/light_screen_guide.slang)、[`light_packet.slang`](../../shaders/light_packet.slang)、[`light_visibility.slang`](../../shaders/light_visibility.slang)、[`filter_light_visibility.slang`](../../shaders/filter_light_visibility.slang)、[`mega_filter.slang`](../../shaders/mega_filter.slang)、[`direct_history.slang`](../../shaders/direct_history.slang)、[`direct_spatial.slang`](../../shaders/direct_spatial.slang)、[`direct_signal.slang`](../../shaders/direct_signal.slang) | 4 槽分层 CDF RIS 提议、8×8 瓦片时间可见性哈希膨胀、屏幕预追踪 + 硬件射线验证、解调双叶（Diffuse/Specular）时间重投影与自适应空间滤波。 |
| 世界空间辐射度缓存 | [`world_cache.slang`](../../shaders/world_cache.slang)、[`world_cache_update.slang`](../../shaders/world_cache_update.slang)、[`world_cache_trace.slang`](../../shaders/world_cache_trace.slang)、[`world_cache_rt.slang`](../../shaders/world_cache_rt.slang)、[`world_cache_write.slang`](../../shaders/world_cache_write.slang)、[`world_path.slang`](../../shaders/world_path.slang)、[`cache_common.slang`](../../shaders/cache_common.slang) | 24 级对数空间哈希目录（$2^{20}$ 槽，4 步无分支探测，524288 表面行）、过期淘汰/整理、3 跳路径追踪传播与切平面抖动过滤读取。 |
| 屏幕探针与辐射度缓存 | [`gi.slang`](../../shaders/gi.slang)、[`gi_rt.slang`](../../shaders/gi_rt.slang)、[`gi_fixed_rt.slang`](../../shaders/gi_fixed_rt.slang)、[`gi_placement.slang`](../../shaders/gi_placement.slang)、[`gi_brdf.slang`](../../shaders/gi_brdf.slang)、[`gi_schedule.slang`](../../shaders/gi_schedule.slang)、[`gi_trace.slang`](../../shaders/gi_trace.slang)、[`gi_filter.slang`](../../shaders/gi_filter.slang)、[`gi_integrate.slang`](../../shaders/gi_integrate.slang)、[`gi_resolve.slang`](../../shaders/gi_resolve.slang)、[`gi_history.slang`](../../shaders/gi_history.slang)、[`gi_surface.slang`](../../shaders/gi_surface.slang)、[`gi_temporal.slang`](../../shaders/gi_temporal.slang)、[`radiance_cache.slang`](../../shaders/radiance_cache.slang)、[`radiance_update.slang`](../../shaders/radiance_update.slang)、[`radiance_trace.slang`](../../shaders/radiance_trace.slang)、[`radiance_filter.slang`](../../shaders/radiance_filter.slang)、[`probe_volume.slang`](../../shaders/probe_volume.slang)、[`probe_directions.slang`](../../shaders/probe_directions.slang)、[`probe_support.slang`](../../shaders/probe_support.slang)、[`screen_depth_trace.slang`](../../shaders/screen_depth_trace.slang)、[`screen_irradiance.slang`](../../shaders/screen_irradiance.slang)、[`hit_lighting.slang`](../../shaders/hit_lighting.slang)、[`secondary_radiance.slang`](../../shaders/secondary_radiance.slang) | 16×16 均匀+自适应边缘探针、联合 BRDF×历史/远场重要性分裂、屏幕分层 Hi-Z 预追踪 + 硬件射线 + 视差球面投影远场辐射度缓存 + 3 趟方向滤波 + L2 矩卷积 + 时间解析。 |
| 世界空间辐照度场 | [`irradiance_update.slang`](../../shaders/irradiance_update.slang)、[`irradiance_trace.slang`](../../shaders/irradiance_trace.slang)、[`irradiance_filter.slang`](../../shaders/irradiance_filter.slang)、[`irradiance_gather.slang`](../../shaders/irradiance_gather.slang)、[`field_interpolation.slang`](../../shaders/field_interpolation.slang)、[`field_placement.slang`](../../shaders/field_placement.slang)、[`field_sampling.slang`](../../shaders/field_sampling.slang) | 6 级 $64^3$ 探针体、探针防穿墙重定位、16×16 距离矩切比雪夫遮挡测试、6×6 八面体余弦辐照度图与 2×2 收集解析。 |

---

## 3. 核心算法原理与数学公式

### 3.1 Bruneton / Hillaire 物理大气 LUT 与实时天空 IBL

[`shaders/sky_atmosphere.slang`](../../shaders/sky_atmosphere.slang) 采用地球尺度球壳模型（$R_b = 6360\text{ km}$，$R_t = 6460\text{ km}$），在海拔 $h \ge 0$（km）处由瑞利散射（$H_R = 8.0\text{ km}$）、米氏气溶胶（$H_M = 1.2\text{ km}$）与臭氧吸收带共同构成介质系数：

$$\boldsymbol{\sigma}_{s,R}(h) = \boldsymbol{\sigma}_R e^{-h/8.0}, \qquad \sigma_{s,M}(h) = \sigma_{M,s} e^{-h/1.2}, \qquad d_O(h) = \max\!\left(0,\; 1 - \frac{|h - 25|}{15}\right)$$

$$\boldsymbol{\sigma}_t(h) = \boldsymbol{\sigma}_{s,R}(h) + \sigma_{M,\text{ext}} e^{-h/1.2}\,\mathbf{1} + \boldsymbol{\sigma}_O\, d_O(h)$$

其中瑞利相位与米氏 Henyey-Greenstein 相位函数分别为：

$$p_R(\mu) = \frac{3}{16\pi}(1 + \mu^2), \qquad p_{\text{HG}}(\mu, g) = \frac{1 - g^2}{4\pi(1 + g^2 - 2g\mu)^{3/2}}$$

1. **透射率 LUT（`256×64`，仅初始化烘焙一次）**：采用 Bruneton 地平线距离参数化 $H = \sqrt{R_t^2 - R_b^2}$、$\rho = \sqrt{r^2 - R_b^2}$、$d \in [R_t - r,\, \rho + H]$，以 32 步中点积分求光学厚度 $\mathbf{T}(r, \mu) = \exp\!\big(-\int_0^d \boldsymbol{\sigma}_t(h(s))\,ds\big)$。
2. **多散射 LUT（`32×32`，Hillaire 2020，仅烘焙一次）**：对 16 个黄金角 Fibonacci 球面方向各步进 16 步（含地表朗伯反射 $\boldsymbol{\alpha}_g/\pi$），累积二阶散射亮度 $\mathbf{L}_{2\text{nd}}$ 与单位散射传递因子 $\mathbf{f}_{\text{ms}}$，按几何级数闭合求解全阶各向同性多散射贡献：

$$\boldsymbol{\Psi}_{\text{ms}}(r, \mu_s) = \frac{\mathbf{L}_{2\text{nd}}}{\max\!\big(\mathbf{1} - 0.92\,\mathbf{f}_{\text{ms}},\; 0.08\big)}$$

3. **天空视图 LUT（`192×108`）与 3D 空中透视 LUT（`32×32×32` 打包为 `1024×32`）**：
   - `cs_skyview` 使用非线性仰角映射将高密纹素集中在物理地平线附近，同时在地平线倾角 $\theta_{\text{dip}} = -\arccos(R_b / r_0)$ 邻域 $\pm 0.074\text{ rad}$ 内做平滑过渡，消除擦地射线突然跳变：

   $$\theta_{\text{elev}}(v) = \frac{\pi}{2}\cdot\operatorname{sgn}(2v - 1)\,(2v - 1)^2$$

   - `integrateAtmosphereSegment` 按二次步长 $t_i = t_{\max}\big(\frac{i+1}{N}\big)^2$ 积分单次与多散射，并在射线穿过平流云层中点处解析切分前后晴空段与 4 切片云层透射率 $e^{-\tau_{\text{cloud}}}$，保证薄云层在粗积分步长下不丢失。
   - `cs_aerial` 按 $d_z = 32 \cdot \big(\frac{z + 0.5}{32}\big)^2\text{ km}$ 二次分布深度（近景精度 $\sim 30\text{ m}$，最远 $32\text{ km}$），存储 `(in_scatter.rgb, avg_transmittance)`。
4. **实时天空球谐与分帧预滤波 IBL**：
   - `cs_ibl_sh` 以 64 个 Fibonacci 方向将 `SkyView` 投影至 Ramamoorthi 2001 L2 球谐系数（预乘余弦卷积因子 $A_0/\pi = 1,\, A_1/\pi = \frac{2}{3},\, A_2/\pi = \frac{1}{4}$），并在槽 9 存入经大气透射衰减的主光源入射辐照度。
   - `cs_ibl_prefilter` 生成 4 个粗糙度带 `{0.06, 0.35, 0.68, 0.96}` 的 $64\times 64$ 八面体 GGX 预滤波环境图（`256×64`），非重置帧采用时间切片 `(frame & 3) == band` 每帧仅刷新 1 个粗糙度带；当晴空 `SkyLutDirtyKey` 未变化且残余带数归零时，`SkyLut::is_enabled` 自动跳过整条刷新链。

---

### 3.2 半分辨率 HZB GTAO 地平线积分与双边滤波

[`shaders/gtao_pass.slang`](../../shaders/gtao_pass.slang) 实现 Jimenez et al. 2016 的屏幕空间地平线积分环境光遮蔽（半分辨率，世界半径 $R = 1.65\text{ m}$，投影半径夹紧于 $[4, 42]\text{ px}$）：

对每个像素，在 2 个经 IGN 空间噪声旋转的切片方向 $\phi_s$（间隔 $\pi/2$）上，将视图法线 $\mathbf{N}_v$ 投影至切片平面 $(\hat{\mathbf{d}}_s, \mathbf{V}_v)$ 得到投影长度 $\|\mathbf{N}_{\perp,s}\|$ 与切面法线夹角 $n_s \in [-\frac{\pi}{2}, \frac{\pi}{2}]$。沿正/负两侧各以二次间距步进 3 步，采用距离衰减权重 $f(d) = \operatorname{sat}\!\big(1 - (d/R)^2\big)$ 计算防黑边加权余弦 $\tilde{c} = \operatorname{lerp}(-1, \hat{\boldsymbol{\Delta}}\cdot\mathbf{V}_v, f(d))$，夹紧至半球极限得到左右地平线角 $h_1, h_2$：

$$h_1 = n + \max\!\big(-\arccos(c_{h_2}) - n,\; -\tfrac{\pi}{2}\big), \qquad h_2 = n + \min\!\big(\arccos(c_{h_1}) - n,\; \tfrac{\pi}{2}\big)$$

每条切片的余弦加权可见立体角存在精确闭式解析解（`integrateArc`）：

$$I(h_1, h_2, n) = \frac{1}{4}\Big(-\cos(2h_1 - n) + \cos n + 2h_1\sin n - \cos(2h_2 - n) + \cos n + 2h_2\sin n\Big)$$

跨切片平均并施加艺术底噪保护后得到最终 AO 与世界空间弯曲法线（Bent Normal）：

$$\text{AO} = \operatorname{lerp}\!\left(0.28,\; 1.0,\; \left(\frac{1}{2}\sum_{s=0}^{1} \|\mathbf{N}_{\perp,s}\|\, I(h_{1,s}, h_{2,s}, n_s)\right)^{1.15}\right)$$

随后 `cs_blur` 执行 $3\times 3$ 深度-法线边缘保持双边滤波（深度权重 $w_z = \exp\!\big(-(|z_q - z_c|/\max(0.04 z_c, 10^{-4}))^2\big)$、法线权重 $w_n = \max(0, \mathbf{N}_c\cdot\mathbf{N}_q)^8$）。在直接光合成中，漫反射环境光进一步应用 **Jimenez 2016 三次多项式多跳反照率 AO**（`multiBounceAo`），镜面环境光应用 **Lagarde 镜面遮蔽**：

$$\text{SO}(N\cdot V, \text{AO}, r) = \operatorname{sat}\!\Big((N\cdot V + \text{AO})^{2^{-16 r - 1}} - 1 + \text{AO}\Big)$$

---

### 3.3 Cook-Torrance GGX / 椭圆各向异性 / SGGX 植被 / LTC 面光 PBR 反射方程

[`shaders/direct_brdf.slang`](../../shaders/direct_brdf.slang) 与 [`shaders/bsdf.slang`](../../shaders/bsdf.slang) 实现了覆盖全部材质模型的统一反射方程：

1. **标准与扩展微面元 PBR（`evalBrdfAreaNorm`）**：
   - 采用 Karis 2013 球/管面光源能量守恒粗糙度展宽 $\alpha' = \operatorname{sat}\!\big(\alpha + \frac{r_{\text{src}}}{\max(2d, 0.1)}\big)$ 与归一化能量补偿 $(\alpha/\alpha')^2$，支持各向同性 GGX 或**椭圆 Trowbridge-Reitz 各向异性 NDF**（`ellipticalD`，保持长短轴面积积 $\alpha_x \alpha_y = \alpha'^2$，纵横比 $\sqrt{1 - 0.9|a_{\text{aniso}}|}$），配合 Smith-Schlick 几何项与 Schlick 菲涅尔：

   $$f_{\text{spec}}(\mathbf{V}, \mathbf{L}) = \frac{D(\mathbf{N}, \mathbf{H}, \alpha')\, (\alpha/\alpha')^2 \, G_{\text{Smith}}(N\cdot V, N\cdot L, r)\, \mathbf{F}(H\cdot V, \mathbf{F}_0)}{4\,(N\cdot V)(N\cdot L)}$$

   - 漫反射支持次表面包裹（Wrap Diffuse）：$c_{\text{diff}} = \frac{\operatorname{sat}((N\cdot L + w)/(1+w))}{1+w}$（$w = 0.5\cdot\text{subsurface}$），并与 $(1 - \mathbf{F})(1 - m)(1 - \text{transmission})$ 能量守恒耦合；当存在清漆层（`coat > 0`）时，底层响应乘以双程菲涅尔透射 $T_c(N\cdot V)T_c(N\cdot L)$（$T_c(\mu) = 1 - c \cdot F_{\text{Schlick}}(\mu, 0.04)$）并叠加清漆 GGX 叶。
2. **SGGX 植被微面元 BRDF（`evalSggxFoliageBrdf`）**：
   面向三角形叶面与 $4\times 4\times 4$ SGGX 体素砖提供无缝连续响应：将几何法线分布粗糙度 $\alpha_g$ 与材质粗糙度 $\alpha_m = r^2$ 执行解析 SGGX 卷积（[`shaders/common.slang`](../../shaders/common.slang#L1059-L1067)）：

   $$\alpha_{\text{spec}}^2 = \frac{\alpha_g^2 + \alpha_g\alpha_m + \alpha_m^2}{1 + \alpha_g\alpha_m + \alpha_g^2\alpha_m^2}, \qquad \sigma(\mu) = \sqrt{\mu^2 + \alpha_{\text{spec}}^2(1 - \mu^2)}$$

   高光可见性采用 SGGX 投影面积项 $V_{\text{sggx}} = \frac{0.5}{(N\cdot V)\sigma(N\cdot L) + (N\cdot L)\sigma(N\cdot V)}$，并叠加双面漫反射与前向次表面透射项。
3. **Heitz 2016 解析 LTC 多边形面光源（`evalLtcAreaLight`）**：
   对矩形（`type = 3`）与圆盘（`type = 4`）面光，查询 `64×64` 预计算逆变换矩阵 $\mathbf{M}^{-1}(r, \sqrt{1 - N\cdot V})$ 与菲涅尔幅值 LUT，将 4 个矩形顶点变换至余弦分布空间并对每条边执行向量形状因子积分 $\mathbf{v}_{\text{sum}} = \sum_e \frac{\theta_e}{\sin\theta_e}(\mathbf{L}_i \times \mathbf{L}_{i+1})$，以球体代理地平线裁剪公式 $F = \frac{\max(z, 0)\|\mathbf{v}_{\text{sum}}\|}{2\pi}$ 解析求得零噪点面光高光与漫反射。对点/聚光/管光（`type = 1, 2, 5`）则采用 Karis 球/线段最近代表点（`ClosestPointLineToRay`）计算精确高光方向 $\mathbf{L}_{\text{spec}}$。

---

### 3.4 MegaLights 随机局部光（RIS + 时间导向 + 混合可见性 + 解调滤波）

1. **两级视锥簇光源网格（`light_grid_cull.slang`）**：将视锥划分为 $16\times 10\times 24$ 个对数深度 Froxel（$z \in [0.25, 650]\text{ m}$，$z_k = z_{\text{near}}(z_{\text{far}}/z_{\text{near}})^{k/24}$，支持最高 `MAX_LIGHTS = 2048` 盏 11 位索引光源）。当活跃光源 $> 128$ 时自动开启 $4\times 4\times 4$ 父块粗裁剪，精细阶段同时执行 AABB-球体与截锥四侧面精确求交。
2. **分层 CDF RIS 与时间可见性导向（`mega_lights.slang::propose`）**：
   对每个采样单元（全分辨率 `stride=1` 或半分辨率抖动代表像素 `stride=2`），在最多 `budget`（至多 4）个分层 CDF 槽中遍历 Froxel 候选光源。每盏光源先经粗功率界裁剪，再计算曝光加权亮度 $y_i = Y(\mathbf{f}_i) \cdot E$ 与平滑截断衰减 $f(y) = \big(1 - (y_{\min}/\max(y, y_{\min}))^4\big)^2$。结合上一帧经运动矢量重投影并经 $3\times 3$ 十字膨胀的 $8\times 8$ 瓦片可见性哈希指南（`FilterLightVisibility`），对每个光源赋予对数重要性质量（[`shaders/mega_quality.slang`](../../shaders/mega_quality.slang#L16-L27)）：

   $$m_i = \operatorname{logImportance}\!\big(y_i f(y_i)\big) \cdot \begin{cases} 1.0, & \text{预测可见或未知} \\ 0.25, & \text{预测遮挡且历史有效} \\ 0.60, & \text{预测遮挡且新露区域} \end{cases}$$

   抽样结束后计算无偏逆概率权重 $W_j = \min\!\Big(\frac{\sum m_i}{m_{s_j}},\; W_{\max}\Big)$（可见上限 `2048`、隐藏上限 `512`），并将相邻的同光源点/非半影抽样合并以减少冗余射线追踪。
3. **屏幕空间预追踪 + 硬件射线可见性（`mega_visibility.slang`）**：
   若启用 `screen_first`（`pc.flags & 4`），先沿 `nearest_depth_bda` 最大深度金字塔执行分层深度步进（`screen_depth_trace.slang::traceVisibleDepth`，上限 $1\text{ m}$）：若命中且 `shading_mask_buf` 标记为投影体则直接判定遮挡；若整条 $\le 1\text{ m}$ 线段完全通行则直接判定可见；其余情况仅对剩余未证区间 $[t_{\text{free}} - 0.01, d]$ 发射硬件 `shadowRay`（含锥形足迹 Alpha-Cutout），并在原地将遮挡样本权重取负、同时向 $8\times 8$ 瓦片写入可见性投票供下一帧使用。
4. **解调双叶时空滤波（`TemporalDirect` + `SpatialDirect`）**：
   在 `lighting_direct.slang` 中，将随机局部光的漫反射与镜面叶分别除以解调因子 $\mathbf{M}_d = \operatorname{lerp}(0.04, 1, \mathbf{a}(1-m))$ 与 $\mathbf{M}_s = \operatorname{lerp}(0.02, 1, \mathbf{F}_{\text{env}})$ 写入 `StochasticDirect`；`TemporalDirect` 结合世界结构修订哈希 `directRevision` 累积历史均值与亮度一/二阶矩；`SpatialDirect` 仅在年轻失遮挡像素、高变异系数（$\text{CV} > 0.2 / 0.5$）或 $5\times 5$ 邻域置信度标准差 $> 0.15$ 时触发 20-tap Hammersley 圆盘平面深度/法线/方差双边滤波，再重新乘回材质调制因子叠加至 `raw_direct` 与 `DiffuseExitance`。

---

### 3.5 多层级全局光照（`WorldCache` + `Gi12` + `RadianceCache` / `IrradianceField`）

#### 1. 持久化世界空间辐射度哈希缓存（`world_cache.slang` & `cache.rs`）

- **24 级对数尺度空间哈希**：按距相机距离自动分配体素边长 $w_l = 0.128 \cdot 2^l\text{ m}$：

  $$l(\mathbf{p}) = \operatorname{clamp}\!\left(\left\lfloor \frac{1}{2}\log_2\!\left(\frac{\max(\|\mathbf{p}\|^2, 10^{-8})}{2.56^2}\right) \right\rfloor,\; 0,\; 23\right)$$

  通过双精度分割的 `cacheAnchor`（4 m 锚点 = 125 精细格）保持超大世界毫米级精度；目录共 $2^{20}$ 槽，采用 XXHash32 + 4 步完全展开无分支线性探测（`WC_PROBE_STEPS = 4`），支持 $524{,}288$ 个持久化表面/辐射度行，经 `sameSurface`（格子、层、修订号、法线点积 $\ge 0.93$、反照率差 $\le 0.09$、切平面距离 $< \min(0.08, 0.10 w_l)$）精确验真。
- **3 跳路径更新与切平面滤波查询**：每帧对每个 $8\times 8$ 屏幕瓦片发射 1 条蓝噪声路径（`WC_BOUNCES = 3` 跳），依次执行 `Prepare -> Retire -> Defrag -> Trace -> Direct -> Propagate -> Publish`；漫反射查询通过 `readFilteredCache` 在切平面内按 Sobol 随机抖动平滑接缝，失命中时在远处自动回退父级 `worldParent(s)`；镜面反射调用 `readCache` 保持锐利边界。

#### 2. 屏幕自适应探针 `Gi12` 与方向性 `RadianceCache`

- **探针放置与联合 BRDF 重要性分裂（`gi_schedule.slang`）**：先按 $16\times 16$ 均匀放置探针，再在法线/深度边缘处额外生成最多 $50\%$ 自适应探针。每个探针拥有固定 64 条射线预算：将探针 3 阶漫反射 BRDF 球谐密度与上一帧滤波方向图集 + 4 级 $48^3$ 方向性 `RadianceCache` 远场先验相乘得联合密度；`refineDirection` 在 64 通道排序中将高密度格与 3 个低 PDF 捐赠格配对分裂为 4 个子格，无需增加射线总数即可将算力自动聚焦到亮源与门窗开口。
- **混合追踪、视差重投影与雅可比修正（`gi_trace.slang` + `radiance_cache.slang`）**：
  主射线先在近距 $L_{\text{near}}$ 内执行屏幕 `nearest_depth` 预追踪，未命中则转入硬件 `RayQuery`；若近距无遮挡且被 8 个就绪的 `RadianceCache` 节点三线性覆盖，则直接插值 $32\times 32$ 等面积八面体探针页，不再继续发射长距硬件射线。插值时将射线重投影至以探针为心、半径 $R = 1.5 r_{\min}$ 的参考球面，并对辐射度施加**立体角变化雅可比修正**（`rcParallax`）：

  $$b = \mathbf{d}\cdot(\mathbf{p} - \mathbf{o}), \qquad h = \sqrt{\max\!\big(0,\; R^2 - \|\mathbf{p}-\mathbf{o}\|^2 + b^2\big)}, \qquad t = h - b, \qquad J = \frac{t^2}{\max(R h, 10^{-6})}$$

  对于未命中 `WorldCache` 的近景硬光追交点，压入单跳延续队列 `GiBounceQueue` 补齐次级反射；随后经 3 趟空间方向滤波与 `cs_integrate`（9 通道 L2 方向矩波前归约卷积）写入 8×8 辐照度图块，并由 `GiResolve` 结合时间历史合成至 `bb.raw_indirect`。

#### 3. 6 级世界空间辐照度场 `IrradianceField`（`field_interpolation.slang`）

当配置选用 `IndirectMode::Irradiance` 时，复用 `ProbeUpdate<true>` 调度 6 级 $64^3$ 剪裁体探针，每探针包含 $16\times 16$ 射线与距离一/二阶矩图 $(\mu, \mu_2)$ 及 $6\times 6$ 八面体辐照度图，支持防穿墙重定位（`IrradianceRelocate`）。插值时对距探针距离 $d$（以格距归一化）施加单边切比雪夫不等式防漏光可见性测试（[`shaders/sampling/irradiance.slang`](../../shaders/sampling/irradiance.slang#L5-L17)）：

$$V(d) = \begin{cases} 1, & d \le \mu \\ \max\!\left(0.05,\; \left(\dfrac{\sigma^2}{\sigma^2 + (d - \mu)^2}\right)^3\right), & d > \mu \end{cases}, \qquad \sigma^2 = |\mu_2 - \mu^2|$$

配合包裹背面平滑权重 $w_{\text{dir}} = \big(\operatorname{sat}(\frac{1}{2}\cos\theta + \frac{1}{2})\big)^2 + 0.2$ 与三线性权重在 $2\times 2$ 半分辨率收集后由 `IrradianceResolve` 升采样并融合时间历史。

---

## 4. 运行时逻辑与执行流程

`render-lighting` 的三个入口分阶段穿插在 `engine-runtime` 的渲染图中（中间由 `render-denoise::add_shadow_filter` 承接阴影滤波）：

```mermaid
flowchart TD
    subgraph ENV ["1. add_environment_systems (AsyncCompute 与 Graphics 并发)"]
        direction TB
        Sky["CloudField -> SkyTransmittance/MultiScatter (单次烘焙) -> SkyView/Aerial -> SkyIrradiance/Prefilter (AsyncCompute)"]
        GTAO["GtaoSample -> GtaoBilateral (半分辨率 AsyncCompute)"]
        LG["LightGrid (两级 16x10x24 视锥簇 AsyncCompute)"]
        WLG["WorldLightGrid -> WorldOccluders + 3轴扫描 (世界光与修订网格)"]
    end

    ShadF["中间插入: render-denoise (add_shadow_filter -> FilteredShadow)"]

    subgraph DIR ["2. add_direct_systems (MegaLights / DirectLighting)"]
        direction TB
        MG["MegaLightsGenerate (分层CDF RIS + 上帧可见性指南)"] --> MV["MegaLightsVisibility (屏幕预追踪 + 硬件RayQuery)"]
        MV --> DL["DirectLighting (主光 + 环境SH/Prefilter + 局部光解调)"]
        MV --> FLV["FilterLightVisibility (8x8瓦片十字膨胀供下帧)"]
        DL --> TD["TemporalDirect (解调双叶时间累积)"] --> SD["SpatialDirect (自适应20-tap空间滤波 -> Direct / DiffuseExitance)"]
    end

    subgraph IND ["3. add_indirect_systems (WorldCache + 双模式 GI)"]
        direction TB
        WC["WorldCache 7阶段 (Prepare -> Retire -> Defrag -> Trace -> Direct -> Propagate -> Publish)"]
        Mode{"IndirectMode ?"}
        GI12["Gi12 探针放置与BRDF投影 -> RadianceCache 10阶段 (4级48^3) -> GiSchedule -> GiTrace/Bounce -> GiScatter -> GiFilter1..3 -> GiIntegrate -> GiResolve"]
        IRR["IrradianceVolume 10阶段 (6级64^3 + 重定位) -> IrradianceIntegrate/Occlusion -> IrradianceInterpolate (2x2切比雪夫) -> IrradianceResolve"]

        WC --> Mode
        Mode -- "Gi12 (屏幕探针+远场缓存)" --> GI12
        Mode -- "Irradiance (世界辐照度场)" --> IRR
    end

    ENV --> ShadF
    ENV --> MG
    ShadF --> DL
    SD --> WC
    DL --> WC
    GI12 --> Out["下游: render-denoise (add_diffuse_filter) & render-effects"]
    IRR --> Out
```

### 队列并发与生命周期要点

- **AsyncCompute 重叠**：`SkyLut`、`Gtao` 与 `LightGrid` 全部提交至 `RdgQueue::AsyncCompute`，在具有独立计算队列的硬件上可与 `render-shadow` 的 VSM 光栅化并行重叠执行；持久化 `SkyState` 图像全部标记 `mark_external_output_with_usage(..., ShaderSampledRead)`。
- **跨帧历史信号管理**：`MegaLights` 可见性指南（`LightVisibilityA/B`）、解调直接光历史（`DirectHistoryA/B`）、`Gi12` 方向图集（`GiAtlasA/B`）与像素历史（`GiPixelsA/B`）、以及 `WorldCache` / `DirectionalRadiance` / `IrradianceVolume` 均通过 `env.compute_history` / `env.pixel_history` / `env.compute_buffer` 统一托管，并由 `mark_external_buffer_output` 保持跨帧存续。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 黑板资源 | 生产者 | 消费方式 |
| :--- | :--- | :--- |
| `Visibility`（`vis64_buf`） / `HiZ`（含 `nearest_depth_bda`） | `render-geometry` | 世界坐标重建、GTAO、屏幕预追踪（MegaLights 与 GI）。 |
| `GBuffer`、`MotionVectors`、`ShadingMask`、`surface_buf` | `render-material` | 法线/粗糙度/SGGX $\alpha$/材质叶解码、双帧时间重投影、屏幕预追踪投影体判定。 |
| `ShadowMask` / `FilteredShadow` | `render-shadow` / `render-denoise` | `DirectLighting` 优先消费黑板中的 `FilteredShadow`，若无则直读 `bb.shadow_mask`。 |
| `TLAS`、`LightBuffer`、LTC/BRDF/BlueNoise LUT、自动曝光 | `engine-render-core` | 依据各系统的 `request_resources` 按需触发构建与绑定。 |

### 5.2 下游输出

| 逻辑产品 / 黑板资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `SkyResources`（`SkyView`、`SkyAerial`、`SkyPrefilter`、`SkySH`、`CloudDensity`） | `render-effects`（大气/云/体积雾/反射） | 持久化天空查找表与 L2 球谐辐照度。 |
| `CameraLightGrid`（`bb` 自定义类型） | `render-effects`（体积雾 Froxel 局部光散射） | 16×10×24 相机相对局部光列表。 |
| `Direct`（`bb.raw_direct`） / `Indirect`（`bb.raw_indirect`） / `SkySpecular` | `render-denoise`、`render-effects` | 未合成前直接光、间接漫反射（`.a` 含镜面遮蔽）与环境镜面反射缓冲。 |
| `DiffuseExitance`（RGB9E5）/ `LightingCacheFrame` / `DirectionalCache` | `render-effects`（反射/透射二次命中着色） | 提供屏幕命中漫反射出射光、世界哈希缓存及远场方向缓存。 |
| `DiffuseSignal`（首跳距离 + 遮挡响应） | `render-post`（`ReconstructionGuides`） / `render-ngx`（DLSS-RR） | 当 `env.lighting.diffuse_hit_guide` 请求时写入供 AI 光线重建使用。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L55-L68)：
- **零兄弟特性互依**：禁止依赖任何其他 `render-*` 或 `scene-*` crate；
- **零生产 Vulkan / `ash` 依赖（CI 显式强断言）**：`module_boundaries.rs` 显式禁止 `render-lighting` 在生产 `[dependencies]` 中依赖 `engine-rhi-vulkan` 与 `ash`（仅 `[dev-dependencies]` 豁免）。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-lighting（含 build.rs 全部 66 个 Slang -> SPIR-V 目标编译）
cargo check -p render-lighting --offline --locked

# 2. 运行 render-lighting 单元测试（包含 dispatch 2D 折叠测试与 light_grid 裁剪测试）
cargo test -p render-lighting --offline --locked

# 3. 运行 CI 模块依赖边界测试（核验零生产 Vulkan/ash 依赖及零 render-* 互依）
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 4. 验证 engine-render-core 光学与光照 LUT / 布局步长常量测试
cargo test -p engine-render-core optics_tests --offline --locked
```
