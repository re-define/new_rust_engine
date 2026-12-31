# `render-effects` — 反射、透射、大气与粒子合成

- **所属层级**　Layer 3
- **Crate 路径**　[`crates/render-effects`](../../crates/render-effects/Cargo.toml)
- **实现入口**　[schedule.rs](../../crates/render-effects/src/schedule.rs) · [reflections.rs](../../crates/render-effects/src/reflections.rs) · [transmission.rs](../../crates/render-effects/src/transmission.rs) · [particles.rs](../../crates/render-effects/src/particles.rs)

## 职责与边界

效果包在主表面光照之上处理反射、透射、体积与粒子。加速结构、虚拟资源驻留和跨帧缓存由渲染内核管理，表面属性和场景光照从图资源读取。

## 数据流与生命周期

[运行时注册](../../crates/engine-runtime/src/render_systems.rs)先提交反射追踪，再由 [render-denoise](render-denoise.md) 按需过滤，随后依次合成反射、透射和大气。[RenderConfig::ray_demand](../../crates/engine-render-api/src/config.rs) 根据渲染配置和设备能力确定硬件光线查询需求。窗口与无头共用这些入口。

| 选择 | 反射 | 透射 |
| --- | --- | --- |
| `SurfaceMode::Off` | 跳过反射分类、追踪和合成，保留上游天空高光 | 跳过透射。场景没有透射材质时也会跳过 |
| `SurfaceMode::Screen` 或没有可用的表面 TLAS | 全屏追踪可见深度，屏外物体无法命中 | 读已合成光照，写到另一张图，再交换 `ReflectionScratchSlot` |
| `Hybrid` 且有表面 TLAS | 异步分类，追踪后只为无法复用屏幕光照的硬件命中追加着色 | 异步分类，只更新透明像素。读取其他像素时必须确认其为不透明背景 |

`--rays auto` 在设备缺少光线查询时允许屏幕回退。`--rays mega` 和 `--rays hardware` 在请求硬件表面查询且设备不支持时返回错误。显式关闭某个效果的硬件查询后，它不会借用其他效果建立的 TLAS。

### 协作模块与运行条件

`render-effects`（共 **33 个着色器目标**　29 Compute + 4 Raster，含反射追踪/着色与透射的 `FIXED_OPAQUE_SURFACES` / `NO_INTERPRETED_MATERIALS` 特化变体，复用 `shaders/effects/reflections_common.slang` 的 SSR 二次步进追踪器与 `shaders/core/noise.slang` 噪声函数）负责主表面光照解析后的高阶光学层、大气体积合成与粒子特效：

1. **反射**　`ReflectionClassify` 通过 `loadReflSurface` 筛选接收面，无需等待直接光。追踪阶段按需读取方向缓存，离屏命中着色可查世界缓存。启用 `reflection_resampling` 时只为有效粗糙度 `s.width > 0.20` 的表面执行 ReSTIR。合成阶段对 `data.y == 0` 的像素跳过读写，保留上游光照。
2. **透射**　`TransmissionClassify` 通过 `clearMedium` 筛选透明像素。硬件路径用 `pc.lighting = u32::MAX` 选择原地读取和写回，最多穿透 3 层介质，每个闭合介质最多经历 2 次全内反射。若无法确认入射界面，先按材质厚度近似光程，再按 `CAMERA_FLAG_HARDWARE_TRACE` 选择预滤波天空或屏幕背景查询。
3. **物理空中透视与吉卜力风格多瓣积云天穹（`add_atmosphere`）**　融合三线性 `AerialPerspective` 3D LUT、连续海拔指数地平线薄雾、反走样星空以及基于无缝柱面 `fbm3(cos, sin, y)` 噪声的 7 塔 28 瓣花椰菜体积积云 SDF 三色阶着色（单 `sqrt` 最小平方距离、无三角函数方位角折返与两级解析 `fbm3` 上界早退；前景像素延后读取 `GpuStylizedParams`；风格化天空权重 `>= 0.999` 时跳过物理天空采样）。
4. **无状态 PCG 环境粒子与 Niagara GPU 特效管线（`add_particle_systems`）**
   - 无状态环境粒子在 `AsyncCompute` 上求值相机跟随 $13^3$ 格点的萤火虫/飞雪轨迹（单次 `view_proj` 变换 + 平滑亚像素圆形窗口）并以定点原子累加实现顺序无关发光混合；
   - `NiagaraStage` 由 `VfxFramePacket::has_gpu_work()` 门控并懒加载（无 GPU 工作视口不分配粒子池，空闲期保留池且不录制 Pass；4 条单帧排序与绘制列表 `NIAGARA_ALIVE_ALPHA` / `NIAGARA_ALIVE_ALPHA_UNSORTED` / `NIAGARA_ALPHA_BUCKETS` / `NIAGARA_ALIVE_ADD` 经 `TransientBufferPool` 别名复用）。在 `AsyncCompute` 上以 **64 B 粒子（4.0 MiB）+ 1,024 槽持久发射器表（256 KiB）+ Ping-Pong 存活列表间接模拟派发（`cs_finalize_sim_args` + `DispatchSize::Indirect`）** 驱动 65,536 粒子模拟（支持 `VFX_FLAG_NEW_SPAWN` 首帧隔离、LWC 零移位快路径、`SimSpace::Local` 局部追踪、`SimTarget::Stateless` 解析积分、24-hash 解析导数无散 3D Curl Noise、波前聚合原子、涡旋、吸引子与解析地面反弹），对 `AlphaBlend` 烟雾执行 **O(N) 256 桶对数距离深度计数排序**（1 屏障子群 `NiagaraAlphaPrefix` + 间接派发 `NiagaraAlphaScatter`），最后以 `ColorWriteMask::RGB`（保护 `HdrColor.a` 天空/几何标记）与独立烟雾丝带管线 `niagara_ribbon_alpha` 通过 `VkDrawIndirectCommand` 硬件光栅化 7 类程序化 SDF 精灵（在读取 `vis64` 软粒子深度前剔除外部像素）与双边刀光/闪电/烟雾丝带。

