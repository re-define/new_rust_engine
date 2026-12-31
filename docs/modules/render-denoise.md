# `render-denoise` — 阴影、漫反射与镜面历史过滤

- **所属层级**　Layer 3
- **Crate 路径**　[`crates/render-denoise`](../../crates/render-denoise/Cargo.toml)
- **实现入口**　[schedule.rs](../../crates/render-denoise/src/schedule.rs) · [temporal.rs](../../crates/render-denoise/src/temporal.rs) · [pipelines.rs](../../crates/render-denoise/src/pipelines.rs)

## 职责与边界

降噪阶段读取含噪信号、运动与几何属性，产出可以合成的稳定结果。它依赖上游正确报告命中、粗糙度和运动，不负责重建遗漏的几何。

## 数据流与生命周期

[运行时注册顺序](../../crates/engine-runtime/src/render_systems.rs)决定三个节点的输入。主阴影先过滤再进入直接光照，漫反射滤波和合成产出 `ResolvedLighting`，反射滤波放在 `ReflectionTrace` 与 `ReflectionComposite` 之间。切镜、尺寸变化或关闭效果后要拒绝失效历史。

### 协作模块与运行条件

`render-denoise` 将降噪与上游光线采样解耦（共 **3 个 Compute 着色器目标**），按信号物理特性提供三条独立滤波器（启用 Ray Reconstruction 时由重建器接管降噪，仅保留漫反射节点的 HDR 合成）：

1. **`TemporalShadow`（`add_shadow_filter`）**　针对太阳圆盘软阴影的 `10×10` LDS 分块邻域统计、平面相容度与深度门控重投影及方差扩张十字邻域历史钳制（含二阶矩 `m2` 重同步与裁剪帧龄封顶）。
2. **`RelaxAtrous`（`add_diffuse_filter`）**　对低频 `IndirectDiffuse` 执行 `12×12` LDS 预载的边缘保持 3×3 步长-2 À-Trous 小波滤波（自发光/金属表面早退，保持 `DirectLighting` 与 `SkySpecular` 原始锐度），随后调制反照率合成初始 HDR 场景颜色。
3. **`TemporalReflections`（`add_reflection_filter`）**　以 `8×8` 输出块共享 `10×10` 的射线结果、深度、运动标签与法线。屏幕外的边界保持未命中，所有线程先同步再退出。结合粗糙度锥空间预聚合、`motion.z > 0` 与当前 `vis64` 深度验证及**镜面虚像点（Virtual-Point）视差重投影**的时间高光滤波器，并将反射消失的单帧响应标记写入反射历史元数据，交由下游反射合成。

### 跨帧状态契约

- **源码分工**　`src/lib.rs`（`RelaxAtrous` 与 HDR 合成）、`src/temporal.rs`（`TemporalShadow` / `TemporalReflections` 共享时间历史驱动）、`src/pipelines.rs`（`DenoisePipelines` 懒加载）、`src/schedule.rs`（三项注册入口）、`build.rs`（3 个 Compute 目标）。
- **Push Constants**　`DenoisePush`（56 B）、`temporal::Push`（72 B）。
- **图资源与模式切换**　三个内核均声明 `View`、`Visibility` 与 `GBuffer`，`receiver_buffers` 在启用几何引导时登记当前帧相机与 `vis64` 的 `ComputeStorageRead`，法线由采样图提供。`DenoiseMode::Off` 与 `RayReconstruction` 关闭两个时间滤波节点，漫反射节点走直通合成并跳过法线、相机与可见性读取（Gi12 三级探针滤波仍正常运行）。`SuperResolution` 允许输入先经引擎内降噪。
- **独立启停**　`Temporal::Shadow` 额外要求有效主阴影光源。启用反射滤波时请求遮挡物修订号，[historyLighting](../../shaders/lighting/world_cache/world_lights.slang) 读取接收点所在网格的结构修订号。动态反射物还要通过命中端点和运动校验。关闭主阴影时仍可过滤反射。
- **历史有效期**　阴影与反射各用一对视口私有的 `HistorySignal` 缓冲，每帧 16 B/px 加 16 B 帧尾。[视口历史](../../crates/engine-render-core/src/history.rs)先按投影、连续帧和光线配置判定复用。[PixelHistory](../../crates/engine-render-core/src/signals.rs) 仅在上一帧缓冲可用时登记读依赖，并将当前写入标为跨帧输出。[validPixels](../../shaders/sampling/validation.slang) 再核对帧号、抖动和模式。阴影模式为 `1`，反射无路径时为 `3`，有路径时为 `4`。切换反射重采样会拒绝不匹配的反射样本，直接光与 Gi12 的历史独立判定。
- **同槽替换**　`Push::bind_reflection` 只接受 `temporal = false` 的 8 B 原始 `SpecularSignal`。重复送入已滤波样本在 Debug 和 Release 均返回错误。可选路径按上一帧、当前帧的顺序绑定，冷启动时上一帧地址为零，停用时两项均为零。滤波完成后同一槽改为 `temporal = true` 的 16 B 样本并移除路径引用。停用滤波时合成阶段直接消费原始样本。

