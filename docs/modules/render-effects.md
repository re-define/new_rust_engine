# `render-effects` 模块技术文档

## 1. 模块定位与核心职责

`render-effects` 位于渲染特性层中照明与后处理之间的**光学表面效应、参与介质与程序化粒子层**。它以 5 组可独立开关的逻辑注册接口接入 `RenderSystemGraph`，将 `render-denoise` 与 `render-lighting` 产出的基础光照推进为具备真实光学层次与大气景深的完整场景线性 HDR 画面 `bb.hdr_color`：

1. **物理体积雾 Froxel 管线（`add_fog_systems`）**：在 `160 × 90 × 64` 对数深度视锥体素网格（打包于 `1280 × 720` `RGBA16F` 2D 图集）内注入高度指数雾、3D 噪声低谷薄雾带、VSM 或硬件光追太阳丁达尔光柱以及 `CameraLightGrid` 局部光源体积散射，并执行由近到远的精确 Beer-Lambert 光学厚度积分。
2. **混合镜面反射追踪与 ReSTIR 重采样（`add_reflection_trace`）**：结合屏幕空间二次步进（SSR）、硬件 Inline RayQuery、`WorldCache` 与 `DirectionalCache` 远场回退以及可选的粗糙光泽表面 ReSTIR 方向重采样，生成独立的镜面反射信号 `SpecularSignal`（随后交由 `render-denoise::add_reflection_filter` 时空重构）。
3. **表面光学合成与物理介质折射透射（`add_surface_composition`）**：先以能量守恒方式按置信度与粗糙度分叶替换 `SkySpecular` 写入 `ReflectedLighting`，再对透明电介质（玻璃/水晶/薄片）执行精确 Snell 折射、菲涅尔透射、Beer-Lambert 体内吸收与多界面/全内反射（TIR）追踪。
4. **物理大气合成（`add_atmosphere`）**：将最终表面光照或物理天空背景（含像素角滤波太阳盘与抗锯齿夜空星点）依次叠加 3D 空中透视 LUT（$0 \sim 32\text{ km}$）、水平地平线薄雾带与 Froxel 体积雾，输出至 `bb.hdr_color`。
5. **GPU PCG 世界散点与顺序无关粒子系统（`add_particle_systems`）**：在相机周围 $13^3 = 2197$ 个世界对齐 4 m 网格单元内无状态生成确定性散点，驱动零预热解析轨迹雪花/萤火虫粒子，经 `vis64_buf` 深度遮挡与定点原子高斯散射（Order-Independent Splat）叠加至 HDR 颜色缓冲。

