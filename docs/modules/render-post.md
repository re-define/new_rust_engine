# `render-post` 模块技术文档

## 1. 模块定位与核心职责

`render-post` 位于渲染特性层的最末端，负责将场景线性 HDR 渲染结果转化为稳定、无锯齿、曝光舒适且满足显示动态范围约束的最终输出帧 `bb.ldr_output`（逻辑产品 `Ldr`），同时充当引擎原生 TAA 与外部神经重建后端（如 `render-ngx` 的 DLSS / DLSS-RR）的统一适配桥梁。

模块向 `RenderSystemGraph` 提供两个解耦注册入口：
1. **`add_reconstruction_guides`（重建引导导出阶段）**：插入在 `render-effects::add_surface_composition` 之后、`Atmosphere` 之前（避免后续 `hdr_color` 瞬态显存别名覆写 GBuffer）。仅在启用外部重建（`SuperResolution` / `RayReconstruction`）时激活，将引擎内部约定（`vis64_buf` 深度、正反向去抖动运动矢量、GBuffer 材质叶与未滤波光线命中距离）一次性标准化为跨厂商通用的采样纹理。
2. **`add_post_systems`（核心后处理链）**：在 `bb.hdr_color` 就绪后依次执行：
   - **图像时间重建（`ImageReconstruction`）**：原生状态下运行基于感知压缩空间（GCS）的 5-tap Catmull-Rom **TAA**（含亚像素相位重建、方差裁剪与防鬼影状态机）；启用外部后端或缩放渲染时委托 `gpu_scene.reconstruction.dispatch` 发射 `ExternalDispatch`（附带运行期自动双线性回退）。
   - **64 桶对数亮度直方图自动曝光（`ExposureHistogram` -> `ExposureAdapt`）**：对 TAA 稳定后的 HDR 画面以半分辨率统计 24 档动态范围直方图，裁去极暗 10% 与极亮 5% 异常值并以非对称时间常数平滑适应曝光值 $\text{EV}(t)$。
   - **6 级 Dual-Kawase / Jimenez HDR 物理辉光金字塔（`BloomDown(0..5)` -> `BloomUp(5..1)`）**：借助 RDG 逐 Mip 子资源追踪器完成 Karis 抗萤火虫预滤波降采样与 9-tap 帐篷能量守恒升采样。
   - **Post-TAA CAS 锐化 + 曝光 + ACES Filmic 色调映射（`Tonemap`）**：仅对已稳定的 TAA 后画面执行 4 邻域对比度自适应锐化（零原始抖动回注），叠加物理辉光与自动曝光，经 ACES Filmic 曲线与 sRGB 编码输出至 `bb.ldr_output`。