### 计算方法与适用条件

#### 截断 GGX 相位空间 ReSTIR 与混合反射策略（`shaders/effects/restir_reflections.slang`、`shaders/effects/reflections_rt_trace.slang`）
- **相位空间重采样**　采样与时空水塘重采样（2 Sobol 候选 + 时间/空间 `ReuseBudget {2, 1}`）定义在截断 GGX 径向斜率 CDF 的二维相位空间 $\mathbf{u} \in [0, 1)^2$ 上：
  $$\text{cdf} = 0.75\,u_y, \qquad r_{\text{slope}} = \frac{\text{cdf}}{1 - \text{cdf}}$$
  胜出相位 $\mathbf{u}^*$ 映射回当前接收像素的局部切线镜面标架再评估 BRDF 权重；`ReflectionComposite` 仅替换被遮挡的天空高光差量 $\mathbf{c} \leftarrow \mathbf{c} + w_{\text{conf}}(\mathbf{L}_{\text{hit}} - \mathbf{L}_{\text{sky\_spec}})$。
- **分类与屏幕优先查询**　[reflections.rs](../../crates/render-effects/src/reflections.rs) 的分类和追踪共用 `Push::surface`。两者都将 BRDF 槽放在 `luts` 低 16 位，把清漆开关放在 `temporal` 的第 1 位。分类只在第 0 位补入重采样开关，追踪将预滤波天空槽写入 `luts` 高 16 位。[硬件追踪](../../shaders/effects/reflections_rt_trace.slang) 在默认与 `--rays mega` 下先用 `evalSsrGeometry` 查询可见深度，投影和朝向通过验证后才读取五点屏幕光照。置信度达到 `0.94` 时直接复用，其余发起硬件补查。`--rays hardware` 跳过预查，确认硬件命中后仍可在深度、朝向及材质一致时复用屏幕光照。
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

屏幕反射每批比较四个反向深度值，用掩码从近到远枚举由前转后的区间。批次之间保留前一个样本，尾批复用最后一个合法采样点，细化轮数、厚度、边缘规则与硬件补查条件保持不变。

## 修改与扩展

排查新材质时分别跟踪像素分类、追踪命中、颜色获取、BRDF 与历史过滤。改着色器参数必须同时检查 Rust 绑定顺序、图访问和所有特化变体，覆盖纯屏幕空间与硬件路径。

### 源码与跨阶段契约