> **架构设计边界**：`render-effects` 被 [`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L61-L68) 强制约束为**零 `engine-rhi-vulkan` / `ash` 依赖**与**零兄弟 `render-*` 依赖**。注：平流云层 4 切片密度场 `CloudField`（[`shaders/cloud_field.slang`](../../shaders/cloud_field.slang)）在 `render-lighting::add_environment_systems` 中异步生成，由 `render-effects` 通过 `env.read_clouds` 与 [`shaders/weather.slang`](../../shaders/weather.slang) 统一采样消费。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-effects/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-effects/Cargo.toml`](../../crates/render-effects/Cargo.toml) | 生产仅依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`；构建依赖 `engine-shader-build`。 |
| [`crates/render-effects/build.rs`](../../crates/render-effects/build.rs) | 编译 14 个 Compute 着色器入口（10 个全平台内核 + 4 个硬件 RayQuery 特化变体：`fog_rt`、`reflections_rt`、`restir_reflections_rt`、`transmission_rt`）。 |
| [`crates/render-effects/src/lib.rs`](../../crates/render-effects/src/lib.rs) | 定义 `VolFogPush`（80 B）、`EffectsPush`（56 B）与 `Atmosphere::{FogInject, FogIntegrate, Composite}`，按是否存在主 TLAS 自动切换 `fog_rt` 或 VSM 采样，导出全部 5 个注册函数。 |
| [`crates/render-effects/src/reflections.rs`](../../crates/render-effects/src/reflections.rs) | 定义 `Push`（128 B）与 `Reflections::{Trace, Composite}`；支持 4 路自动路由（Screen/Hybrid × 普通/ReSTIR 重采样）、可选 `SpecularPathA/B`（32 B/px）稀疏历史，并在 `Composite` 后交换 `bb.resolved_lighting` 与 `bb.reflections`。 |
| [`crates/render-effects/src/transmission.rs`](../../crates/render-effects/src/transmission.rs) | 定义 `Push`（72 B）与 `Transmission`；仅当场景实际含透射材质（`has_transmission()`）时激活，支持屏幕回退与硬件多界面介质追踪，完成后交换 `bb.resolved_lighting` 与 `bb.reflections`。 |
| [`crates/render-effects/src/particles.rs`](../../crates/render-effects/src/particles.rs) | 定义 `Push`（48 B）、`WorldScatter`（发布黑板 `PcgPoints`）与 `ParticleStage::{Clear, Splat, Composite}`（通过黑板 `ParticleEnergy` 通信）。 |
| [`crates/render-effects/src/schedule.rs`](../../crates/render-effects/src/schedule.rs) | 导出 [`add_fog_systems`](../../crates/render-effects/src/schedule.rs#L5-L27)、[`add_reflection_trace`](../../crates/render-effects/src/schedule.rs#L29-L52)、[`add_surface_composition`](../../crates/render-effects/src/schedule.rs#L55-L86)、[`add_atmosphere`](../../crates/render-effects/src/schedule.rs#L88-L107) 与 [`add_particle_systems`](../../crates/render-effects/src/schedule.rs#L109-L134)。 |
| [`crates/render-effects/src/pipelines.rs`](../../crates/render-effects/src/pipelines.rs) | 定义 `EffectsPipelines`（14 个管线句柄），依据 `supports_ray_queries()` 条件编译 4 个光追变体。 |

#### Push Constant ABI 尺寸契约

| 结构体 | 大小 | 定义位置 | 绑定着色器 |
| :--- | :---: | :--- | :--- |
| `VolFogPush` | 80 B | `src/lib.rs` | `volumetric_fog.slang` / `fog_rt.slang` |
| `EffectsPush` | 56 B | `src/lib.rs` | `sky_effects.slang` |
| `Push` (Reflections) | 128 B | `src/reflections.rs` | `reflections.slang` / `reflections_rt.slang`（`cs_main`/`cs_resampled`/`cs_composite`） |
| `Push` (Transmission) | 72 B | `src/transmission.rs` | `transmission.slang` / `transmission_rt.slang` |
| `Push` (Particles) | 48 B | `src/particles.rs` | `particles.slang`（`cs_points`/`cs_splat`/`cs_resolve`） |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 入口 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/volumetric_fog.slang`](../../shaders/volumetric_fog.slang) / [`shaders/fog_rt.slang`](../../shaders/fog_rt.slang) | `cs_inject` `(8,8,1)` × `[20,12,64]`<br>`cs_integrate` `(8,8,1)` × `[20,12,1]` | 160×90×64 Froxel 介质密度注入、VSM/硬件光追太阳散射、Clustered 局部光散射与前到后指数透射积分。 |
| [`shaders/air_segment.slang`](../../shaders/air_segment.slang) | 共享头文件 | Henyey-Greenstein 相位函数 `hgPhase`、3D 噪声低谷薄雾密度 `fogDensity`、段内传输 `airTransfer`/`appendAir` 与二次射线独立空气段 `secondaryAir`。 |
| [`shaders/weather.slang`](../../shaders/weather.slang) + [`shaders/cloud_field.slang`](../../shaders/cloud_field.slang) | 共享头文件 / 云场生成 | 4 层周期无缝云场光学厚度求积 `cloudDepth`、解析高度指数消光 `verticalDepth`、像素角滤波圆盘响应 `diskResponse`。 |
| [`shaders/reflections.slang`](../../shaders/reflections.slang) / [`shaders/reflections_rt.slang`](../../shaders/reflections_rt.slang) | `cs_main`, `cs_resampled`, `cs_composite` `(8,8,1)` | SSR 二次步进+5 步二分精化、硬件射线+`DirectionalCache`/`WorldCache` 多级回退、光泽 ReSTIR 重采样及按叶替换合成。 |
| [`shaders/restir_reflections.slang`](../../shaders/restir_reflections.slang) + [`shaders/reflection_filter.slang`](../../shaders/reflection_filter.slang) | 共享头文件 | 截断 GGX 锥面相位重采样 `resampleGlossy`（2 初始 + 1 时间 + 1 空间蓄水池）与 5-tap 反射锥过滤 `reflectionCone`。 |
| [`shaders/transmission.slang`](../../shaders/transmission.slang) / [`shaders/transmission_rt.slang`](../../shaders/transmission_rt.slang) + [`shaders/dielectric.slang`](../../shaders/dielectric.slang) | `cs_main` `(8,8,1)` | 精确电介质 Snell 折射、菲涅尔透射与 TIR、Beer-Lambert 吸收、最多 3 层玻璃/2 次内反射或薄片横向偏移与背景采样。 |
| [`shaders/sky_effects.slang`](../../shaders/sky_effects.slang) | `cs_main` `(8,8,1)` | 物理天空与星辰渲染、3D 空中透视三线性插值、水平地平线薄雾与 Froxel 体积雾三线性合成输出 `hdr_color`。 |
| [`shaders/particles.slang`](../../shaders/particles.slang) | `cs_points` `(64,1,1)`、`cs_splat` `(32,1,1)`、`cs_resolve` `(8,8,1)` | 世界对齐 4 m 细胞 PCG 散点、雪花/萤火虫解析轨迹、深度剔除 5×5 高斯定点原子散射与 HDR 合成。 |