### 计算方法与适用条件

#### 半影方差扩张阴影时间钳制（`shaders/denoise/temporal.slang`）
工作组先以 `10×10` LDS 分块预载当前深度与阴影，中心像素直接复用 LDS 深度并读取法线与运动向量。对通过天空/深度一致性门控且切平面相容度 `compatible > 0.6` 的重投影历史样本，利用 5-tap 十字邻域极值 $[s_{\min}, s_{\max}]$ 与一/二阶矩 $(\mu, m_2)$ 构造自适应半影容差半径：
$$r = 0.025 + 0.11\sqrt{\max(0,\ m_2 - \mu^2)}$$
将历史阴影钳制在 $[s_{\min} - r,\ s_{\max} + r]$ 内并同步钳制二阶矩 `m2` 防止历史方差漂移，裁剪触发时封顶有效帧龄；高速屏幕运动（$> 2\text{ px}$）上限收紧至 `4` 帧，静止放宽至 `10` 帧。

#### 深度归一化平面核与 `12×12` SoA LDS 漫反射 À-Trous 滤波（`shaders/denoise/denoise_atrous.slang`）
步长为 2，同一像素只需要同奇偶性的行。成对的工作组分别负责 16 行中的奇数和偶数行，横向线程保持连续，每组边缘预取由 80 个点降至 56 个点。末尾不足一对的工作组按连续行处理，保留两侧各两行边界。工作组采用无填充 `12×12` SoA LDS 瓦片（5,760 B）共享步长-2 邻域采样，各线程自持中心像素寄存器以消除屏障后对 `vis64`、`GBuf_Normal`、`GBuf_Albedo` 与 `in_indirect` 的二次读取，对 `SHADING_EMITTER` 与纯金属早退，中心抽头赋权 `0.25` 并拒绝跨表面类型邻域；标准不透明表面的联合边缘停止权重结合视图空间**深度归一化切平面距离**与**相对深度差**
$$w = k_{\Delta x}k_{\Delta y}\,\operatorname{saturate}(\mathbf N_0\cdot\mathbf N_q)^{16}\,2^{-10000(\mathbf N_{0,v}\cdot\Delta\mathbf P/d_0)^2-120(|\Delta z|/d_0)^2}$$
`SHADING_FOLIAGE` 分支改用 $0.25+0.75|\mathbf N_0\cdot\mathbf N_q|$ 与 $\exp[-2.5(\|\Delta\mathbf P\|/\max(0.12d_0,0.25))^2]$。

#### 镜面虚像点视差重投影（`shaders/effects/reflection_denoise.slang`）
光滑反射面上的倒影位于反射平面下方的虚像深度处。设上一帧反射命中点为 $\mathbf{H}_{\text{old}}$（被反射动态物体在屏内时叠加其 3D 运动位移），当前像素接收面点为 $\mathbf{P}_{\text{prev}}$、法线为 $\mathbf{N}$，则镜像对称虚像点为：
$$\mathbf{P}_{\text{virt}} = \mathbf{H}_{\text{old}} - 2\mathbf{N}\Big((\mathbf{H}_{\text{old}} - \mathbf{P}_{\text{prev}})\cdot\mathbf{N}\Big)$$
滤波器按 $\operatorname{smoothstep}(0.20, 0.46, \text{roughness})$ 在虚像投影 UV 与接收面运动矢量 UV 间平滑过渡。若当前无反射而重投影命中上帧有效结果，当前历史颜色清零并在元数据写入 `7u << 13`，由 `shaders/effects/reflections.slang` 映射到 HDR 合成结果的 Alpha 通道。

## 修改与扩展

新增信号时先约定数值空间、无效值和历史长度，再补齐重投影、邻域约束和无历史首帧路径。改变缓冲格式要一并核对上游写入和下游采样。

## 验证与排障

在仓库根目录运行 `cargo test -p render-denoise --lib --offline --locked`。CPU 回归覆盖重建模式与主阴影独立启停、反射路径的地址与读依赖，以及错误样本格式的拒绝。加 `--release` 可复查发布构建的输入校验。

真机运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。重点看[离屏镜像和细杆抖动用例](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reflections.rs)，检查移动反射物消失和重新进入时的首帧响应，以及启用 TAA 后细杆的亮度波动。

分开观察静止无抖动、静止抖动和运动序列。若出现拖影，查看历史拒绝和运动向量。若细节变糊，对照原始信号与滤波结果，保持曝光固定。

### 关联文档

- 上游阴影、直接光与漫反射 GI：[render-shadow.md](render-shadow.md)、[render-lighting.md](render-lighting.md)
- 上游混合光线追踪反射与下游合成：[render-effects.md](render-effects.md)
