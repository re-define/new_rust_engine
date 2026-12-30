# `render-effects` — 混合光追/ReSTIR 反射、电介质折射、风格化积云天穹与 Niagara GPU 特效

- **所属层级**：Layer 3 — 去中心化渲染特性层（Hybrid RT/ReSTIR Reflections, Dielectric Transmission, Stylized Cumulus Sky & Stateless/Niagara GPU VFX）
- **Crate 路径**：`crates/render-effects`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`、`engine-vfx`（及 `glam`；构建依赖 `engine-shader-build`）；`Cargo.toml` **零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-effects`（共编译 **33 个着色器目标**：29 Compute + 4 Raster，含反射追踪/着色与透射的 `FIXED_OPAQUE_SURFACES` / `NO_INTERPRETED_MATERIALS` 零 VM 栈特化变体，SSR 二次步进追踪器收敛至共享 `shaders/effects/reflections_common.slang`，噪声收敛至 `shaders/core/noise.slang`）负责主表面光照解析后的所有高阶光学层、大气体积合成与粒子特效渲染：

1. **三段式混合光线追踪反射与镜面相位空间 ReSTIR（`ReflectionClassify` + `ReflectionTrace` + `ReflectionComposite`）**：`ReflectionClassify` 作为独立 `AsyncCompute` 系统提前基于 `GBuffer`/`Vis64`（先按着色模型早退再读取 `pixelLobes`）生成反射工作列表（零 `ResolvedLighting` 读依赖，与直接光并发执行）；后续融合 IGN 抖动二次步进 SSR（32-bit 深度读取、追踪二分深度并延后 5-tap `reflScreenLight` 至 `visibleProjection` 通过后执行）、远场 `DirectionalCache` 与硬件 `RayQuery` + `WorldCache` 命中着色（通过 `pending._pad` 复用 `origin.w`，未查缓存时走轻量 `hitSurface`，金属表面离屏回退采样 `SkyPrefilter` IBL），并对中高粗糙度表面（`rough > 0.20`）启用截断 GGX 相位空间时空重采样（ReSTIR）；`ReflectionComposite` 对 `data.y == 0` 的非反射像素直接跳过读写。
2. **原地更新 Snell 电介质折射透射（`TransmissionClassify` + `Transmission`）**：独立 `AsyncCompute` `TransmissionClassify` 提前完成透明像素波前预分类（零 `ResolvedLighting` 读依赖），随后在硬件追踪路径上原地更新 `resolved_lighting`（延后读取目标光照以降低射线循环寄存器压力），计算精确非偏振 Fresnel 透射、Beer-Lambert 体积吸收、最多 3 层透明穿透与闭合介质最多 2 次全内反射（TIR），通过显式 `exited` 标志在循环结束未穿出时安全回退天空辐照度，省去整幅背景颜色拷贝。
3. **物理空中透视与吉卜力风格多瓣积云天穹（`add_atmosphere`）**：融合三线性 `AerialPerspective` 3D LUT、连续海拔指数地平线薄雾、反走样星空以及基于无缝柱面 `fbm3(cos, sin, y)` 噪声的 7 塔花椰菜体积积云 SDF 三色阶着色（单 `sqrt` 7 塔 28 瓣最小平方距离、无三角函数方位角折返与两级解析 `fbm3` 上界早退；前景像素延后读取 `GpuStylizedParams`；当风格化天空权重 `>= 0.999` 时跳过物理天空采样）。
4. **无状态 PCG 环境粒子与 UE6 Niagara GPU 特效管线（`add_particle_systems`）**：
   - 无状态环境粒子在 `AsyncCompute` 上求值相机跟随 $13^3$ 格点的萤火虫/飞雪轨迹（单次 `view_proj` 变换 + 平滑亚像素圆形窗口）并通过定点原子累加实现顺序无关发光混合；
   - `NiagaraStage`（由 `VfxFramePacket::has_gpu_work()` 门控并按需懒加载，从未产生 GPU 工作的视口无需分配粒子池，已有粒子池在空闲期保留且不录制 Niagara Pass；单帧排序与绘制列表 `NIAGARA_ALIVE_ALPHA` / `NIAGARA_ALIVE_ALPHA_UNSORTED` / `NIAGARA_ALPHA_BUCKETS` / `NIAGARA_ALIVE_ADD` 全部经 `TransientBufferPool` 别名复用）在 `AsyncCompute` 上以 **64 B 瘦身粒子（4.0 MiB）+ 1,024 槽持久发射器表（256 KiB）+ Ping-Pong 存活列表间接模拟派发（`cs_finalize_sim_args` + `DispatchSize::Indirect`）**驱动 65,536 粒子模拟（消除空闲/轻量场景的全池盲扫，支持 `VFX_FLAG_NEW_SPAWN` 首帧隔离、LWC 零移位快路径、`SimSpace::Local` 实时局部追踪、`SimTarget::Stateless` 确定性解析积分、24-hash 解析导数无散 3D Curl Noise、波前聚合原子、涡旋、吸引子、解析地面反弹），并对 `AlphaBlend` 烟雾粒子执行 **O(N) 256 桶对数距离深度计数排序**（1 屏障子群 `NiagaraAlphaPrefix` + 间接派发 `NiagaraAlphaScatter`）消除重叠半透明闪烁，最终以 **RGB 写掩码管线（`ColorWriteMask::RGB` 保护 `HdrColor.a` 天空标志）** 与独立烟雾丝带 `niagara_ribbon_alpha` 管线输出 `VkDrawIndirectCommand` 硬件光栅化 7 类程序化 SDF 精灵（在读取 `vis64` 软粒子深度前提前剔除圆/针外部像素）与双边刀光/闪电/烟雾丝带。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-effects/