---

## 3. 核心算法原理与数学公式

### 3.1 混合镜面反射、粗糙 ReSTIR 重采样与能量守恒合成

#### 1. 屏幕空间二次步进 + 硬件射线 + 缓存多级混合（`reflections.slang`）

仅对有效 PBR/Water/Terrain 非 SGGX 表面且有效粗糙度 $w = \min(r, r_{\text{coat}}) < 0.47$、$N\cdot V \ge 0.015$、能量 $\ge 0.001$ 的像素追踪反射：
- **屏幕空间 SSR（`trace`）**：沿反射射线最大长度 $L(r) = \operatorname{lerp}(94.0, 18.0, \operatorname{sat}(4 r^2))\text{ m}$ 投影至屏幕，以二次非线性步长 $s_i = \frac{i}{N}(0.22 + 0.78\frac{i}{N})$（$N \in [6, 36]$）探测 `vis64_buf` Reverse-Z 交叉；命中后执行 5 步二分精化（将屏幕空间定位误差压缩至 $1/32$ 步长），经相对厚度误差 $\frac{z_{\text{hit}} - z_{\text{ray}}}{z_{\text{hit}}} \le 0.032 + \frac{0.07}{w_0}$、屏幕边距与 3D 射线垂直偏差验证后，按锥半径 $R_{\text{cone}} = \operatorname{clamp}(0.38\,p_{\text{hit}}\,r^2,\, 0.5,\, 5.5)$ 做 5-tap 过滤并乘以二次空气传输 `secondaryAir`。
- **硬件光追与远场/世界缓存融合**：在 `SurfaceMode::Hybrid` 下，若 SSR 置信度 $< 0.94$，向 TLAS 发射内联光线；对宽波瓣（$r \ge 0.265$）且被 `DirectionalCache` 覆盖的区域，将硬件射线截断至 `max(10m, rcNearEnd)`，超出部分由 `rcInterpolate` 远场八面体缓存补全；离屏交点若为粗糙漫反射静态面（$r > 0.15, s_r > 0.25$）则优先查询精确 `WorldCache`（`readCache`），未命中再执行完整二次直接/天光着色 `outgoingRadiance`。
- **粗糙光泽 ReSTIR 相位重采样（`restir_reflections.slang`）**：当启用 `reflection_resampling` 且 $w > 0.20$ 时，在截断 GGX 径向斜率 CDF（$c = 0.75\,u_y$，斜率 $\frac{c}{1 - c}$）定义的锥内生成 2 个 Sobol 候选，并与运动矢量重投影的 1 个时间蓄水池和 1 个 $3\text{ px}$ 圆盘偏移空间蓄水池按屏幕投影亮度目标函数 $f_{\text{target}} = 0.85 + 0.3\frac{P}{0.5 + P}$ 合并，将 32 B 实测方向与距离写入 `SpecularPathA/B` 供 `TemporalReflections` 精确校验终点。
- **能量守恒天空替换（`cs_composite`）**：仅按实际追踪置信度 $c \in [0, 1]$ 将 `resolved_lighting` 中已由 `DirectLighting` 预叠加的 `SkySpecular` 替换为实测反射辐射率，并将反射不稳定矩打包至 Alpha 通道传递给 TAA：

