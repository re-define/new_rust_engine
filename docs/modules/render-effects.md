# `render-effects` — 混合光追/ReSTIR 反射、电介质折射、风格化积云天穹与 Niagara GPU 特效

- **所属层级**：Layer 3 — 去中心化渲染特性层（Hybrid RT/ReSTIR Reflections, Dielectric Transmission, Stylized Cumulus Sky & Stateless/Niagara GPU VFX）
- **Crate 路径**：`crates/render-effects`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`、`engine-vfx`（及 `glam`；构建依赖 `engine-shader-build`）；`Cargo.toml` **零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-effects`（共编译 **25 个着色器目标**：21 Compute + 4 Raster，SSR 二次步进追踪器收敛至共享 `shaders/effects/reflections_common.slang`，噪声收敛至 `shaders/core/noise.slang`）负责主表面光照解析后的所有高阶光学层、大气体积合成与粒子特效渲染：

1. **三段式混合光线追踪反射与镜面相位空间 ReSTIR（`ReflectionClassify` + `add_reflection_trace` + `ReflectionComposite`）**：`ReflectionClassify` 作为独立 `AsyncCompute` 系统提前基于 `GBuffer`/`Vis64` 生成反射工作列表（零 `ResolvedLighting` 读依赖，与直接光并发执行）；后续融合 IGN 抖动二次步进 SSR（共享 `evalSsrHit` 与 13-bit 命中距离钳制 `<= 8191`）、远场 `DirectionalCache` 与硬件 `RayQuery` + `WorldCache` 命中着色（金属表面离屏回退采样 `SkyPrefilter` IBL），并对中高粗糙度表面（`rough > 0.20`）启用截断 GGX 相位空间时空重采样（ReSTIR）。
2. **原地更新 Snell 电介质折射透射（`TransmissionClassify` + `Transmission`）**：独立 `AsyncCompute` `TransmissionClassify` 提前完成透明像素波前预分类（零 `ResolvedLighting` 读依赖），随后直接在 `SceneColorHdr` 上原地计算精确非偏振 Fresnel 透射、Beer-Lambert 体积吸收、最多 3 层透明穿透与闭合介质最多 2 次全内反射（TIR），通过显式 `exited` 标志在循环结束未穿出时安全回退天空辐照度，省去整幅背景颜色拷贝。
3. **物理空中透视与吉卜力风格多瓣积云天穹（`add_atmosphere`）**：融合三线性 `AerialPerspective` 3D LUT、连续海拔指数地平线薄雾、反走样星空以及基于无缝柱面 `fbm3(cos, sin, y)` 噪声的 7 塔花椰菜体积积云 SDF 三色阶着色（当风格化天空权重 `>= 0.999` 时跳过物理天空采样）。
4. **无状态 PCG 环境粒子与 UE6 Niagara GPU 特效管线（`add_particle_systems`）**：
   - 无状态环境粒子在 `AsyncCompute` 上求值相机跟随 $13^3$ 格点的萤火虫/飞雪轨迹（单次 `view_proj` 变换 + 平滑亚像素圆形窗口）并通过定点原子累加实现顺序无关发光混合；
   - `NiagaraStage`（由 `VfxFramePacket::has_gpu_work()` 门控并按需懒加载，未发射粒子/丝带时 **0 显存 / 0 Pass 开销**；单帧排序与绘制列表 `NIAGARA_ALIVE_ALPHA` / `NIAGARA_ALIVE_ALPHA_UNSORTED` / `NIAGARA_ALPHA_BUCKETS` / `NIAGARA_ALIVE_ADD` 全部经 `TransientBufferPool` 别名复用）在 `AsyncCompute` 上以 **64 B 瘦身粒子（4.0 MiB）+ 1,024 槽持久发射器表（256 KiB）+ Ping-Pong 存活列表间接模拟派发（`cs_finalize_sim_args` + `DispatchSize::Indirect`）**驱动 65,536 粒子模拟（消除空闲/轻量场景的全池盲扫，支持 `VFX_FLAG_NEW_SPAWN` 首帧隔离、LWC 零移位快路径、`SimSpace::Local` 实时局部追踪、`SimTarget::Stateless` 确定性解析积分、24-hash 解析导数无散 3D Curl Noise、波前聚合原子、涡旋、吸引子、解析地面反弹），并对 `AlphaBlend` 烟雾粒子执行 **O(N) 256 桶对数距离深度计数排序**（1 屏障子群 `NiagaraAlphaPrefix` + 间接派发 `NiagaraAlphaScatter`）消除重叠半透明闪烁，最终以 **RGB 写掩码管线（`ColorWriteMask::RGB` 保护 `HdrColor.a` 天空标志）** 与独立烟雾丝带 `niagara_ribbon_alpha` 管线输出 `VkDrawIndirectCommand` 硬件光栅化 7 类程序化 SDF 精灵（在读取 `vis64` 软粒子深度前提前剔除圆/针外部像素）与双边刀光/闪电/烟雾丝带。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-effects/