> **架构设计边界**：`render-post` 被 [`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L61-L68) 强制约束为**零 `engine-rhi-vulkan` / `ash` 依赖**与**零兄弟 `render-*` 依赖**；即使调度 DLSS / DLSS-RR，也仅调用 `engine-render-core::reconstruction::Reconstruction::dispatch`，对 `render-ngx` 完全无感知。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-post/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-post/Cargo.toml`](../../crates/render-post/Cargo.toml) | 生产仅依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`；构建依赖 `engine-shader-build`。 |
| [`crates/render-post/build.rs`](../../crates/render-post/build.rs) | 编译 8 个 Compute 着色器入口：`reconstruction_guides`、`auto_exposure_hist`、`auto_exposure_adapt`、`bloom_prefilter`、`bloom_down`、`bloom_up`、`post_taa_aces`（`cs_taa`）、`post_tonemap`（`cs_tonemap`）。 |
| [`crates/render-post/src/lib.rs`](../../crates/render-post/src/lib.rs) | 定义 `ExposurePush`（32 B）、`BloomPush`（28 B）、`PostPush`（56 B）、`PostStage` 枚举及公开注册入口 [`add_reconstruction_guides`](../../crates/render-post/src/lib.rs#L92-L107) 与 [`add_post_systems`](../../crates/render-post/src/lib.rs#L111-L164)；按目标尺寸动态启用/禁用过小的 Bloom Mip 层级。 |
| [`crates/render-post/src/reconstruct.rs`](../../crates/render-post/src/reconstruct.rs) | 定义 `GuidePush`（80 B）与 `ReconstructionGuides`（当 `RayReconstruction` 激活时通过 `request_resources` 请求 `diffuse_hit_guide()`，并校验 `SpecularSignal` 未被提前时间滤波）；实现 `resolve()` 构造 `ReconstructionFrame` 并经 `gpu.reconstruction.dispatch` 提交外部内核及回退管线。 |
| [`crates/render-post/src/pipelines.rs`](../../crates/render-post/src/pipelines.rs) | 定义 `PostPipelines`（8 个 Compute 管线句柄），由 `FeatureStorage::get_or_init` 并行编译缓存。 |

#### Push Constant ABI 尺寸契约

| 结构体 | 大小 | 定义位置 | 核心负载 |
| :--- | :---: | :--- | :--- |
| `GuidePush` | 80 B | `src/reconstruct.rs` | `camera`/`visibility`/`reflections`/`indirect` BDA、`motion`/`albedo`/`normal`/`brdf` 槽、深度/运动输出槽及 6 个 Ray Reconstruction 引导输出槽 |
| `ExposurePush` | 32 B | `src/lib.rs` | `camera_bda`、`exposure_bda`（272 B `ExposureState`）、`hdr_slot`、`width`/`height`、`delta_time` |
| `BloomPush` | 28 B | `src/lib.rs` | `src_slot`/`dst_slot`、`dst_w`/`dst_h`、`threshold`（1.15）、`knee`（0.65）、`blend_weight` |
| `PostPush` | 56 B | `src/lib.rs` | `camera_bda`、`exposure_bda`、HDR/Bloom/History/Motion/OutHistory/OutLdr 槽、显示尺寸、`enable_taa`（0=直通，1=TAA，2=外部/缩放回退） |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 入口 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/reconstruction.slang`](../../shaders/reconstruction.slang) + [`shaders/reconstruction_guides.slang`](../../shaders/reconstruction_guides.slang) | `cs_main` `(8,8,1)` | 从 `vis64_buf` 提取 Reverse-Z 深度、转换输入像素单位反向运动矢量 `previousOffset`（天空齐次 $w=0$ 静态重投影），并可选输出 6 通道 Ray Reconstruction 引导（漫反射/镜面反照率、法线+粗糙度、反射/漫反射命中距离、遮挡变化）。 |
| [`shaders/post_taa_aces.slang`](../../shaders/post_taa_aces.slang) + [`shaders/camera_response.slang`](../../shaders/camera_response.slang) | `cs_taa`, `cs_tonemap` `(8,8,1)` | 感知 GCS 空间 3×3 相位高斯重构 + 5-tap Catmull-Rom 双三次历史采样 + 自适应方差裁剪 + `fp16` 表面对比度记忆与 1 帧边沿延迟裁剪；Post-TAA 4 邻域 CAS 锐化 + 辉光 + 曝光 + ACES Filmic + sRGB 输出。 |
| [`shaders/auto_exposure.slang`](../../shaders/auto_exposure.slang) | `cs_histogram` `(16,16,1)`<br>`cs_adapt` `(64,1,1)` 1 WG | 半分辨率共享内存 64 桶对数亮度直方图统计（覆盖 24 EV 档）；单工作组裁剪 10% 暗部 / 5% 亮部异常值、计算几何均亮与非对称指数时间适应并清零下帧桶。 |
| [`shaders/bloom_pass.slang`](../../shaders/bloom_pass.slang) | `cs_prefilter_down`, `cs_downsample`, `cs_upsample` `(8,8,1)` | Mip 0 13-tap Karis 逆亮度加权软膝预滤波、Mip 1..5 13-tap Jimenez 降采样与 Mip 5→0 9-tap Dual-Kawase 帐篷升采样累加。 |

---

## 3. 核心算法原理与数学公式

### 3.1 64 桶对数亮度直方图自动曝光与时间适应（`auto_exposure.slang` + `camera_response.slang`）

持久化 272 B 缓冲区 `ExposureState` 布局为：`uint bins[64]`（0..256 B）后接 4 个 32 位元数据字（`adapted_ev`, `target_ev`, `avg_lum`, `frame_stamp`）。

1. **半分辨率对数亮度分桶（`cs_histogram`）**：每线程采样 `px = tid.xy * 2`，在 `groupshared sHist[64]` 内局部聚合后再写回全局缓冲减少原子冲突。按 Rec.709 相对亮度 $Y = 0.2126 R + 0.7152 G + 0.0722 B$ 映射至 24 EV 档（$\log_2 Y \in [-12, +12]$），0 号桶专门过滤极暗像素（$Y < 2^{-12} \approx 2.4414\times 10^{-4}$）：