├── build.rs            # 33 个 Slang 目标 (29 Compute 含硬件光追特化变体与 2 个 Alpha 深度排序目标 + 4 个 Niagara 光栅目标)
└── src/
    ├── lib.rs          # Atmosphere 天穹/积云/空中透视合成与表面波动矩写入
    ├── reflections.rs  # ReflectionClassify -> Hybrid/ReSTIR Trace -> Shade -> ReflectionComposite
    ├── transmission.rs # 透明像素波前分类与 Snell + Beer-Lambert 原地透射折射
    ├── particles.rs    # AsyncCompute 无状态环境发光粒子散射与能量网格合成
    ├── niagara/
    │   ├── mod.rs          # NiagaraStage 门控和调度
    │   ├── state.rs        # 按视口分配的粒子池、Push ABI、NiagaraFrameInfo
    │   ├── upload.rs       # 双槽上传、丝带分组与相机历史
    │   ├── upload/tests.rs # 首帧清池、切镜、双精度位移与丝带分组回归
    │   ├── simulate.rs     # 异步计算模拟与 256 桶深度排序
    │   └── render.rs       # 间接硬件光栅化
    ├── pipelines.rs    # SkyEffects / Reflections / Transmission / Particles / Niagara 5 个按特性惰性管线束
    └── schedule.rs     # 4 组公共 RenderSystemGraph 注册入口
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`particles::Push` (48 B)、`EffectsPush` (56 B)、`NiagaraRenderPush` (56 B)、`NiagaraSimPush` (120 B)、`transmission::Push` (80 B)、`reflections::Push` (128 B)。

### 2.1 跨阶段契约与视口生命周期

各阶段通过 `BlackboardSlot` 发布中间结果，由 `RenderSystemGraph` 对照 `schedule.rs` 的写声明审计。反射的分类、追踪与合成分别录制，合成只取镜面信号和天空高光，不再重新绑定追踪阶段的 LUT。屏幕空间透射使用 `ReflectionScratchSlot` 交换输入与输出，硬件追踪路径原地写入。

图中每个使用 `GpuCamera` 的阶段都声明实际缓冲读取。仅在推送常量中传递设备地址，RDG 无法推导该地址指向的资源。

| 阶段 | 帧常量及访问方式 |
| --- | --- |
| 反射与透射分类、屏幕空间反射与透射、硬件反射追踪 | 以 `ComputeStorageRead` 读取 `camera_buf`。屏幕空间分支采样预滤波天空，省去天空球谐和云密度的读依赖。 |
| `HybridReflectionsShade` 和 `HybridTransmission` | 读取相机，并声明由 `weather(cam)` 间接读取的 `atmosphere_buf`。命中着色使用天空球谐，启用云场时还读取云密度。 |
| `AtmosphereComposite` | 直接读取相机、大气和风格化参数。 |
| `WorldScatter`、`ParticleSplat` 与 `ParticleComposite` | 通过 `View` 声明相机输入，使用 `ComputeStorageRead`。`ParticleClear` 仅清空能量。 |
| `NiagaraRenderHDR` | 光栅阶段使用 `GraphicsStorageRead` 读取相机。 |

`ReflectionComposite` 只合成已完成的信号，既无需相机，也无需大气常量。

| 逻辑产品 | 发布者 | 消费方式 |
| --- | --- | --- |
| `ReflectionWork` | `ReflectionClassify` | 混合反射有可用 TLAS 时，追踪阶段必须取得信号、工作队列与命中队列 |
| `TransmissionWork` | `TransmissionClassify` | 混合透射有可用 TLAS 时，追踪阶段必须取得透明像素队列 |
| `PcgPoints` | `WorldScatter` | `ParticleSplat` 可选读取，关闭 PCG 时沿用着色器内的相机附近单发射点 |
| `ParticleEnergy` | `ParticleClear` | `ParticleSplat` 原子累加，`ParticleComposite` 读取合成 |
| `NiagaraVfx` | `NiagaraVfxSim` | `NiagaraVfxRender` 读取丝带分段、透明及加法精灵索引 |

[niagara/state.rs](../../crates/render-effects/src/niagara/state.rs) 引入 `vfx_struct_checks.rs`，与 [统一着色器构建入口](engine-shader-build.md) 生成的 `vfx_structs.slang` 对照。`GpuVfxParticle` 为 64 B，`GpuVfxEmitterDesc` 为 256 B，`GpuVfxSpawnBatch` 和 `GpuVfxRibbonQuad` 各为 112 B。这四种共享记录与上面的推送常量独立校验。

