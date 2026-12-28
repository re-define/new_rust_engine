# `render-denoise` — 太阳阴影时间滤波、漫反射 À-Trous 与镜面虚像点视差反射降噪

- **所属层级**：Layer 3 — 去中心化渲染特性层（Decoupled Temporal & Spatial Denoising Feature Crate）
- **Crate 路径**：`crates/render-denoise`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-denoise` 将降噪器与上游光线采样完全解耦（共编译 **3 个 Compute 着色器目标**），按信号物理特性提供三条独立滤波器（且在启用 DLSS Ray Reconstruction 时自动退让由神经重建器接管）：

1. **`TemporalShadow`（`add_shadow_filter`）**：针对太阳圆盘软阴影的 `10×10` LDS 分块邻域统计、平面相容度/天空深度门控重投影与方差扩张十字邻域历史钳制（含钳制二阶矩 `m2` 重同步与裁剪帧龄封顶）。
2. **`RelaxAtrous`（`add_diffuse_filter`）**：仅针对低频 `IndirectDiffuse` 执行 `12×12` LDS 预载的边缘保持 3×3 步长-2 À-Trous 小波滤波（自发光/金属表面早退、保持 `DirectLighting` 与 `SkySpecular` 原始锐度），随后调制反照率合成初始 HDR 场景颜色。
3. **`TemporalReflections`（`add_reflection_filter`）**：结合粗糙度锥空间预聚合、`motion.z > 0` 与当前 `vis64` 深度验证及**镜面虚像点（Virtual-Point）视差重投影**的时间高光滤波器，并在虚像遮挡突变时主动向 `DisocclusionMask` 注入 1 帧反应标记通知下游 TAA 立即消除幽灵倒影。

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

## 3. 核心算法与数学公式

### 3.1 半影方差扩张阴影时间钳制（`shaders/denoise/temporal.slang`）
工作组先以 `10×10` LDS 分块预载当前深度、法线与阴影，对通过天空/深度一致性门控且切平面相容度 `compatible > 0.6` 的重投影历史样本，利用 5-tap 十字邻域统计极值 $[s_{\min}, s_{\max}]$ 与一/二阶矩 $(\mu, m_2)$，构造自适应半影容差半径：
$$r = 0.025 + 0.11\sqrt{\max(0,\ m_2 - \mu^2)}$$
将历史阴影钳制在 $[s_{\min} - r,\ s_{\max} + r]$ 内并同步钳制二阶矩 `m2` 防止历史方差漂移，裁剪触发时封顶有效帧龄；在高速屏幕运动（$> 2\text{ px}$）时将上限收紧为 `4` 帧、静止时放宽至 `10` 帧。

### 3.2 深度归一化平面核与 `12×12` LDS 漫反射 À-Trous 滤波（`shaders/denoise/denoise_atrous.slang`）
工作组通过 `12×12` LDS 瓦片共享步长-2 邻域采样，对 `SHADING_EMITTER` 与纯金属直接早退，中心抽头赋精确 `0.25` 权并拒绝跨表面类型邻域；标准不透明表面的联合边缘停止权重结合**深度归一化切平面距离**与**相对深度差**：
$$w = k_{\Delta x} k_{\Delta y}\cdot \operatorname{saturate}(\mathbf{N}_0\cdot\mathbf{N}_q)^{16}\cdot \exp\!\left(-\frac{|\mathbf{N}_0\cdot(\mathbf{P}_q - \mathbf{P}_0)|}{0.015\,d_0}\right)\cdot \exp\!\left(-40\frac{|d_q - d_0|}{d_0}\right)$$
对 `SHADING_FOLIAGE` 叶片接收体特化放宽双面次表面透射法线项为 $0.25 + 0.75|\mathbf{N}_0\cdot\mathbf{N}_q|$ 并辅以距离衰减，防止树冠正反交错叶片因法线反向而无法平滑空间探针噪声，同时在远景尺度下保持稳定的边缘停止能力。

### 3.3 镜面虚像点视差重投影（`shaders/effects/reflection_denoise.slang`）
光滑反射面（如积水柏油路）上的倒影并不附着于地面几何，而是位于反射平面下方的虚像深度处。设上一帧反射光线命中点为 $\mathbf{H}_{\text{old}}$（若被反射动态物体自身在屏幕内，还会叠加该物体的 3D 运动位移！），当前像素对应接收面点为 $\mathbf{P}_{\text{prev}}$、法线为 $\mathbf{N}$，则镜像对称虚像点为：
$$\mathbf{P}_{\text{virt}} = \mathbf{H}_{\text{old}} - 2\mathbf{N}\Big((\mathbf{H}_{\text{old}} - \mathbf{P}_{\text{prev}})\cdot\mathbf{N}\Big)$$
滤波器按 $\operatorname{smoothstep}(0.20, 0.46, \text{roughness})$ 在虚像投影 UV 与接收表面运动矢量 UV 之间平滑过渡；当移动行人走过静止水洼边缘导致虚像深度突变时，向 `DisocclusionMask` 写入 `7u << 13` 瞬态响应码，驱动下游 TAA 单帧释放陈旧倒影历史。

---

## 4. 相关文档

- 上游阴影、直接光与漫反射 GI：[render-shadow.md](render-shadow.md)、[render-lighting.md](render-lighting.md)
- 上游混合光线追踪反射与下游合成：[render-effects.md](render-effects.md)