$$\text{bin}(Y) = \begin{cases} 0, & Y < 2^{-12} \\ \min\!\left(1 + \left\lfloor 63\cdot\operatorname{sat}\!\left(\dfrac{\log_2 Y + 12}{24}\right) \right\rfloor,\; 63\right), & Y \ge 2^{-12} \end{cases}$$

第 $i \in \{1,\dots,63\}$ 号桶的中心对数亮度为 $\ell_i = -12 + (i - 0.5)\frac{24}{63}$。

2. **去极值加权几何平均与非对称时间适应（`cs_adapt`）**：统计非零桶总像素数 $N = \sum_{i=1}^{63} c_i$，剔除最暗 $10\%$（$N_{\text{lo}} = \lfloor N/10 \rfloor$）与最亮 $5\%$（$N_{\text{hi}} = N - \lfloor N/20 \rfloor$）的截尾像素区间，设第 $i$ 桶落入 $[N_{\text{lo}}, N_{\text{hi}}]$ 的有效计数为 $\tilde{c}_i$，计算几何平均亮度与限幅目标曝光值：

$$\bar{Y} = \exp_2\!\left(\frac{\sum_{i=1}^{63} \tilde{c}_i\,\ell_i}{\sum_{i=1}^{63} \tilde{c}_i}\right), \qquad \text{EV}_{\text{target}} = \operatorname{clamp}\!\left(\log_2\!\left(\frac{k_{\text{key}}}{\max(\bar{Y}, 10^{-4})}\right),\; \text{EV}_{\text{base}} - \Delta,\; \text{EV}_{\text{base}} + \Delta\right)$$

当检测到首帧、非连续帧或相机硬切（`CAMERA_FLAG_CAMERA_CUT`）时直接重置为 $\text{EV}_{\text{target}}$；正常帧按人眼暗适应慢、明适应快的非对称速率（提亮 $r = 1.8\text{ s}^{-1}$，压暗 $r = 2.6\text{ s}^{-1}$）执行指数时间适应：

$$\text{EV}(t) = \operatorname{lerp}\!\Big(\text{EV}(t - \Delta t),\; \text{EV}_{\text{target}},\; 1 - e^{-r\,\Delta t}\Big)$$

---

### 3.2 感知 GCS 空间 TAA：相位高斯重构、Catmull-Rom 历史与防鬼影方差裁剪

[`shaders/post_taa_aces.slang`](../../shaders/post_taa_aces.slang) 的 `cs_taa` 在线性 HDR 上直接执行时间抗锯齿（**位于曝光与 Bloom 之前**，防止未稳定的高亮噪点在辉光中剧烈闪烁），并全程在感知压缩空间 **GCS**（Tone-Compressed Perceptual Space，$k = 0.17$）内进行统计、裁剪与混合以抑制高光能量失真：

$$\mathbf{g}(\mathbf{c}) = \frac{\max(\mathbf{c}, \mathbf{0})}{\max(\mathbf{c}, \mathbf{0}) + 0.17}, \qquad \mathbf{g}^{-1}(\mathbf{g}) = \frac{0.17\,\mathbf{g}}{\max(\mathbf{1} - \mathbf{g},\; 0.004)}$$