物理天空在星点和日月盘覆盖处写入 HDR alpha 0.25，其他天空写入 0。环境粒子合成时把有贡献像素的 alpha 提高到至少 0.25，使抖动中的萤火虫保留细节历史。几何表面原有的 1 到 2 不变。Niagara 的不透明度只参与颜色混合，保留上述标记。叶片等没有独立运动矢量的透明粒子经过天空时，原生 TAA 按全天空邻域的感知颜色变化更新历史，具体判据见 [render-post](render-post.md)。

Niagara 管线对象按设备共享，粒子池和上一帧相机位置保存在各自的 `RenderViewport.features`。上传槽跟随 `RenderContext::frame_slot()`，存活列表只在有 GPU 工作的帧翻转。首次使用、`reset_pool` 或镜头历史失效均触发一次清池。上传成功后先保存新相机位置，即使首包主动请求清池，下一普通帧也会保留已发射粒子。未重置时先以双精度计算上一帧位置减当前帧位置，再压缩成三分量单精度位移。

丝带按加法、烟雾分组，保留各组内部顺序。已有序帧直接传入映射缓冲，只在发生交错时复用排序暂存区。帧包编译器限制发射器、生成批次及丝带数量，上传失败由 RHI 返回错误。

---

## 3. 核心算法与数学公式

### 3.1 截断 GGX 相位空间 ReSTIR 反射（`shaders/effects/restir_reflections.slang`）
为消除在不同法线/视线相邻像素间直接复用世界光线方向造成的雅可比失真，采样与时空水塘重采样（2 Sobol 候选 + 时间/空间 `ReuseBudget {2, 1}`）统一定义在截断 GGX 径向斜率 CDF 的二维随机数相位空间 $\mathbf{u} \in [0, 1)^2$ 上：
$$\text{cdf} = 0.75\,u_y, \qquad r_{\text{slope}} = \frac{\text{cdf}}{1 - \text{cdf}}$$
重采样胜出的相位坐标 $\mathbf{u}^*$ 被重新映射回**当前接收像素**自身的局部切线镜面标架再评估 BRDF 权重；最终 `ReflectionComposite` 仅替换被遮挡的天空高光差量 $\mathbf{c} \leftarrow \mathbf{c} + w_{\text{conf}}(\mathbf{L}_{\text{hit}} - \mathbf{L}_{\text{sky\_spec}})$。

#### 反射分类与查询顺序

[分类与追踪](../../crates/render-effects/src/reflections.rs)共用 `Push::surface` 绑定相机、可见性、GBuffer、分辨率和 BRDF 查找表。两阶段都用 `loadReflSurface` 计算能量，`luts` 低 16 位必须是当前设备的 BRDF 槽。分类时高 16 位留零，追踪时写入预滤波天空槽。这样分类可与直接光并行，暗色表面也能按真实镜面响应入队。

[混合追踪](../../shaders/effects/reflections_rt_trace.slang)在默认和 `--rays mega` 模式下先用 `evalSsrHit` 查询当前帧可见深度。屏幕命中按硬件命中重投影的深度和朝向条件复核，远处命中按相同的粗糙度、能量和距离权重衰减置信度。置信度达到 0.94 时直接使用屏幕光照，其余射线按原有距离预算发起硬件查询。命中投影通过深度、朝向与材质校验时复用屏幕光照，否则进入独立命中着色。严格 `--rays hardware` 跳过屏幕预查。普通与 ReSTIR 反射共用该策略。

#### 粗糙反射的预算与天空高光替换

`shaders/core/bsdf.slang` 的 `traceWeight` 同时供反射分类、命中着色和世界缓存方向提议使用。按材质的感知粗糙度 $r$ 计算 GGX 宽度 $\alpha=r^2$，每个波瓣分别使用

$$w(r)=1-\operatorname{smoothstep}(0.18^2,\,0.38^2,\,\alpha).$$

$r\leq0.18$ 的光滑波瓣保留全部追踪权重，$r\geq0.38$ 回到预滤波天空。`TRACE_ROUGHNESS_LIMIT` 也是 `loadReflSurface` 的早退阈值。双层材质以底层和清漆的最小粗糙度判断是否追踪，实际贡献仍分别计算。命中与天空响应应用同一权重后取差值，等辐亮度不会叠加两份镜面能量。世界缓存用相同的权重分配方向采样概率。能量门槛保持 `0.001`，临界像素的入队数量可能随权重改变。

[物理光学契约](../../shaders/tests/optical_contracts.slang)逐档扫描 256 个粗糙度采样点，校验权重单调、有界及光滑端和粗糙端的取值，并在 GGX 宽度中点核验等权混合。[市场路面实机测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/market.rs)在固定时钟、交互时钟与反射重采样三种条件下各读取 224 帧。粗糙近段与等宽邻砖的蓝通道均值差须大于 15，同时检查逐像素标准差与突变反转次数。在此前使用 RTX 5070、1280×720、48 个 NPC、20.65 时的基准中，三组近距对比都约为 18.1 级，所有区域的逐像素时间标准差均值不超过 0.79，幅度大于 8 级的反向跳变均为 0。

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
