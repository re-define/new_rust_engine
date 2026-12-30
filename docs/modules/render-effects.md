# `render-effects` — 反射、透射、大气与粒子合成

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-effects`
- **实现入口**　[schedule.rs](../../crates/render-effects/src/schedule.rs) · [reflections.rs](../../crates/render-effects/src/reflections.rs) · [transmission.rs](../../crates/render-effects/src/transmission.rs) · [particles.rs](../../crates/render-effects/src/particles.rs)

## 职责与边界

效果包在主表面光照之上处理反射、透射、体积与粒子。加速结构、虚拟资源驻留和跨帧缓存由渲染内核管理，表面属性和场景光照从图资源读取。

- **工作区依赖**　`engine-render-core`、`engine-rhi`、`engine-vfx`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

默认反射路径先查屏幕空间，未命中时按配置与设备能力使用硬件射线补查。有效命中还需取得材质与入射光再合成。粒子和大气各自声明输入输出，避免读到尚未完成的目标。

### 协作模块与运行条件

`render-effects`（共 **33 个着色器目标**　29 Compute + 4 Raster，含反射追踪/着色与透射的 `FIXED_OPAQUE_SURFACES` / `NO_INTERPRETED_MATERIALS` 特化变体，复用 `shaders/effects/reflections_common.slang` 的 SSR 二次步进追踪器与 `shaders/core/noise.slang` 噪声函数）负责主表面光照解析后的高阶光学层、大气体积合成与粒子特效：

1. **三段式混合光线追踪反射与镜面相位空间 ReSTIR（`ReflectionClassify` + `ReflectionTrace` + `ReflectionComposite`）**　`ReflectionClassify` 在 `AsyncCompute` 上基于 `GBuffer`/`Vis64`（先按着色模型早退再读 `pixelLobes`）生成反射工作列表（无 `ResolvedLighting` 读依赖，与直接光并发）；后续融合 IGN 抖动二次步进 SSR（32-bit 深度读取、追踪二分深度并将 5-tap `reflScreenLight` 延后至 `visibleProjection` 通过后执行）、远场 `DirectionalCache` 与硬件 `RayQuery` + `WorldCache` 命中着色（`pending._pad` 复用 `origin.w`，未查缓存走轻量 `hitSurface`，金属离屏回退采样 `SkyPrefilter` IBL），并对中高粗糙度表面（`rough > 0.20`）启用截断 GGX 相位空间时空重采样（ReSTIR）；`ReflectionComposite` 对 `data.y == 0` 的非反射像素跳过读写。
2. **原地更新 Snell 电介质折射透射（`TransmissionClassify` + `Transmission`）**　`TransmissionClassify` 在 `AsyncCompute` 上完成透明像素波前预分类（无 `ResolvedLighting` 读依赖），硬件追踪路径原地更新 `resolved_lighting`（延后读取目标光照以降低射线循环寄存器压力），计算精确非偏振 Fresnel 透射、Beer-Lambert 体积吸收、最多 3 层透明穿透与闭合介质最多 2 次全内反射（TIR），通过显式 `exited` 标志在循环结束未穿出时回退天空辐照度。
3. **物理空中透视与吉卜力风格多瓣积云天穹（`add_atmosphere`）**　融合三线性 `AerialPerspective` 3D LUT、连续海拔指数地平线薄雾、反走样星空以及基于无缝柱面 `fbm3(cos, sin, y)` 噪声的 7 塔 28 瓣花椰菜体积积云 SDF 三色阶着色（单 `sqrt` 最小平方距离、无三角函数方位角折返与两级解析 `fbm3` 上界早退；前景像素延后读取 `GpuStylizedParams`；风格化天空权重 `>= 0.999` 时跳过物理天空采样）。
4. **无状态 PCG 环境粒子与 Niagara GPU 特效管线（`add_particle_systems`）**
   - 无状态环境粒子在 `AsyncCompute` 上求值相机跟随 $13^3$ 格点的萤火虫/飞雪轨迹（单次 `view_proj` 变换 + 平滑亚像素圆形窗口）并以定点原子累加实现顺序无关发光混合；
   - `NiagaraStage` 由 `VfxFramePacket::has_gpu_work()` 门控并懒加载（无 GPU 工作视口不分配粒子池，空闲期保留池且不录制 Pass；4 条单帧排序与绘制列表 `NIAGARA_ALIVE_ALPHA` / `NIAGARA_ALIVE_ALPHA_UNSORTED` / `NIAGARA_ALPHA_BUCKETS` / `NIAGARA_ALIVE_ADD` 经 `TransientBufferPool` 别名复用）。在 `AsyncCompute` 上以 **64 B 粒子（4.0 MiB）+ 1,024 槽持久发射器表（256 KiB）+ Ping-Pong 存活列表间接模拟派发（`cs_finalize_sim_args` + `DispatchSize::Indirect`）** 驱动 65,536 粒子模拟（支持 `VFX_FLAG_NEW_SPAWN` 首帧隔离、LWC 零移位快路径、`SimSpace::Local` 局部追踪、`SimTarget::Stateless` 解析积分、24-hash 解析导数无散 3D Curl Noise、波前聚合原子、涡旋、吸引子与解析地面反弹），对 `AlphaBlend` 烟雾执行 **O(N) 256 桶对数距离深度计数排序**（1 屏障子群 `NiagaraAlphaPrefix` + 间接派发 `NiagaraAlphaScatter`），最后以 `ColorWriteMask::RGB`（保护 `HdrColor.a` 天空/几何标记）与独立烟雾丝带管线 `niagara_ribbon_alpha` 通过 `VkDrawIndirectCommand` 硬件光栅化 7 类程序化 SDF 精灵（在读取 `vis64` 软粒子深度前剔除外部像素）与双边刀光/闪电/烟雾丝带。

### 计算方法与适用条件

#### 截断 GGX 相位空间 ReSTIR 与混合反射策略（`shaders/effects/restir_reflections.slang`、`shaders/effects/reflections_rt_trace.slang`）
- **相位空间重采样**　采样与时空水塘重采样（2 Sobol 候选 + 时间/空间 `ReuseBudget {2, 1}`）定义在截断 GGX 径向斜率 CDF 的二维相位空间 $\mathbf{u} \in [0, 1)^2$ 上：
  $$\text{cdf} = 0.75\,u_y, \qquad r_{\text{slope}} = \frac{\text{cdf}}{1 - \text{cdf}}$$
  胜出相位 $\mathbf{u}^*$ 映射回当前接收像素的局部切线镜面标架再评估 BRDF 权重；`ReflectionComposite` 仅替换被遮挡的天空高光差量 $\mathbf{c} \leftarrow \mathbf{c} + w_{\text{conf}}(\mathbf{L}_{\text{hit}} - \mathbf{L}_{\text{sky\_spec}})$。
- **分类与屏幕优先查询**　[reflections.rs](../../crates/render-effects/src/reflections.rs) 的分类与追踪共用 `Push::surface` 并经 `loadReflSurface` 计算能量（`luts` 低 16 位为 BRDF 槽，高 16 位分类留零、追踪写入预滤波天空槽）。[reflections_rt_trace.slang](../../shaders/effects/reflections_rt_trace.slang) 在默认与 `--rays mega` 下先用 `evalSsrHit` 查询当前帧可见深度并按深度/朝向/粗糙度/距离评估置信度；达到 `0.94` 直接复用屏幕光照，其余发起硬件查询（命中投影通过校验则复用屏幕光照，否则进入独立命中着色）；严格 `--rays hardware` 跳过屏幕预查。
- **粗糙反射预算与天空高光替换**　`shaders/core/bsdf.slang` 的 `traceWeight` 按感知粗糙度 $r$ 与 GGX 宽度 $\alpha = r^2$ 计算各波瓣权重：
  $$w(r) = 1 - \operatorname{smoothstep}(0.18^2,\,0.38^2,\,\alpha)$$
  $r \le 0.18$ 保留全部追踪权重，$r \ge 0.38$（`TRACE_ROUGHNESS_LIMIT`）回退预滤波天空；双层材质以底层与清漆最小粗糙度决定是否追踪并分别计算贡献，命中与天空响应应用同一权重后取差值避免重复叠加（世界缓存使用同一权重分配方向采样概率，能量门槛 `0.001`）。

#### 电介质 Fresnel 透射与 Beer-Lambert 吸收（`shaders/effects/transmission.slang`、`shaders/core/dielectric.slang`）
由 Snell 定律计算折射角余弦 $\cos\theta_t = \sqrt{1 - \eta^2(1 - \cos^2\theta_i)}$（根号内 $< 0$ 触发全内反射 TIR），非偏振精确 Fresnel 透射率与介质内光程 $d$ 的 Beer-Lambert 衰减为：
$$T = 1 - \frac{1}{2}(r_s^2 + r_p^2), \qquad \mathbf{A}(d) = \exp\!\big(-\min(80.0,\ \boldsymbol{\sigma}_a\,d)\big)$$
薄介质（`thin == true`）不追踪内部体积网格，改用平行平板厚度横向偏移 `slabOffset` 直接采样后方场景。

#### 解析导数无散 3D Curl Noise 粒子湍流（`shaders/core/noise.slang`、`shaders/effects/niagara_sim.slang`）
对三维值噪声标量势向量场 $\boldsymbol{\Psi}(\mathbf{x}) = (\psi_1, \psi_2, \psi_3)$ 在单次 8 角点格栅内直接解析求偏导（24 次哈希，无需多点中心有限差分）计算旋度 $\nabla \times \boldsymbol{\Psi}$：
$$\mathbf{v}_{\text{curl}} = \left(\frac{\partial \psi_3}{\partial y} - \frac{\partial \psi_2}{\partial z},\ \frac{\partial \psi_1}{\partial z} - \frac{\partial \psi_3}{\partial x},\ \frac{\partial \psi_2}{\partial x} - \frac{\partial \psi_1}{\partial y}\right)$$
所得速度场恒满足 $\nabla \cdot \mathbf{v}_{\text{curl}} = 0$，保证不可压缩涡旋运动且不聚团塌缩。

## 修改与扩展

排查新材质时分别跟踪像素分类、追踪命中、颜色获取、BRDF 与历史过滤。改着色器参数必须同时检查 Rust 绑定顺序、图访问和所有特化变体，覆盖纯屏幕空间与硬件路径。

### 源码与跨阶段契约

```text
crates/render-effects/
├── build.rs            # 33 个 Slang 目标（29 Compute 含硬件光追特化变体与 Alpha 深度排序 + 4 个 Niagara 光栅目标）
└── src/
    ├── lib.rs          # Atmosphere 天穹/积云/空中透视合成与表面波动矩写入
    ├── reflections.rs  # ReflectionClassify -> Hybrid/ReSTIR Trace -> Shade -> ReflectionComposite
    ├── transmission.rs # 透明像素波前分类与 Snell + Beer-Lambert 原地透射折射
    ├── particles.rs    # AsyncCompute 无状态环境发光粒子散射与能量网格合成
    ├── niagara/
    │   ├── mod.rs          # NiagaraStage 门控与调度
    │   ├── state.rs        # 按视口分配的粒子池、Push ABI、NiagaraFrameInfo
    │   ├── upload.rs       # 双槽上传、丝带分组与相机历史
    │   ├── upload/tests.rs # 首帧清池、切镜、双精度位移与丝带分组回归
    │   ├── simulate.rs     # 异步计算模拟与 256 桶深度排序
    │   └── render.rs       # 间接硬件光栅化
    ├── pipelines.rs    # SkyEffects / Reflections / Transmission / Particles / Niagara 五组惰性管线束
    └── schedule.rs     # add_reflection_trace / add_surface_composition / add_atmosphere / add_particle_systems