$$\mathbf{L}_{\text{out}} = \max\!\Big(\mathbf{0},\; \mathbf{L}_{\text{resolved}} + c\cdot\big(\mathbf{L}_{\text{spec}} - \mathbf{L}_{\text{sky,spec}}\big)\Big), \qquad \alpha_{\text{reactive}} = 1.0 + \frac{M_{\text{refl}}}{7.0}$$

---

### 3.2 物理电介质折射透射与体内吸收（`transmission.slang` + `dielectric.slang`）

对透明电介质（`transmission > 0, subsurface == 0, PBR`），[`shaders/dielectric.slang`](../../shaders/dielectric.slang) 严格按电磁学非偏振菲涅尔方程与 Snell 定律求解界面的折射方向 $\mathbf{t}$ 与透射率 $T$（$\eta = n_1 / n_2$，入射角余弦 $c_i = \operatorname{sat}(-\mathbf{n}\cdot\mathbf{i})$）：

$$k = 1 - \eta^2(1 - c_i^2)$$

若 $k \le 0 \land \eta > 1$ 则发生**全内反射（TIR）**（$\mathbf{t} = \operatorname{reflect}(\mathbf{i}, \mathbf{n}),\; T = 0$）；否则记 $c_t = \sqrt{k}$：

$$\mathbf{t} = \eta\,\mathbf{i} + (\eta c_i - c_t)\,\mathbf{n}, \qquad r_s = \frac{\eta c_i - c_t}{\eta c_i + c_t}, \qquad r_p = \frac{c_i - \eta c_t}{c_i + \eta c_t}, \qquad T = 1 - \frac{r_s^2 + r_p^2}{2}$$

光线穿过介质内部距离 $d$ 时按 **Beer-Lambert 定律**按波长衰减：

$$\mathbf{W} \leftarrow \mathbf{W} \odot \exp\!\big(-\min(80.0,\; \boldsymbol{\sigma}_{\text{abs}} \cdot d)\big)$$

- **闭合实体与多层玻璃追踪（`HybridTransmission`）**：先沿视线小窗口 `findEntry` 锁定精确 TLAS 实例与前/背面，在闭合实体内部最多循环 3 次寻找异面出口 `findExit`（支持最多 2 次全内反射）；穿透出玻璃后继续追踪最多 3 层叠放透明介质，每层叠加其自身反射天光与次级空气段；
- **薄片代理与屏幕回退（`ScreenTransmission`）**：对薄片材质或无光追路径，利用平行面角偏折抵消性质通过 `slabOffset` 计算精确横向折射位移 $\Delta\mathbf{p}_{\perp} = \mathbf{t}_{\text{in}}\frac{h}{-\mathbf{n}\cdot\mathbf{t}_{\text{in}}} - \mathbf{d}\frac{\mathbf{n}\cdot\mathbf{s}}{\mathbf{n}\cdot\mathbf{d}}$，并在屏幕空间指数步进查找后方不透明背景（或回退至天空预滤波图）；最终将 `.a` 置为 $\max(a, 1 + T(1 - m))$ 标记为 TAA 反应像素。