1. **当前帧亚像素抖动相位补偿与 3×3 统计**：由于当前光栅化像素偏移了 $\boldsymbol{\phi} = \frac{1}{2}\mathbf{j}_{\text{ndc}} \odot (W, H)$，在遍历 $3\times 3$ 邻域计算均值 $\boldsymbol{\mu}$、标准差 $\boldsymbol{\sigma} = \sqrt{\max(\mathbf{m}_2/9 - \boldsymbol{\mu}^2, 0)}$、包围盒 $[\mathbf{b}_{\min}, \mathbf{b}_{\max}]$ 与反应变化和 `changeSum` 的同时，以可分离高斯核 $w(o, \phi) = 2^{-6.75(o + \phi)^2}$（$o \in \{-1, 0, +1\}$）将当前帧精确重建至无抖动像素中心 $\mathbf{c}_{\text{cur,GCS}}$。
2. **天空解析旋转运动矢量与 5-Tap Catmull-Rom 历史重建**：几何像素取 `motion_vectors.xy`（`motion.z <= 0` 拒绝重投影）；天空像素（`curSample.a < 0.5`）以齐次方向向量 $(\mathbf{v}_{\text{dir}}, 0)$ 经 $\mathbf{VP}^{(t)}$ 与 $\mathbf{VP}^{(t-1)}$ 解析计算纯旋转运动矢量，消除视角平移引起的伪位移。历史采样使用 5-tap 折叠双线性权重实现的 **Catmull-Rom 双三次插值**（`sampleHistoryCatmullRom`），相比普通双线性采样大幅减少多次迭代模糊。
3. **运动/对比度自适应方差裁剪、反应式防鬼影与静态细线保护**：
   - 依据像素运动速度 $v = \|\mathbf{vel} \odot (W, H)\|$ 与局部边缘对比度 $C = \max(\mathbf{b}_{\max} - \mathbf{b}_{\min})$ 动态调节方差裁剪倍数 $\gamma \in [1.25, 2.55]$（运动时收紧至 `1.25` 零拖尾，静止高对比细线放宽至 `2.55` 保稳定）：

   $$\mathbf{c}_{\min} = \min(\mathbf{b}_{\min},\; \boldsymbol{\mu} - \gamma\boldsymbol{\sigma}) - s_{\text{slack}}, \qquad \mathbf{c}_{\max} = \max(\mathbf{b}_{\max},\; \boldsymbol{\mu} + \gamma\boldsymbol{\sigma}) + s_{\text{slack}}$$

   - **`fp16` Alpha 历史状态机（[`shaders/camera_response.slang`](../../shaders/camera_response.slang#L39-L82)）**：将 32 个表面桶、3 种裁剪偏移方向与 64 级历史对比度零损编码进 `RGBA16F` 历史图的正指数区间 $[1, 64)$ 中（天空 $< 0.5$）。对静止次像素倒角或细线，衰减记忆历史对比度 $C^{(t)} = \max(C, 0.716 C^{(t-1)})\cdot\text{stillness}$ 产生松弛量 $s_{\text{slack}}$，并在单帧 Halton 相位偶发越界时通过 `deferDisplayClamp` 将历史裁剪延后 1 帧（仅在同一静止表面且非反应像素上生效），彻底消除静态微几何闪烁。
   - **反应式瞬间刷新（`resolveChange`）**：消费来自反射/透射合成的反应信号 `curSample.a - 1.0` 与 $3\times 3$ 邻域一致性 `smoothstep(3.5, 7.5, changeSum)`，一旦反射倒影或透射背景发生真实突变即提升混合系数 $\alpha$ 瞬间清除旧历史：

   $$\mathbf{L}_{\text{resolved}} = \mathbf{g}^{-1}\Big(\operatorname{lerp}\big(\mathbf{h}_{\text{clamped}},\; \mathbf{c}_{\text{cur,GCS}},\; \alpha\big)\Big)$$

---

### 3.3 6 级 Dual-Kawase / Jimenez 物理辉光金字塔（`bloom_pass.slang`）

辉光金字塔共享单张 6 级 `RGBA16F` 图像 `bb.bloom_pyramid`（Mip 0 为半分辨率，每级宽高减半），各级由 RDG `RdgImageAccess::mip` 精确隔离读写屏障：

1. **Mip 0 — 13-Tap Karis 逆亮度软膝预滤波（`cs_prefilter_down`）**：以阈值 $T = 1.15$、软膝宽度 $K = 0.65$ 对亮度 $b = \max(R, G, B)$ 施加 $C^1$ 连续软截断（并封顶于 `16.0`）：

$$s = \frac{\operatorname{clamp}(b - T + K,\; 0,\; 2K)^2}{4K}, \qquad \mathbf{c}_{\text{pre}} = \min\!\left(\mathbf{c}\cdot\frac{\max(s,\; b - T)}{\max(b, 10^{-4})},\; 16.0\right)$$

将 13 个采样点分组为 5 个重叠 $2\times 2$ 子块 $\mathbf{g}_0 \dots \mathbf{g}_4$（中心块基础权重 $0.5$，四角块各 $0.125$），再乘以 **Karis 逆亮度权重** $w_k = \frac{b_k}{1 + Y(\mathbf{g}_k)}$ 归一加权，从根本上抑制单像素极亮高光引起的辉光爆闪。
2. **Mip 1..5 — 13-Tap Jimenez 能量守恒降采样（`cs_downsample`）**：使用中心 `0.125`、内四角 `0.125`、外十字 `0.0625`、外四角 `0.03125`（总和严格为 `1.0`）的 13 点双线性核逐级降采样。
3. **Mip 5→0 — 9-Tap Dual-Kawase 帐篷升采样（`cs_upsample`）**：以 $1.5$ 纹素半径采样 $\frac{1}{16}\begin{bmatrix}1&2&1\\2&4&2\\1&2&1\end{bmatrix}$ 帐篷滤波核，按层级权重 `[0.70, 0.75, 0.80, 0.85, 0.85]` 累加回上一级（`ComputeStorageReadWrite`）。

---

### 3.4 Post-TAA CAS 锐化、ACES Filmic 色调映射与显示编码（`cs_tonemap`）

1. **无抖动回注 Post-TAA CAS 锐化**：仅在非天空几何像素且未使用外部超分（`enable_taa != 2`）时，直接读取已稳定的 `taa_history_next` 十字 4 邻域均值 $\bar{\mathbf{n}}$ 计算高通细节 $\mathbf{h} = \mathbf{c} - \bar{\mathbf{n}}$，按局部对比度自适应衰减锐化强度以防止过冲黑边：

$$C = \frac{\|\mathbf{h}\|}{\|\mathbf{c}\| + 0.25}, \qquad \mathbf{c}_{\text{sharp}} = \max\!\Big(\mathbf{c} + 0.18\,\operatorname{sat}(1 - 1.8 C)\,\mathbf{h},\; \mathbf{0}\Big)$$

2. **物理曝光、Narkowicz ACES Filmic 与 sRGB 编码**：读取与本帧邮票（`exp_buf[67] == frame + 1`）匹配的自动适应曝光 $\text{EV}$（若自动曝光关闭或未就绪则回退相机静态 `camera_response.x`），执行曝光缩放 $\mathbf{x} = \operatorname{clamp}(\mathbf{c}_{\text{sharp}} + 0.065\,\mathbf{c}_{\text{bloom}}, 0, 65504)\cdot 2^{\text{EV}}$，经 ACES Filmic 曲线映射至 $[0, 1]$ 并应用 sRGB 伽马转换：

$$\operatorname{ACES}(\mathbf{x}) = \operatorname{sat}\!\left(\frac{\mathbf{x}(2.51\,\mathbf{x} + 0.03)}{\mathbf{x}(2.43\,\mathbf{x} + 0.59) + 0.14}\right), \qquad \mathbf{c}_{\text{sRGB}} = \max\!\big(\operatorname{ACES}(\mathbf{x}),\; \mathbf{0}\big)^{1/2.2}$$

（注：当前 `cs_tonemap` 统一输出 sRGB `R8G8B8A8Unorm` 呈现缓冲，尚不包含 PQ/ST.2084 HDR10 分支。）

---

## 4. 运行时逻辑与执行流程

`render-post` 将重建引导导出提前至大气合成前执行，而在后处理主链中利用 RDG 自动识别 **自动曝光** 与 **6 级辉光金字塔** 对 `ResolvedHdr`（`bb.taa_history_next`）的只读共享，最终在 `Tonemap` 节点汇合输出 `Ldr`：

```mermaid
flowchart TD
    Surf["上游: render-effects (SurfaceComposition 结束 / 尚未覆写 GBuffer)"] --> RG{"外部重建激活 ?"}
    RG -- "是 (SR / RR)" --> Guides["ReconstructionGuides (导出 Reverse-Z 深度 + 输入像素运动 + 可选 6 路 RR 引导)"]
    Surf --> Atmo["中间阶段: render-effects (Atmosphere + Particles -> bb.hdr_color)"]

    Atmo --> Rec{"ReconstructionMode ?"}
    Guides --> Rec

    Rec -- "Native (全分辨率)" --> TAA["TaaResolvePass (GCS 3x3相位重建 + Catmull-Rom + 方差裁剪 -> taa_history_next)"]
    Rec -- "SuperResolution / RayReconstruction" --> Ext["ExternalDispatch (委托 render-ngx DLSS/RR; 若运行期失败则自动执行 enable_taa=2 双线性回退)"]
    Rec -- "Native 且缩放" --> Scale["SpatialResolve (enable_taa=2 双线性升采样)"]

    TAA --> Hist["ExposureHistogram (半分辨率 64桶直方图)"]
    Ext --> Hist
    Scale --> Hist
    Hist --> Adapt["ExposureAdapt (10%/5% 截尾 + 非对称 EV(t) 适应 -> Exposure)"]

    TAA --> BD0["BloomPrefilterDownMip0 (13-tap Karis 软膝 -> Mip 0)"]
    Ext --> BD0
    Scale --> BD0
    BD0 --> BDn["BloomDownMip1..5 (13-tap Jimenez -> Mip 1..5)"]
    BDn --> BUp["BloomUpMip4..0 (9-tap Dual-Kawase 逐级累加回 Mip 0)"]

    Adapt --> TM["CasBloomAcesTonemapPass (Post-TAA CAS + 0.065*Bloom + 2^EV + ACES + sRGB -> bb.ldr_output)"]
    BUp --> TM
    TM --> Out["engine-render-core::FrameOutput (Present Blit / 帧回读)"]
```

### 帧间历史与回退安全保障

- **双缓冲历史乒乓**：`RenderBlackboard::register` 每帧按 `frame_index % 2` 交替将 `targets.taa_history[0/1]` 绑定为 `taa_history_prev`（初始布局 `ShaderReadOnlyOptimal`）与 `taa_history_next`。
- **曝光状态外部输出标记**：`ExposureAdapt` 对持久化 `ExposureState::buffer` 调用 `rdg.mark_external_buffer_output`，确保自动曝光历史不被死节点消除。
- **重建与显示分辨率解耦**：`ImageReconstruction`、`ExposureHistogram`、`Bloom` 与 `Tonemap` 全部工作在 `targets.display_extent()` 显示分辨率，而上游几何/光照工作在重建输入分辨率 `reconstruction.input`。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 黑板资源 | 生产者 | 消费阶段 |
| :--- | :--- | :--- |
| `Visibility`、`GBuffer`、`MotionVectors`、`Materials`、`SpecularSignal`、`DiffuseSignal` | `render-geometry`、`render-material`、`render-effects`、`render-lighting` | `ReconstructionGuides`（注：Ray Reconstruction 显式断言 `SpecularSignal.temporal == false`，确保输入为未滤波原始反射信号）。 |
| `Hdr`（`bb.hdr_color`） | `render-effects`（`Atmosphere` + `ParticleComposite`） | `ImageReconstruction`（`.a` 传递反应式变化标志及天空/几何分类）。 |
| `PreviousResolvedHdr`（`bb.taa_history_prev`） | 上一帧 `render-post` | `TaaResolvePass` |
| `gpu_scene.reconstruction` | `engine-render-core`（由 `engine-runtime` 注入外部 provider 如 `render-ngx`） | `ImageReconstruction`（`reconstruct::resolve`） |

### 5.2 下游输出

| 逻辑产品 / 物理资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `ResolvedHdr`（`bb.taa_history_next`） | 本帧 `ExposureHistogram` / `BloomDown(0)` / `Tonemap`、下帧 `TaaResolvePass`、`FrameOutput` | 显示分辨率重建后的线性 HDR 图像（`.a` 在原生 TAA 下打包 `DisplayHistory`）。 |
| `Exposure`（持久化 272 B `ExposureState`） | 本帧 `Tonemap`、下一帧 `render-lighting`（MegaLights / WorldCache 曝光标度） | 帧末存储最新 `adapted_ev`（偏移 64 字）与邮票 `frame + 1`（偏移 67 字）。 |
| `Ldr`（`bb.ldr_output`） | `engine-render-core::FrameOutput`（呈现 Blit / 截图回读） | `RenderSystemGraph::validate` 强约束图中必须存在 `Ldr` 写入者。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs#L55-L68)：
- **零兄弟特性互依**：禁止依赖任何其他 `render-*`（包括 `render-ngx`）或 `scene-*` crate；
- **零 Vulkan / `ash` 依赖（CI 显式强断言）**：`module_boundaries.rs` 明确将 `render-post` 列入禁止依赖 `engine-rhi-vulkan` 与 `ash` 的特性包集合。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-post（含 build.rs 全部 8 个 Slang -> SPIR-V 入口编译）
cargo check -p render-post --offline --locked

# 2. 运行 CI 模块依赖边界测试（验证 render-post 零 engine-rhi-vulkan/ash/render-* 依赖）
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证 engine-render-core 中的曝光、重建抖动与 RDG 逐 Mip 子资源屏障测试
cargo test -p engine-render-core --offline --locked

# 4. 验证 engine-runtime 默认渲染图 Ldr 生产者校验与拓扑合法性
cargo test -p engine-runtime render_systems --offline --locked
```