```

- **Push Constants**　`particles::Push` (48 B)、`EffectsPush` (56 B)、`NiagaraRenderPush` (56 B)、`transmission::Push` (80 B)、`NiagaraSimPush` (120 B)、`reflections::Push` (128 B)。[niagara/state.rs](../../crates/render-effects/src/niagara/state.rs) 引入 `vfx_struct_checks.rs` 与 `vfx_structs.slang` 核对 4 种共享 VFX 记录布局（字节定义见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。

#### RDG 访问、逻辑产品与视口生命周期

各阶段通过 `BlackboardSlot` 发布中间结果并受 `RenderSystemGraph` 写审计；屏幕空间透射通过 `ReflectionScratchSlot` 交换输入与输出，硬件追踪路径原地写入。所有使用 `GpuCamera` 的阶段显式声明实际缓冲读取：

| 阶段 | 帧常量及访问方式 |
| --- | --- |
| 反射/透射分类、屏幕空间反射/透射、硬件反射追踪 | `ComputeStorageRead` 读取 `camera_buf`；屏幕空间分支采样预滤波天空，不读天空球谐与云密度 |
| `HybridReflectionsShade`、`HybridTransmission` | 读取相机、由 `weather(cam)` 间接读取的 `atmosphere_buf` 与天空球谐；启用云场时读取云密度 |
| `AtmosphereComposite` | 读取相机、大气与风格化参数 |
| `WorldScatter`、`ParticleSplat`、`ParticleComposite` | 通过 `View` 以 `ComputeStorageRead` 读取相机（`ParticleClear` 仅清空能量） |
| `NiagaraRenderHDR` | `GraphicsStorageRead` 读取相机（`ReflectionComposite` 无需相机或大气常量） |

| 逻辑产品 | 发布者 | 消费方式 |
| --- | --- | --- |
| `ReflectionWork` | `ReflectionClassify` | 混合反射有可用 TLAS 时，追踪阶段必须取得信号、工作队列与命中队列 |
| `TransmissionWork` | `TransmissionClassify` | 混合透射有可用 TLAS 时，追踪阶段必须取得透明像素队列 |
| `PcgPoints` | `WorldScatter` | `ParticleSplat` 可选读取，关闭 PCG 时沿用相机附近单发射点 |
| `ParticleEnergy` | `ParticleClear` | `ParticleSplat` 原子累加，`ParticleComposite` 读取合成 |
| `NiagaraVfx` | `NiagaraVfxSim` | `NiagaraVfxRender` 读取丝带分段、透明及加法精灵索引 |

- **HDR Alpha 协作**　物理天空在星点与日月盘写入 `HdrColor.a = 0.25`、普通天空写入 `0`；环境粒子合成将有贡献天空像素的 Alpha 提升至 `>= 0.25`；Niagara 仅混合 RGB 保留上述标记（原生 TAA 消费规则见 [render-post.md](render-post.md)）。
- **Niagara 生命周期与上传**　管线按设备共享，粒子池与上一帧相机位置保存在 `RenderViewport.features`，上传槽跟随 `RenderContext::frame_slot()`，存活列表仅在有 GPU 工作的帧翻转。首次使用、`reset_pool` 或镜头历史失效触发一次清池；上传成功后先保存新相机位置，未重置时以双精度计算 `prev - curr` 再压缩为 `vec3` 位移。丝带按加法/烟雾分组并保持组内顺序，已有序帧直传映射缓冲、交错时复用排序暂存区；帧包编译器限制发射器、生成批次及丝带数量，上传失败经 RHI 返回错误。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

固定相机，将同一物体置于屏幕内、局部遮挡与屏幕外。分别观察命中位置、取色和最终亮度。结合 `--rays screen`、`--ray-backend khr-tlas` 与 `--ray-backend khr` 验证回退。

### 关联文档

- VFX GPU 记录与 ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)、[engine-vfx.md](engine-vfx.md)
- 反射时间滤波器：[render-denoise.md](render-denoise.md)
- 下游图像重构与色调映射：[render-post.md](render-post.md)
