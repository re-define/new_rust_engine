# `render-denoise` 模块技术文档

## 1. 模块定位与核心职责

`render-denoise` 是引擎渲染特性层中的**模块化热切换时空降噪器（Hot-Switchable Spatio-Temporal Denoiser）**。与将全部信号混在一起粗暴模糊的传统后处理降噪不同，`render-denoise` 以 3 个精确插入渲染图不同阶段的独立逻辑节点运作，分别针对**主方向光阴影可见性**、**间接漫反射光照**与**镜面反射信号**实施物理特化的时空滤波：

1. **主阴影时间累积滤波（`add_shadow_filter` -> `TemporalShadow`）**：紧接 `render-shadow` 之后、直接光照之前执行。对抖动太阳盘硬件光线阴影或 VSM 掩码进行基于切平面与表面签名的跨帧时间重投影、4 邻域方差裁剪与运动自适应历史长度累积，产出 `FilteredShadow`。
2. **间接漫反射边缘保持 À-Trous 滤波与光照合成（`add_diffuse_filter` -> `RelaxAtrous`）**：紧接 `render-lighting` 间接光照之后执行。在不模糊锐利直接高光的前提下，对解调后的 `raw_indirect` 执行步长 2 的 $3\times 3$ 边缘保持 À-Trous 小波滤波，随后乘回材质反照率并与 `raw_direct` + `SkySpecular` 合成至 `bb.resolved_lighting`（同时透传镜面遮蔽 `.a` 跨越瞬态显存别名边界）；当 `DenoiseMode::Off` 时无缝退化为零滤波直通合成。
3. **镜面反射时空重构（`add_reflection_filter` -> `TemporalReflections`）**：紧接 `render-effects` 的反射追踪之后、表面合成之前执行。结合粗糙度投影波瓣 3×3 空间预重构、**虚像视差重投影（Virtual-Image Parallax Reprojection）**、真实光线终点 3D 验证与反应式方差裁剪，显著消除高频粗糙/光滑镜面反射噪点并抑制运动拖影。

> **架构设计边界**：`render-denoise` 被 [`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L61-L68) 强制约束为**零 `engine-rhi-vulkan` / `ash` 依赖**与**零兄弟 `render-*` 依赖**，完全通过 `RenderContext::pixel_history`、`RenderBlackboard` 与 `RenderRequests` 解耦集成。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-denoise/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-denoise/Cargo.toml`](../../crates/render-denoise/Cargo.toml) | 生产仅依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`；构建依赖 `engine-shader-build`。 |
| [`crates/render-denoise/build.rs`](../../crates/render-denoise/build.rs) | 编译 3 个 Compute 着色器入口：`denoise_atrous`、`temporal_shadow`（`temporal.slang::cs_shadow`）、`temporal_specular`（`temporal.slang::cs_specular`）。 |
| [`crates/render-denoise/src/lib.rs`](../../crates/render-denoise/src/lib.rs) | 定义 `DenoisePush`（56 B）与 `RelaxAtrousDenoiser`；实现间接光 À-Trous 滤波/直通合成并转发 `SkySpecular` 与镜面遮蔽通道。 |
| [`crates/render-denoise/src/temporal.rs`](../../crates/render-denoise/src/temporal.rs) | 定义 `Push`（72 B）与 `Temporal::{Shadow, Reflection}`；为反射滤波通过 `request_resources` 请求 `occluder_revisions()`，托管乒乓历史缓冲 `ShadowHistoryA/B` 与 `ReflectionHistoryA/B`（每像素 16 B），并发布 `FilteredShadow` / 更新 `SpecularSignal`。 |
| [`crates/render-denoise/src/schedule.rs`](../../crates/render-denoise/src/schedule.rs) | 导出 [`add_shadow_filter`](../../crates/render-denoise/src/schedule.rs#L5-L18)、[`add_diffuse_filter`](../../crates/render-denoise/src/schedule.rs#L20-L27) 与 [`add_reflection_filter`](../../crates/render-denoise/src/schedule.rs#L29-L43)。 |
| [`crates/render-denoise/src/pipelines.rs`](../../crates/render-denoise/src/pipelines.rs) | 定义 `DenoisePipelines`（3 个 Compute 管线句柄），借 `FeatureStorage::get_or_init` 延迟并行编译。 |

#### Push Constant ABI 尺寸契约

| 结构体 | 大小 | 定义位置 | 核心负载 |
| :--- | :---: | :--- | :--- |
| `DenoisePush` | 56 B | [`src/lib.rs`](../../crates/render-denoise/src/lib.rs#L19-L32) | `camera_bda`、`vis64_bda`、`environment`（`SkySpecular` BDA）、直/间接/法线/输出/反照率槽、`width`/`height`、`mode` |
| `Push` (`TemporalPush`) | 72 B | [`src/temporal.rs`](../../crates/render-denoise/src/temporal.rs#L12-L24) | `camera`、`vis`、`previous`/`current` 历史 BDA、`source`、`paths: [u64; 2]`（前后帧反射路径）、`motion`/`normal`/`image` 槽 |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 入口 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/temporal.slang`](../../shaders/temporal.slang) | `cs_shadow`, `cs_specular` `(8,8,1)` | 接收器解码、时间历史校验与阴影 4 邻域方差裁剪累积，并 `#include "reflection_denoise.slang"`。 |
| [`shaders/reflection_denoise.slang`](../../shaders/reflection_denoise.slang) | 头文件（`cs_specular` 实现） | 粗糙度投影波瓣 3×3 空间预重构 `reconstructSpecular`、虚像视差重投影与 3D 终点验证 `mirrorHistory`、反应式矩方差裁剪与消失标志保持。 |
| [`shaders/denoise_atrous.slang`](../../shaders/denoise_atrous.slang) | `cs_main` `(8,8,1)` | 步长 2 的 $3\times 3$ 法线/世界距离边缘保持 À-Trous 间接漫反射滤波，以及 `mode == 0` 直通合成。 |
| [`shaders/sampling/validation.slang`](../../shaders/sampling/validation.slang) | 共享头文件 | 跨帧帧号与抖动邮票校验 `validPixels`、抖动补偿重投影坐标 `previousPixel`、切平面掠射角兼容测试 `previousPlane`/`compatible`。 |
| [`shaders/specular_path.slang`](../../shaders/specular_path.slang) | 共享头文件 | 32 B 反射路径的实测方向解包 `measuredDirection`，供 `mirrorHistory` 校验随机反射射线终点。 |