├── build.rs            # 25 个 Slang 目标 (21 Compute 含 3 个硬件 RayQuery RT 与 2 个 Alpha 深度排序目标 + 4 个 Niagara 光栅目标)
└── src/
    ├── lib.rs          # Atmosphere 天穹/积云/空中透视合成与表面波动矩写入
    ├── reflections.rs  # ReflectionClassify -> Hybrid/ReSTIR Trace -> Shade -> ReflectionComposite
    ├── transmission.rs # 透明像素波前分类与 Snell + Beer-Lambert 原地透射折射
    ├── particles.rs    # AsyncCompute 无状态环境发光粒子散射与能量网格合成
    ├── niagara/        # NiagaraStage (mod.rs)、NiagaraGpuState 65K 粒子池与 Push ABI (state.rs)、异步计算模拟与 256 桶深度排序 (simulate.rs)、间接硬件光栅化 (render.rs)
    ├── pipelines.rs    # SkyEffects / Reflections / Transmission / Particles / Niagara 5 个按特性惰性管线束
    └── schedule.rs     # 4 组公共 RenderSystemGraph 注册入口
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`particles::Push` (48 B)、`EffectsPush` (56 B)、`NiagaraRenderPush` (56 B)、`NiagaraSimPush` (120 B)、`transmission::Push` (80 B)、`reflections::Push` (128 B)。

---

## 3. 核心算法与数学公式

### 3.1 截断 GGX 相位空间 ReSTIR 反射（`shaders/effects/restir_reflections.slang`）
为消除在不同法线/视线相邻像素间直接复用世界光线方向造成的雅可比失真，采样与时空水塘重采样（2 Sobol 候选 + 时间/空间 `ReuseBudget {2, 1}`）统一定义在截断 GGX 径向斜率 CDF 的二维随机数相位空间 $\mathbf{u} \in [0, 1)^2$ 上：
$$\text{cdf} = 0.75\,u_y, \qquad r_{\text{slope}} = \frac{\text{cdf}}{1 - \text{cdf}}$$
重采样胜出的相位坐标 $\mathbf{u}^*$ 被重新映射回**当前接收像素**自身的局部切线镜面标架再评估 BRDF 权重；最终 `ReflectionComposite` 仅替换被遮挡的天空高光差量 $\mathbf{c} \leftarrow \mathbf{c} + w_{\text{conf}}(\mathbf{L}_{\text{hit}} - \mathbf{L}_{\text{sky\_spec}})$。

### 3.2 电介质 Fresnel 透射与 Beer-Lambert 吸收（`shaders/effects/transmission.slang`, `shaders/core/dielectric.slang`）
由 Snell 定律计算折射角余弦 $\cos\theta_t = \sqrt{1 - \eta^2(1 - \cos^2\theta_i)}$（当根号内 $< 0$ 时触发全内反射 TIR），非偏振精确 Fresnel 透射率与介质内光程 $d$ 的 Beer-Lambert 衰减为：
$$T = 1 - \frac{1}{2}(r_s^2 + r_p^2), \qquad \mathbf{A}(d) = \exp\!\big(-\min(80.0,\ \boldsymbol{\sigma}_a\,d)\big)$$
薄介质（`thin == true`）不追踪内部体积网格，改用平行平板厚度横向偏移 `slabOffset` 直接采样后方场景。

### 3.3 解析导数无散 3D Curl Noise 粒子湍流（`shaders/core/noise.slang`, `shaders/effects/niagara_sim.slang`）
对三维值噪声标量势向量场 $\boldsymbol{\Psi}(\mathbf{x}) = (\psi_1, \psi_2, \psi_3)$ 在单次 8 角点格栅内直接解析求偏导（仅 24 次哈希，较 6 组中心有限差分减少 **6×** 计算与寄存器压力）计算旋度 $\nabla \times \boldsymbol{\Psi}$：
$$\mathbf{v}_{\text{curl}} = \left(\frac{\partial \psi_3}{\partial y} - \frac{\partial \psi_2}{\partial z},\ \frac{\partial \psi_1}{\partial z} - \frac{\partial \psi_3}{\partial x},\ \frac{\partial \psi_2}{\partial x} - \frac{\partial \psi_1}{\partial y}\right)$$
所得速度场恒满足散度 $\nabla \cdot \mathbf{v}_{\text{curl}} = 0$，赋予火花与烟雾真实的不可压缩流体涡旋感且不聚团塌缩。

---

## 4. 相关文档

- CPU 特效资产与 `VfxFramePacket` 编译端：[engine-vfx.md](engine-vfx.md)
- 反射时间滤波器：[render-denoise.md](render-denoise.md)
- 下游图像重构与色调映射：[render-post.md](render-post.md)