---

### 3.3 160×90×64 Froxel 物理体积雾、云层平流与大气合成

#### 1. Froxel 深度切片、介质密度与 Henyey-Greenstein 散射（`volumetric_fog.slang` + `air_segment.slang`）

Froxel 网格尺寸为 `160 × 90 × 64`（以 $8\times 8$ 瓦片平铺于 `1280 × 720` `RGBA16F` 2D 纹理），深度按指数分布覆盖 $[z_{\text{near}}, z_{\text{far}}] = [1.0, 650.0]\text{ m}$：

$$z(k) = z_{\text{near}} \left(\frac{z_{\text{far}}}{z_{\text{near}}}\right)^{k / 64}, \qquad k \in [0, 64]$$

在海拔 $y$ 处消光密度 $\sigma_t(\mathbf{p})$ 融合两层高度指数雾与一个受 3D 流动值噪声调制的高斯低谷薄雾带：

$$\sigma_t(\mathbf{p}) = \rho_0 e^{-\max(y - y_0, 0)\beta_0} + \rho_1 e^{-\max(y - y_1, 0)\beta_1} + \rho_{\text{mist}}\, e^{-\left(\frac{y - y_c}{h_c}\right)^2} \operatorname{smoothstep}(d_0, d_1, \|\mathbf{p}\|)\cdot\operatorname{sat}\!\big(3(n_{3\text{D}} - 0.52)\big)$$

在 `cs_inject` 中，每个体素计算太阳/月亮（由 VSM 双切片物理池或 `fog_rt` 硬件 `shadowRay` 提供精确体素阴影 $V_{\text{key}}$）与 `CameraLightGrid` 所属簇内局部光源的散射源项，相位函数采用各向异性 **Henyey-Greenstein 相位函数**：

$$p_{\text{HG}}(\cos\theta, g) = \frac{1 - g^2}{4\pi\,\big(1 + g^2 - 2g\cos\theta\big)^{3/2}}$$

$$\mathbf{L}_{\text{scat}}(\mathbf{p}, \mathbf{v}) = \boldsymbol{\alpha}_{\text{fog}} \odot \left(\mathbf{L}_{\text{SH,0}} + \mathbf{E}_{\text{key}}(\mathbf{p})\,p_{\text{HG}}(\mathbf{v}\cdot\mathbf{L}, g)\,V_{\text{key}} + \sum_{l \in \text{cluster}} \mathbf{I}_l\, A_l\, T_{\text{beam},l}\, p_{\text{HG}}(\mathbf{v}\cdot\mathbf{L}_l, g_{\text{local}})\right)$$

#### 2. Beer-Lambert 前到后光学厚度积分（`cs_integrate`）

对每根视线列 $z = 0 \dots 63$，记第 $z$ 片物理厚度 $\Delta s_z = z(z+1) - z(z)$、光学厚度 $\tau_z = \sigma_{t,z}\Delta s_z$、切片透射率 $T_z = e^{-\tau_z}$，按解析均匀介质辐射输运方程递推累积（避免大步长过曝失真）：

$$\mathbf{S}_{\text{seg},z} = \frac{\mathbf{L}_{\text{scat},z}\sigma_{t,z}}{\sigma_{t,z}}(1 - T_z), \qquad \mathbf{L}_{\text{acc}}^{(z)} = \mathbf{L}_{\text{acc}}^{(z-1)} + T_{\text{acc}}^{(z-1)}\,\mathbf{S}_{\text{seg},z}, \qquad T_{\text{acc}}^{(z)} = T_{\text{acc}}^{(z-1)}\, T_z$$

#### 3. 周期平流云层与天空/空中透视合成（`cloud_field.slang` + `weather.slang` + `sky_effects.slang`）

