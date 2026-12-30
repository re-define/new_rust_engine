# `render-denoise` — 太阳阴影时间滤波、漫反射 À-Trous 与镜面虚像点视差反射降噪

- **所属层级**：Layer 3 — 去中心化渲染特性层（Decoupled Temporal & Spatial Denoising Feature Crate）
- **Crate 路径**：`crates/render-denoise`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-denoise` 将降噪器与上游光线采样完全解耦（共编译 **3 个 Compute 着色器目标**），按信号物理特性提供三条独立滤波器（在启用 Ray Reconstruction 时由重建器接管降噪，保留 HDR 合成）：

1. **`TemporalShadow`（`add_shadow_filter`）**：针对太阳圆盘软阴影的 `10×10` LDS 分块邻域统计、平面相容度与深度门控重投影与方差扩张十字邻域历史钳制（含钳制二阶矩 `m2` 重同步与裁剪帧龄封顶）。
2. **`RelaxAtrous`（`add_diffuse_filter`）**：仅针对低频 `IndirectDiffuse` 执行 `12×12` LDS 预载的边缘保持 3×3 步长-2 À-Trous 小波滤波（自发光/金属表面早退、保持 `DirectLighting` 与 `SkySpecular` 原始锐度），随后调制反照率合成初始 HDR 场景颜色。
3. **`TemporalReflections`（`add_reflection_filter`）**：结合粗糙度锥空间预聚合、`motion.z > 0` 与当前 `vis64` 深度验证及**镜面虚像点（Virtual-Point）视差重投影**的时间高光滤波器，并将反射消失的单帧响应标记写入反射历史元数据，交由下游反射合成。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-denoise/
├── build.rs         # 3 个 Slang Compute 目标 (denoise_atrous, temporal_shadow, temporal_specular)
└── src/
    ├── lib.rs       # RelaxAtrous 漫反射间接光 À-Trous 滤波与直接/间接 HDR 合成系统
    ├── temporal.rs  # TemporalShadow 与 TemporalReflections 共享时间历史重投影驱动器
    ├── pipelines.rs # DenoisePipelines 懒加载编译
    └── schedule.rs  # add_shadow_filter / add_diffuse_filter / add_reflection_filter 注册入口
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`DenoisePush` (**56 B**)、`temporal::Push` (**72 B**)。

---

### 2.1 图资源与跨帧状态

- 三个滤波内核共同声明 `View`、`Visibility` 和 `GBuffer`。`receiver_buffers` 在实际使用几何引导时向 RDG 注册当前帧相机与 `vis64` 的计算读取，法线由采样图像提供。
- `DenoiseMode::Off` 和 `RayReconstruction` 关闭两个时间滤波节点，漫反射节点仍合成直接光、间接光、反照率和可选天空镜面光。该直通分支跳过法线、相机与可见性读取。`SuperResolution` 允许输入先在引擎内降噪。
- [temporal.rs](../../crates/render-denoise/src/temporal.rs) 中的 `Temporal::Shadow` 还要求有效的主阴影光源，`Temporal::Reflection` 只在反射启用时请求遮挡物修订号。关闭主阴影不会连带关闭反射滤波，切换重建提供方则重新判定两个滤波器的启用状态。
- 阴影与反射均使用独立 `HistorySignal` 及对应的双缓冲历史键。每像素历史记录 16 B，尾部帧号、抖动和模式占 16 B。`PixelHistory::declare` 仅在可复用时声明上一帧读取，将当前写入标记为跨帧输出。
- 反射滤波读取 `SpecularSignal` 原始 8 B 样本、可选前后两帧光线路径和世界灯光网格。缺少原始信号时返回黑板错误。输出通过同一槽发布 `temporal = true` 的 16 B 样本并移除路径引用。

## 3. 核心算法与数学公式

### 3.1 半影方差扩张阴影时间钳制（`shaders/denoise/temporal.slang`）
工作组先以 `10×10` LDS 分块预载当前深度与阴影，中心像素直接复用 LDS 深度并读取法线与运动向量，对通过天空/深度一致性门控且切平面相容度 `compatible > 0.6` 的重投影历史样本，利用 5-tap 十字邻域统计极值 $[s_{\min}, s_{\max}]$ 与一/二阶矩 $(\mu, m_2)$，构造自适应半影容差半径：
$$r = 0.025 + 0.11\sqrt{\max(0,\ m_2 - \mu^2)}$$
将历史阴影钳制在 $[s_{\min} - r,\ s_{\max} + r]$ 内并同步钳制二阶矩 `m2` 防止历史方差漂移，裁剪触发时封顶有效帧龄；在高速屏幕运动（$> 2\text{ px}$）时将上限收紧为 `4` 帧、静止时放宽至 `10` 帧。

### 3.2 深度归一化平面核与 `12×12` SoA LDS 漫反射 À-Trous 滤波（`shaders/denoise/denoise_atrous.slang`）
工作组采用无填充 `12×12` SoA LDS 瓦片（5,760 B）共享步长-2 邻域采样，各线程自持中心像素寄存器以消除屏障后对 `vis64`、`GBuf_Normal`、`GBuf_Albedo` 与 `in_indirect` 的二次读取，对 `SHADING_EMITTER` 与纯金属直接早退，中心抽头赋精确 `0.25` 权并拒绝跨表面类型邻域；标准不透明表面的联合边缘停止权重结合**深度归一化切平面距离**与**相对深度差**：
$$w = k_{\Delta x}k_{\Delta y}\,\operatorname{saturate}(\mathbf N_0\cdot\mathbf N_q)^{16}\,2^{-10000(\mathbf N_{0,v}\cdot\Delta\mathbf P/d_0)^2-120(|\Delta z|/d_0)^2}$$
其中 $\mathbf N_{0,v}$ 与 $\Delta\mathbf P$ 采用视图空间。`SHADING_FOLIAGE` 分支改用 $0.25+0.75|\mathbf N_0\cdot\mathbf N_q|$ 与 $\exp[-2.5(\|\Delta\mathbf P\|/\max(0.12d_0,0.25))^2]$。

### 3.3 镜面虚像点视差重投影（`shaders/effects/reflection_denoise.slang`）
光滑反射面（如积水柏油路）上的倒影并不附着于地面几何，而是位于反射平面下方的虚像深度处。设上一帧反射光线命中点为 $\mathbf{H}_{\text{old}}$（若被反射动态物体自身在屏幕内，还会叠加该物体的 3D 运动位移！），当前像素对应接收面点为 $\mathbf{P}_{\text{prev}}$、法线为 $\mathbf{N}$，则镜像对称虚像点为：
$$\mathbf{P}_{\text{virt}} = \mathbf{H}_{\text{old}} - 2\mathbf{N}\Big((\mathbf{H}_{\text{old}} - \mathbf{P}_{\text{prev}})\cdot\mathbf{N}\Big)$$
滤波器按 $\operatorname{smoothstep}(0.20, 0.46, \text{roughness})$ 在虚像投影 UV 与接收表面运动矢量 UV 之间平滑过渡。若当前没有反射且重投影找到上帧命中，当前历史颜色清零并在元数据写入 `7u << 13`。`shaders/effects/reflections.slang` 将响应码映射到 HDR 合成结果的 Alpha 通道。

### 3.4 跨阶段回归

[市场路面测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/market.rs) 逐帧读取直接光历史、Gi12 采集历史和反射重采样计数。切换反射重采样后，直接光和 Gi12 仍须复用各自的有效样本。反射重采样重启时只能产生新样本，后续帧还须恢复时域与空域复用。[重建测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction.rs) 另行核对光线重建接管直接光时间滤波后的帧图，Gi12 的三级探针滤波仍执行。

---

## 4. 相关文档

- 上游阴影、直接光与漫反射 GI：[render-shadow.md](render-shadow.md)、[render-lighting.md](render-lighting.md)
- 上游混合光线追踪反射与下游合成：[render-effects.md](render-effects.md)