```text
crates/render-effects/
├── build.rs            # 33 个 Slang 目标（29 Compute 含硬件光追特化变体与 Alpha 深度排序 + 4 个 Niagara 光栅目标）
└── src/
    ├── lib.rs          # 命中着色的共同依赖、天空与空中透视合成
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

各阶段通过 `BlackboardSlot` 发布中间结果并受 `RenderSystemGraph` 写审计。反射派发的设备地址写入 `Push`，`TraceInputs` 保存图资源 ID 和跨帧路径。改动着色器间接读取时同步核对实际录制的访问。

| 阶段 | 帧常量及访问方式 |
| --- | --- |
| 分类和屏幕路径 | 读取相机、`vis64`、表面键与材质表。屏幕路径采样预滤波天空。仅重采样反射额外读取运动与 `vis_frame_buf`，并原子写入重采样计数 |
| `HybridReflections` 与重采样变体 | `secondary_reads` 声明求交及覆盖测试的资源和几何页使用位图。方向缓存或重采样启用时写入反馈计数。此阶段不执行完整材质着色 |
| `HybridReflectionsShade`、`HybridTransmission` | `secondary_surface_reads` 追加 RVT 卷表、页表及物理图集读取。`declare_hit_lighting` 登记大气、天空球谐及 `feedback_buf` 原子读写。只在反射启用世界缓存并取得发布结果时添加缓存读取。启用云场时读取云密度 |
| `AtmosphereComposite` | 读取相机、大气、风格化参数和天空球谐，云场按需读取 |
| `WorldScatter`、`ParticleSplat`、`ParticleComposite` | 通过 `View` 以 `ComputeStorageRead` 读取相机（`ParticleClear` 仅清空能量） |
| `NiagaraRenderHDR` | `GraphicsStorageRead` 读取相机（`ReflectionComposite` 无需相机或大气常量） |

[离屏命中着色](../../shaders/raytracing/ray_surface.slang) 在 `evaluateSurface` 前清空局部副本的 `svt_feedback_bda`，仍可采样已驻留的虚拟纹理。普通反馈有独立地址。[localHitLighting](../../shaders/raytracing/hit_lighting.slang) 通过 `viewFeedback(cam)` 累加 `FB_HIT_*`，即使关闭世界缓存也要用 `ComputeAtomicOverlap` 让读回等待这些写入。

| 逻辑产品 | 发布者 | 消费方式 |
| --- | --- | --- |
| `ReflectionWork` | `ReflectionClassify` | 混合反射有可用 TLAS 时，异步分类只发布信号和像素队列。`ReflectionTrace` 在图形队列独立重置 `ReflectionHits`，每个像素最多写一条 64 B 命中记录，供随后的命中着色读取 |
| `TransmissionWork` | `TransmissionClassify` | 混合透射有可用 TLAS 时，追踪阶段必须取得透明像素队列 |
| `PcgPoints` | `WorldScatter` | `ParticleSplat` 可选读取，关闭 PCG 时沿用相机附近单发射点 |
| `ParticleEnergy` | `ParticleClear` | `ParticleSplat` 原子累加，`ParticleComposite` 读取合成 |
| `NiagaraVfx` | `NiagaraVfxSim` | `NiagaraVfxRender` 读取丝带分段、透明及加法精灵索引 |

- **HDR Alpha 协作**　物理天空在星点与日月盘写入 `HdrColor.a = 0.25`、普通天空写入 `0`；环境粒子合成将有贡献天空像素的 Alpha 提升至 `>= 0.25`；Niagara 仅混合 RGB 保留上述标记（原生 TAA 消费规则见 [render-post.md](render-post.md)）。
- **Niagara 生命周期与上传**　管线按设备共享，粒子池与上一帧相机位置保存在 `RenderViewport.features`，上传槽跟随 `RenderContext::frame_slot()`，存活列表仅在有 GPU 工作的帧翻转。首次使用、`reset_pool` 或镜头历史失效触发一次清池；上传成功后先保存新相机位置，未重置时以双精度计算 `prev - curr` 再压缩为 `vec3` 位移。丝带按加法/烟雾分组并保持组内顺序，已有序帧直传映射缓冲、交错时复用排序暂存区；帧包编译器限制发射器、生成批次及丝带数量，上传失败经 RHI 返回错误。
- **帧包边界**　[validate_packet](../../crates/render-effects/src/niagara/upload.rs) 在创建粒子池、分组丝带或推进历史前按 [VFX 容量](../../crates/engine-vfx/src/gpu_types.rs) 校验三类上传长度。`pad0[0].to_bits()` 与 `header[0]` 指向持久发射器表，可使用高于本帧更新数量的槽位。同帧描述符写入必须互斥，多个生成批次可以共用一个槽。`requested_particles` 仅统计裁剪前的 CPU 需求。渲染端按各批次实际提交的 `header[1]` 扣减粒子池剩余预算，防止并发写绕回同一环形槽。超额、重复更新和越界索引直接返回包含字段或批次号的错误。

## 验证与排障

在仓库根目录运行 `cargo test -p render-effects --lib --offline --locked`。CPU 回归编译一张只保留反馈读回的图，检查有无世界缓存的着色都先于读回，两个原子写之间没有额外依赖。Niagara 回归覆盖上传上限、持久槽冲突、跨批次粒子预算、相机历史和丝带分组。

真机运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。结合[帧图回归](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph.rs)、[离屏镜像](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reflections.rs)与[多层透射](../../crates/engine-gpu-tests/tests/gpu_suite/optics/materials.rs)检查硬件命中统计与屏幕回退。

固定相机，将同一物体置于屏幕内、局部遮挡与屏幕外。分别观察命中位置、取色和最终亮度。结合 `--rays screen`、`--ray-backend khr-tlas` 与 `--ray-backend khr` 验证回退。

### 关联文档

- VFX GPU 记录与 ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)、[engine-vfx.md](engine-vfx.md)
- 反射时间滤波器：[render-denoise.md](render-denoise.md)
- 下游图像重构与色调映射：[render-post.md](render-post.md)