- **4 切片无缝周期云场**：`cloud_field.slang` 在 `[0, 1]^2` UV 上以整数周期取模噪声叠加 3 层宏观轮廓（周期 `5, 11, 23`）与 2 层高频细节（周期 `39, 87`），生成 4 个垂直子层密度；CPU 端以双精度平流 `cloud_origin`，`weather.slang::cloudDepth` 沿射线与水平云层区间执行 4 点中点求积并在 $13 \sim 38\text{ km}$ 平滑淡出，保证天空视图、主光源阴影、体积雾与二次光追见到完全一致的云影。
- **`sky_effects.slang` 最终合成**：天空像素采样 `SkyView` 并叠加像素角抗锯齿太阳盘（`diskResponse`）与夜间高斯方差滤波星点（`starRadiance`）；几何像素依次叠加 3D `SkyAerial` 三线性空中透视（$60\text{ m} \sim 32\text{ km}$）、水平地平线薄雾与 Froxel `vol_fog_integrated` 三线性体积雾：$\mathbf{L}_{\text{hdr}} = \mathbf{L} \cdot T_{\text{fog}} + \mathbf{S}_{\text{fog}}$。

---

### 3.4 GPU PCG 世界散点与顺序无关解析粒子系统（`particles.slang`）

1. **相机重基无关的 PCG 散点（`cs_points`）**：在相机所在 4 m 格 $\lfloor \mathbf{p}_{\text{cam}}/4 \rfloor$ 周围构造 $13\times 13\times 13 = 2197$ 个世界对齐单元，种子仅由有符号世界单元整数坐标经大质数异或与 `mixBits` 派生，保证相机自由移动或 LWC 原点重基时每个世界坐标处的发射源绝对稳定不闪烁。
2. **零预热解析轨迹与顺序无关高斯原子散射（`cs_splat` + `cs_resolve`）**：每个发射源 1 个 32 线程工作组，依据世界时间 $t$ 直接解析计算雪花风飘或萤火虫 Lissajous 轨迹位置；对落入 $[0.3, 23]\text{ m}$ 视锥的粒子，在 $5\times 5$ 像素邻域逐像素比对 `vis64_buf` 深度遮挡，并将高斯权重 $w(x,y) = \exp\!\big(-2(x^2+y^2)/r^2\big)$ 乘以 10-bit 定点标度 `1024` 经 `InterlockedAdd` 累加进 `ParticleEnergy`（完全消除重叠粒子排序依赖），最后在 `cs_resolve` 线性加权叠加至 `bb.hdr_color`（上限 `6.0`）。

---

## 4. 运行时逻辑与执行流程

`render-effects` 的 5 组节点分布在渲染图后半段，与 `render-denoise::add_reflection_filter` 和 `render-post::add_reconstruction_guides` 紧密衔接（全部执行于 `RdgQueue::Graphics`）：

```mermaid
flowchart TD
    Up["上游: render-denoise (ResolvedLighting) / render-lighting (SkyResources / LightGrid / WorldCache)"] --> FogI["FogInject (160x90x64 VSM或RayQuery + 局部光注入)"]
    FogI --> FogInt["FogIntegrate (64片前到后 Beer-Lambert 积分 -> VolumetricFog)"]

    Up --> RefT["ReflectionTrace (SSR / Hybrid RT + 可选 ReSTIR 重采样 -> SpecularSignal)"]
    RefT --> DenR["中间插入: render-denoise (TemporalReflections -> FilteredSpecular)"]
    DenR --> RefC["ReflectionComposite (按置信度替换 SkySpecular, 交换 resolved <-> reflections)"]
    RefC --> Trans["Transmission (电介质 Snell/Fresnel/Beer-Lambert 多界面追踪, 交换 resolved <-> reflections)"]

    Trans --> Guide["中间插入: render-post (ReconstructionGuides 读取大气前表面光照)"]
    Trans --> Atmo["Atmosphere (SkyView + 3D空中透视 + 地平线雾 + Froxel体积雾 -> bb.hdr_color)"]
    FogInt --> Atmo

    PCG["WorldScatter (13^3 世界4m网格 PCG 散点)"] --> PClr["ParticleClear (清零 ParticleEnergy)"]
    PClr --> PSplat["ParticleSplat (解析轨迹 + vis64 遮挡 + 5x5 定点原子高斯散射)"]
    Atmo --> PComp["ParticleComposite (叠加粒子能量至 bb.hdr_color)"]
    PSplat --> PComp
    PComp --> Post["下游: render-post (自动曝光 / TAA / Bloom / ACES) 或 render-ngx (DLSS)"]
```