---

## 3. 核心算法原理与数学公式

### 3.1 抖动补偿运动矢量重投影与切平面几何/材质拒绝

所有时间历史缓冲（每像素 16 B，含末尾 16 B 元数据邮票 `frame_id, jitter_x, jitter_y, mode`）统一经 [`shaders/sampling/validation.slang`](../../shaders/sampling/validation.slang) 验证连续性：仅当 `CAMERA_FLAG_RESET_HISTORY == 0`、帧号严格递增（`meta.frame + 1 == curr_frame`）、模式一致且邮票中的抖动与 `cam.previousJitter` 比特一致时，历史缓冲才允许重投影。

#### 1. 抖动补偿像素重投影

`motion_vectors.xy` 存储的是**去抖动**当前 UV 减去上帧 UV，而中间光照历史本身带有光栅亚像素抖动。因此历史像素中心坐标为：

$$\mathbf{p}_{\text{prev}} = \mathbf{p} + \left(\frac{1}{2}\big(\mathbf{j}^{(t)} - \mathbf{j}^{(t-1)}\big) - \mathbf{m}_{xy}\right) \odot (W, H)$$

#### 2. 切平面深度与材质/光照修订拒绝（`previousPlane` + `compatible`）

每个像素的历史引导字 `guide = (packGuide(z, tag, age), historyNormal(n, lights))` 打包了半精度视图深度 $z$、11 位稳定表面签名 `tag`（$1..2048$）、5 位历史年龄（$1..31$）、$9+9$ 位八面体法线与 14 位光照/遮挡修订哈希 `lights`（阴影模式编码 `skyRevision ^ surfaceEpoch`，反射模式编码世界空间局部光照与移动遮挡修订 `historyLighting(cam, p)`）。

为避免掠射表面在邻域采样时因普通深度差过大而被误拒，系统在预期上帧击中点处沿法线 $\mathbf{n}$ 构造视图空间切平面线性一阶斜率 $\mathbf{d}_{\text{slope}}$ 与基础容差 $\tau$：

$$\tau = \max\!\left(0.01,\; z_{\text{exp}} \left(0.003 + \frac{3.2}{|P_{11}|\, H}\right)\right)$$

$$\varepsilon_{\text{plane}}(\mathbf{q}) = (z_q - z_{\text{exp}})(\mathbf{n}\cdot\mathbf{r}_{\text{ray}}) + z_q\,\mathbf{d}_{\text{slope}}\cdot(\mathbf{q} - \mathbf{p}_{\text{prev}})$$

当表面签名 `tag`、光照修订 `lights` 不匹配，或 $|z_q - z_{\text{exp}}| > \max(\tau, 0.1 z_{\text{exp}})$，或 $|\varepsilon_{\text{plane}}(\mathbf{q})| > \tau$ 时权重归零拒绝；否则返回法线兼容权重：

$$w_{\text{compat}}(\mathbf{q}) = \operatorname{sat}\!\Big(5.0\cdot\big(\mathbf{n}_q \cdot \mathbf{n} - 0.80\big)\Big)$$

---

### 3.2 主阴影时间方差裁剪与运动自适应累积（`cs_shadow`）

在 [`shaders/temporal.slang`](../../shaders/temporal.slang#L49-L85) 中，对经 `compatible > 0.6` 验真的历史阴影均值 $\bar{v}_{\text{old}}$ 与二阶矩 $m_{2,\text{old}}$：

1. 在当前帧以十字 4 邻域 $\{(\pm 1,0), (0,\pm 1)\}$ 统计局部极值 $[v_{\min}, v_{\max}]$；
2. 利用历史标准差构造紧致半影容差半径 $r$ 并裁剪历史均值（使新露出的本影立刻响应、零拖尾，同时在半影区内保持平滑收敛）：

$$\sigma = \sqrt{\max\!\big(0,\; m_{2,\text{old}} - \bar{v}_{\text{old}}^2\big)}, \qquad r = 0.025 + 0.11\,\sigma$$

$$\bar{v}_{\text{clamped}} = \operatorname{clamp}\!\big(\bar{v}_{\text{old}},\; v_{\min} - r,\; v_{\max} + r\big)$$

3. 按屏幕像素运动速度判定动态上限（速度 $\|\mathbf{m}_{xy} \odot (W,H)\| > 2.0\text{ px}$ 时上限降至 4 帧，否则 10 帧）执行一阶递推平均：

$$\text{age} = \min\!\big(\text{age}_{\text{old}} + 1,\; N_{\max}\big), \qquad N_{\max} = \begin{cases} 4, & \|\Delta \mathbf{p}\| > 2\text{ px} \\ 10, & \text{其他} \end{cases}$$

$$v^{(t)} = \operatorname{lerp}\!\left(\bar{v}_{\text{clamped}},\; v_{\text{cur}},\; \frac{1}{\text{age}}\right), \qquad m_2^{(t)} = \operatorname{lerp}\!\left(m_{2,\text{old}},\; v_{\text{cur}}^2,\; \frac{1}{\text{age}}\right)$$

---

### 3.3 镜面反射空间波瓣预重构与虚像视差重投影（`cs_specular`）

[`shaders/reflection_denoise.slang`](../../shaders/reflection_denoise.slang) 针对镜面反射随视角强烈移动（非表面附着）的光学特性，分三步执行重建：

#### 1. 粗糙度投影波瓣 3×3 空间预滤波（`reconstructSpecular`）

给定命中距离 $t$ 与粗糙度 $r$（$\alpha = r^2$），计算微面元波瓣在屏幕上的投影像素半径并调制空间滤波开启度：

$$R_{\text{lobe}} = \frac{\alpha\, t\, |P_{11}|\, H}{\max(0.1,\; z + t)}, \qquad s = \operatorname{smoothstep}(0.6, 3.0, R_{\text{lobe}}) \cdot \operatorname{smoothstep}(0.085, 0.19, r)$$

在 $3\times 3$ 邻域内仅聚合表面签名一致、粗糙度差 $\le 0.05$、深度接近的样本，权重综合高斯距离、命中距离一致度 $a = \frac{|t_q - t|}{0.06 + 0.15 t}$ 与基于 $\alpha^2$ 的法线锥角权重：

$$w_q = 2^{-\|\mathbf{q}-\mathbf{p}\|^2 - \frac{1}{2}a^2} \cdot \operatorname{sat}\!\left(1 - \frac{\|\mathbf{n}_q - \mathbf{n}\|^2}{\max(4\times 10^{-4},\; 2\alpha^2)}\right) \cdot s$$

同步收集 $a < 1$ 的有效邻域色域上下界 $[\mathbf{L}_{\text{lo}}, \mathbf{L}_{\text{hi}}]$。

#### 2. 虚像视差重投影与 3D 实测终点校验（`mirrorHistory`）

对于当前反射击中点 $\mathbf{h} = \mathbf{p} + t\,\mathbf{d}_{\text{ray}}$（若存在 `paths` 则取真实随机采样方向，否则取理想镜面方向）：
- 当命中点位于屏幕可见层（`hitKind != 3`）且与 `vis64` 重建位置一致时，沿**被反射物体自身的运动矢量**回溯其上一帧世界位置 $\mathbf{h}_{\text{old}}$（即使反射地面完全静止，也能精确追踪移动角色的倒影！）；
- 将 $\mathbf{h}_{\text{old}}$ 关于上一帧接收平面 $(\mathbf{p}_{\text{recv,prev}}, \mathbf{n})$ 镜像反射得到**虚拟像点**，再投影至上一帧屏幕坐标 $\mathbf{p}_{\text{mirror}}$：

$$\mathbf{p}_{\text{virt}} = \mathbf{h}_{\text{old}} - 2\,\mathbf{n}\Big((\mathbf{h}_{\text{old}} - \mathbf{p}_{\text{recv,prev}})\cdot\mathbf{n}\Big)$$

- 随着表面粗糙度增大，反射运动逐渐从镜面虚像过渡到表面附着运动，最终双线性采样中心为：

$$\mathbf{p}_{\text{tap}} = \operatorname{lerp}\!\big(\mathbf{p}_{\text{mirror}},\; \mathbf{p}_{\text{surface}},\; \operatorname{smoothstep}(0.20, 0.46, r)\big)$$

对周围 4 个历史像素逐一检验接收器兼容度（`support >= 0.83`）与上一帧实测光线 3D 终点距离 $\|\mathbf{h}_{\text{prior}} - \mathbf{h}_{\text{old}}\| \le 0.06 + t(0.018 + 0.26 r^2) + 2.5\|\mathbf{p}\|/H$，彻底剔除跨物体反射鬼影。

#### 3. 反应式矩更新与方差自适应裁剪

计算相对亮度差异 $\Delta = \frac{Y(|\mathbf{L}_{\text{prior}} - \mathbf{L}_{\text{cur}}|)}{0.025 + Y(\mathbf{L}_{\text{cur}}) + Y(\mathbf{L}_{\text{prior}})}$ 并更新 3-bit 反应式二阶矩 $M = \operatorname{lerp}(M_{\text{old}}, \Delta^2, 0.35)$，历史裁剪半径与历史帧上限为：

$$\mathbf{r}_{\text{clip}} = 0.004 + (0.10 + 0.45 r)(\mathbf{L}_{\text{hi}} - \mathbf{L}_{\text{lo}}) + 0.08\sqrt{M}\,\mathbf{L}_{\text{cur}}$$

$$N_{\max} = 1 + \left\lfloor (5.0 + 12.0\,r) \cdot \text{trust} \cdot \big(1 - \operatorname{smoothstep}(0.15, 0.70, \Delta)\big) \right\rfloor$$

当此前存在反射的像素在本帧命中消失（`trace.y == 0`）时，写入零色值并置 1 帧反应标志位 `7 << 13`，防止旧倒影在静止地板上残留。

---

### 3.4 边缘保持 À-Trous 间接光照小波滤波与光照合成（`denoise_atrous.slang`）

[`shaders/denoise_atrous.slang`](../../shaders/denoise_atrous.slang) 仅对间接漫反射通道 `raw_indirect` 实施步长 $s = 2$ 的 $3\times 3$ 边缘保持 À-Trous 滤波（`k = {0.25, 0.5, 0.25}`），以保持直接光照高光与硬阴影边界绝对锐利：

$$w_{p,q} = k_{\Delta x}\, k_{\Delta y} \cdot w_n(p, q) \cdot w_p(p, q), \qquad q = \operatorname{clamp}\!\big(p + 2(\Delta x, \Delta y)\big)$$

$$w_n(p,q) = \max\!\big(0,\; \mathbf{N}_p \cdot \mathbf{N}_q\big)^{16}, \qquad w_p(p,q) = \exp\!\Big(-1.5\,\|\mathbf{P}_q - \mathbf{P}_p\|^2\Big)$$

滤波后的解调间接辐照度乘回饱和反照率 $\mathbf{a}_{\text{base}}$（自发光像素置零）并与直接光及环境镜面反射 `SkySpecular` 相加写入 `bb.resolved_lighting`（同时原样保留 `indirect.a` 镜面遮蔽）：

$$\mathbf{L}_{\text{resolved}}(p) = \mathbf{L}_{\text{direct}}(p) + \mathbf{L}_{\text{sky,spec}}(p) + \mathbf{a}_{\text{base}}(p)\cdot \frac{\mathbf{I}(p) + \sum_{q \neq p} w_{p,q}\,\mathbf{I}(q)}{1 + \sum_{q \neq p} w_{p,q}}$$

---

## 4. 运行时逻辑与执行流程

`render-denoise` 的 3 个节点分布在光照与特效管线的 3 个精确缝合点上，均在 `RdgQueue::Graphics` 队列执行，并按 `DenoiseMode` 热切换：

```mermaid
flowchart TD
    S_In["上游: render-shadow (ShadowMask)"] --> TS["TemporalShadow (4邻域方差裁剪 + 4/10帧自适应累积)"]
    TS -- "发布 FilteredShadow" --> DL["render-lighting (DirectLighting -> Direct / Indirect / SkySpecular)"]
    DL --> IND["render-lighting (Gi12 / IrradianceField -> Indirect)"]

    IND --> RA["RelaxAtrous (mode=1: 3x3步长2 À-Trous 滤波间接光 | mode=0: 直通合成)"]
    RA -- "输出 ResolvedLighting (含 .a 镜面遮蔽)" --> FX_Comp["下游: render-effects (SurfaceComposition)"]

    Ref_In["上游: render-effects (ReflectionTrace -> SpecularSignal + PixelHistory paths)"] --> TR["TemporalReflections (3x3波瓣重构 + 虚像视差重投影 + 3D终点校验)"]
    TR -- "更新 SpecularSignal (temporal=true)" --> FX_Comp
```

### 历史双缓冲与瞬态别名安全

- **全像素强制覆写契约**：`TemporalShadow` 与 `TemporalReflections` 在每帧无条件覆写全部像素（含天空与空洞像素），确保乒乓历史缓冲区永不残留两帧前的死数据。
- **瞬态显存别名桥接**：在 RDG 自动瞬态堆打包中，`bb.gtao_filtered` 的逻辑生命周期止于 `DirectLighting`，其物理显存可能与 `bb.resolved_lighting` 复用；因此 `DirectLighting` 将镜面遮蔽打包入 `bb.raw_indirect.a`，`RelaxAtrous` 将该 Alpha 通道完整透传至 `bb.resolved_lighting.a` 供下游反射合成消费。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 黑板资源 | 生产者 | 消费节点 |
| :--- | :--- | :--- |
| `ShadowMask`（`bb.shadow_mask`） | `render-shadow` | `TemporalShadow` |
| `Direct`（`bb.raw_direct`）、`Indirect`（`bb.raw_indirect`）、`SkySpecular` | `render-lighting` | `RelaxAtrous` |
| `SpecularSignal`（含可选 `paths: PixelHistory`） | `render-effects` | `TemporalReflections` |
| `Visibility`（`vis64_buf`）、`GBuffer`、`MotionVectors` | `render-geometry` / `render-material` | 全部 3 个节点 |
| `WorldLightGrid`（遮挡修订网格） | `render-lighting`（经 `Temporal::request_resources` 触发） | `TemporalReflections` |

### 5.2 下游输出

| 逻辑产品 / 黑板资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `FilteredShadow`（黑板自定义类型） | `render-lighting`（`DirectLighting`） | 仅在 `DenoiseMode != Off` 时发布；`DirectLighting` 缺失该条目时自动回退采样 `bb.shadow_mask`。 |
| `ResolvedLighting`（`bb.resolved_lighting`） | `render-effects`（`SurfaceComposition`） | 完整直接光 + 环境高光 + 滤波/直通间接漫反射（`.a` 携带镜面遮蔽）。 |
| 更新后的 `SpecularSignal`（`temporal: true`, `paths: None`） | `render-effects`（`SurfaceComposition`） | 替换原始追踪信号为每像素 16 B 时空重构记录（含反应式矩与接收器引导）。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L55-L68)：
- **零兄弟特性互依**：禁止依赖任何其他 `render-*` 或 `scene-*` crate；
- **零 Vulkan / `ash` 依赖（CI 显式强断言）**：`module_boundaries.rs` 明确将 `render-denoise` 列入禁止依赖 `engine-rhi-vulkan` 与 `ash` 的特性包集合。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-denoise（含 build.rs 全部 3 个 Slang -> SPIR-V 入口编译）
cargo check -p render-denoise --offline --locked

# 2. 运行 CI 模块依赖边界测试（验证 render-denoise 零 engine-rhi-vulkan/ash/render-* 依赖）
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证默认渲染图中 3 个降噪插入点的完整拓扑与生命周期别名
cargo test -p engine-runtime render_systems --offline --locked
```