### 关键黑板交换约定

- **`bb.resolved_lighting` 与 `bb.reflections` 乒乓交换**：`ReflectionComposite` 与 `Transmission` 均从 `bb.resolved_lighting` 读取上一阶段结果、写入 `bb.reflections`，并在录制结束时执行 `std::mem::swap(&mut bb.resolved_lighting, &mut bb.reflections)`。因此无论反射或透射是否开启，下游 `ReconstructionGuides` 与 `Atmosphere` 始终无条件从 `bb.resolved_lighting` 读取最新表面光照。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 黑板资源 | 生产者 | 消费节点 |
| :--- | :--- | :--- |
| `ResolvedLighting`、`FilteredSpecular` | `render-denoise` | `ReflectionTrace`、`ReflectionComposite`、`Transmission`、`Atmosphere` |
| `SkyResources`（`SkyView`/`SkyAerial`/`SkyPrefilter`/`SkySH`/`CloudDensity`）、`SkySpecular`、`CameraLightGrid`、`LightingCacheFrame`、`DirectionalCache` | `render-lighting` | `FogInject`、`ReflectionTrace`、`ReflectionComposite`、`Transmission`、`Atmosphere` |
| `VsmResources`（可选，VSM 激活时） | `render-shadow` | `FogInject`（当主 TLAS 未启用时用于体积光阴影） |
| `Visibility`（`vis64_buf`）、`GBuffer`、`MotionVectors`、`surface_buf` | `render-geometry` / `render-material` | 反射、透射、大气与粒子深度遮挡 |
| `TLAS`（主阴影 / 表面查询） | `engine-render-core` (`RayScene`) | 由 `Reflections` / `Transmission` 的 `request_resources` 按需激活 |

### 5.2 下游输出

| 逻辑产品 / 黑板资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `SpecularSignal`（含可选 `paths: PixelHistory`） | `render-denoise`（`TemporalReflections`） | 未滤波镜面反射样本（64 bit/px）与 32 B/px 随机路径历史。 |
| `ReflectedLighting` / `TransmittedLighting`（乒乓更新 `bb.resolved_lighting`） | `render-post`（`ReconstructionGuides`）、`Atmosphere` | 含反射/透射的完整大气前表面 HDR 光照（`.a` 编码反应式权重供 TAA/DLSS 抑制鬼影）。 |
| `Hdr`（`bb.hdr_color`） | `render-post`、`render-ngx` | 包含天空、空中透视、体积雾与粒子的完整场景线性 HDR 帧缓冲。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L55-L68)：
- **零兄弟特性互依**：禁止依赖任何其他 `render-*` 或 `scene-*` crate；
- **零 Vulkan / `ash` 依赖（CI 显式强断言）**：`module_boundaries.rs` 明确将 `render-effects` 列入禁止依赖 `engine-rhi-vulkan` 与 `ash` 的特性包集合。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-effects（含 build.rs 全部 14 个 Slang -> SPIR-V 入口编译）
cargo check -p render-effects --offline --locked

# 2. 运行 CI 模块依赖边界测试（验证 render-effects 零 engine-rhi-vulkan/ash/render-* 依赖）
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证默认渲染图完整拓扑及瞬态目标生命周期（含 resolved_lighting <-> reflections 交互）
cargo test -p engine-runtime render_systems --offline --locked
```
