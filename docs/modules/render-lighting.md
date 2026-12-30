# `render-lighting` — 物理大气、GTAO、MegaLights、24 级联 WorldCache 与 Gi12 全局光照

- **所属层级**：Layer 3 — 去中心化渲染特性层（Sky Atmosphere, HZB GTAO, MegaLights, 24-Cascade Spatial-Hash WorldCache & Gi12 Screen Probes）
- **Crate 路径**：`crates/render-lighting`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**生产与测试均实现 100% 零 `engine-rhi-vulkan` / `ash` 依赖**（原 `light_grid` GPU 真机校验测试已迁入 `crates/engine-gpu-tests/tests/light_grid.rs`）。

---

## 1. 模块职责与系统定位

`render-lighting` 编译 **98 个 Compute 目标**，通过 `FIXED_OPAQUE_SURFACES` 与 `NO_INTERPRETED_MATERIALS` 宏按场景材质需求选择零 VM 栈开销的特化变体。高层系统分为以下三组。

1. **全异步环境与空间光源结构（`add_environment_systems`，全部运行于 `AsyncCompute`）**：
   - Bruneton / Hillaire 2020 物理天空 4 张 LUT + L2 球谐辐照度 + 4 段分帧八面体 GGX 预滤波环境图（太阳/大气未变时整组脏跳过）；
   - 半分辨率 HZB 视界积分环境光遮蔽（GTAO + Bent Normal + 精确 Vulkan Y-flip 与纹素中心对齐 + HZB mip 0/1 宽步深度读取 + `3×3` 深度与法线双边滤波）；
   - 两级对数深度 Froxel 局部光源网格（`LightGrid`，含聚光锥/单面区域光剔除、空父格早退、Wave32 归约与零局部光 `[1,1,1]` 快路径）与世界空间发光/遮挡网格（`WorldLightGridReset` 仅在列表变脏时清全表否则只清 663 KiB 活跃前缀；`WorldOccluders` 的 `OccluderScanY/Z` 采用 X 方向内存合并的 32 线程列扫描与零值跳过）。
2. **MegaLights 随机多光源直接照明（`add_direct_systems`）**：
   - **灯带（`TubeArea`）逐采样点 BRDF 积分（[tube_light.slang](../../shaders/lighting/direct/tube_light.slang)）**：彻底移除 `direct_brdf.slang` 中按反射方向找单点高光的 Karis `ClosestPointLineToRay` 近似与“漫反射/高光共用同一标量可见度”的耦合。改为在裁剪至接收面地平线（`dot(N, q(s)) >= -r`）的脊线区间 $[s_{\min}, s_{\max}]$ 上，以无三角函数的双分支 Student-t $(1 + x^2)^{-3/2}$ 混合分布（50% 以垂直投影 $s_\perp$ 为中心的漫反射分支 + 50% 以反射射线最近点 $s_R$ 和局部半程导数 $\|d\mathbf{H}/ds\|$ 标定的高光分支）逐点采样并计算各自前柱面阴影终点与逐采样点 BRDF（漫反射与镜面高光均在采样方向 $\mathbf{L}_j$ 上按 $1/(L\cdot p(s_j)\cdot\max(\ell_j^2, r^2))$ 权重积分，横截面仅保留局部管径 $r$）。无投影灯带在 `Clustered` 采用 8 点确定性积分、在 `MegaLights` 提案与着色采用 4 点确定性积分。
   - **MegaLights 与 Clustered 双路径统一**：`LightPacket` 在保持 40 B 步长（`STRIDE_LIGHT_PACKET = 40`）不变的前提下，复用 `ids` 每条 16-bit 通道的 14..15 位打包 8-bit 接收面粗糙度与地平线裁剪标志，使 `cs_visibility` 与 `cs_main` 无需额外读取 GBuffer 即可按同一分布复现每个投影灯带槽位的精确样点与混合 PDF（投影灯带置 `LIGHT_INDEPENDENT` 保持分层抽样不合并）。[逐灯参考路径](../../shaders/lighting/direct/mega_lights.slang)在 `Clustered` 开启直接光滤波时，对长度超过 8 倍直径的投影灯带取 8 个确定性分层样点（4 高光 + 4 漫反射）逐点测阴影并积分 BRDF，不进入随机光照历史；其他短灯带取 4 样点，关闭直接光滤波时取 1 个随机样点。
   - 在 `AsyncCompute` 上结合历史可见性引导与预曝光 BRDF 重要性构建 4 层分层 CDF（`StratifiedCdf4`，修复 LTC CCW 绕序、`DiskArea` 面积常数、去除 Karis 双重能量归一化与镜面感知 `lightInRange`），将非投影灯投票在 `cs_generate` 中直接发布、仅将需要追踪的阴影射线压入 1-线程-1-射线紧致队列，由 `MegaLightsVisibility`（含 `fixed_rt`/`no_vm_rt`/`rt`/`screen_rt` 四变体与子群同瓦片去重 `publishGuide`）发射屏幕 Hi-Z + 硬件 `RayQuery` 阴影光线并与主阴影并发执行；经 `AsyncCompute` `FilterLightVisibility` 解调 YCoCg 时间滤波与带法线一致性门控（`< 0.75`）及 `sDisk8` 查表早退的视空间圆盘空间滤波支持数百盏动态投影面光源；当场景局部光数为零时，提案/时域/空域/可见性滤波均走 `[1,1,1]` 哨兵快路径并跳过 `STOCHASTIC_DIRECT` 分配。
3. **三层协同全局光照架构（`add_indirect_systems`）**：
   - **世界层 `WorldCache`**：24 级联（$0.128\text{ m} \sim 1073\text{ km}$）毫米级整数锚点 XXHash32 空间哈希辐射缓存（含平面扇区 `worldTag` 防穿墙漏光、过渡带一致 `s -> worldParent` 查询、屏外 `WC_TERMINAL` 终态着色与尾部逆序碎片整理，去除无效 `WorldSum.outgoing.w` 全局原子，`!ray` 路径的 `LightingCache::Direct` 运行于 `AsyncCompute`）；
   - **远场方向层 `ProbeUpdate`**：泛型三段式波前追踪（`Trace -> DecodeHits -> ShadeHits`，其中 `RadianceTrace` 拆入独立 `AsyncCompute` 节点与直接光并发执行，含单面背面剔除、`65535u` 溢出守卫与 `limitRadiance(sky)`）同时驱动 32×32 八面体自适应方向性 `RadianceCache`（`sRankHist[33]` LDS 直方图 + 波前聚合 `cs_mark`/`cs_scatter` + 4 子瓦片中心 `cs_tiles`、`ProbeUpdate::Filter` 运行于 `AsyncCompute`）与带 Chebyshev 矩和视无关重定位的 `IrradianceVolume`（`fieldVisibility` 零 `0.05` 漏光下限、64 线程 `radiance_filter`、`AsyncCompute` `IrradianceIntegrate`/`IrradianceOcclusion` 与 WorldCache 救援扣减重复天空 SH）；
   - **近场屏幕层 `Gi12`** 用 $16\times 16$ 均匀屏幕探针和半数额外自适应探针覆盖几何突变。每个探针保持 64 条射线的总预算，按 PDF 将方向一拆四。硬件追踪阶段拆为 32 方向桶相干排序（`GiBinCount -> GiBinScatter`）+ 纯射线追踪（`Gi12TraceProbes` / `Gi12EvalFar` / `Gi12TraceResume`）+ 命中解码（`Gi12DecodeHits` / `GiBounceDecodeHits`）+ 命中着色（`Gi12ShadeHits` / `GiBounceShadeHits`）四段式波前流水线；`AsyncCompute` 执行 `Gi12::{Scatter, Filter1..3}`，`cs_scatter` 先钳制再乘倍率。硬件二次弹射通过 `GiPush.sky` 采样 `SkyPrefilter`，跳过零值续写。过滤与积分共享 `filterProbeBin`，以波内矩规约和寄存器内 L2 SH 卷积重建间接光，接收面保留电介质 Fresnel 权重 `(1 - F)`。

- **跨特性零耦合激活**：全部照明生产系统（`LightGrid`、`WorldLightGrid`、`WorldOccluders`、`LightingCache`、`ProbeUpdate`、`Direct`、`Gi12`）均统一通过 `env.has_demand::<engine_render_core::demand::*>()` 响应开放式栈内联 `DemandSet` 需求，零封闭照明枚举依赖。

---

## 2. 真实源码目录结构

```text
crates/render-lighting/
├── build.rs                # 98 个 Slang Compute 目标，以 ShaderTarget::define 注入特化与变体宏
└── src/
    ├── lib.rs              # 天空大气 LUT (SkyLutDirtyKey 脏跳过) 与半分辨率 HZB GTAO 系统
    ├── pipelines.rs        # SkyGtao / Direct / WorldCache / Gi12 / Radiance / IrradianceField 六组按需创建的管线
    ├── light_grid.rs       # 两级对数 Froxel 视锥光源裁剪 (400B LDS 双索引位弹出)
    ├── world_grid.rs       # WorldLightGrid 与 WorldOccluders 世界空间体素光源/遮挡索引（全部经 assert_push_abi! 校验）
    ├── direct.rs           # MegaLights 提案、可见性追踪与主直接光
    │   └── filter.rs       # 直接光时域和空域重构 (72 B FilterPush)
    ├── cache.rs            # 24 级联空间哈希 WorldCache (探测、尾部紧缩、多弹射追踪与父级联冷启动回填)
    ├── radiance.rs         # 泛型 ProbeUpdate<IRRADIANCE> 16 桶年龄直方图预算器与异步调度/滤波
    │   └── trace.rs        # 三段式波前探针追踪 (Trace -> DecodeHits -> ShadeHits)
    ├── irradiance.rs       # 带探针重定位与 Chebyshev 方差遮挡矩的世界辐照度体积封装（IrradianceSamples 单帧瞬态池化）
    ├── gi.rs               # Gi12 均匀+自适应屏幕探针、恒定 64 射线重分配与管线编排
    │   └── resolve.rs & wavefront.rs # 方向散射/三遍滤波/解析与 32 桶相干排序三段式波前追踪
    ├── tests.rs            # SkyLutDirtyKey 和云场覆盖率的实际上传参数回归
    └── schedule.rs         # add_environment_systems / add_direct_systems 环境与直接光图编排
        └── indirect.rs     # add_indirect_systems 间接光图编排 (WorldCache / ProbeVolume / Gi12 / IrradianceField)
```

---

## 3. 核心算法与数学公式

### 3.0 图资源与历史有效性

- 在 `SkyLut` 中，晴天空视、球谐与预滤波的缓存键包含地面海拔、夜间地平线辉光强度和三通道颜色。云场按上传的实际覆盖率复用。`Overcast` 取 1.0，因此从覆盖率 0.65 的 `Scene` 切换到阴天时会重建云场。管线取得成功并记录节点后才登记缓存状态。`src/tests.rs` 通过实际 `atmosphere_frame` 上传参数校验该转换。
- 本包的跨阶段临时工作集通过 `BlackboardSlot` 发布。直接光提案与随机样本、世界缓存分配、Gi12 资源与 BRDF、两类探针卷、辐照度图集和插值样本均复用原有逻辑产品进行写入审计。两种探针卷按常量泛型分配独立槽。
- 光源网格父层和子层分别声明相机及主光缓冲读取。天空与命中光照单独追踪所需大气参数。世界缓存直射和 Gi12 硬件命中着色声明经相机间接读取的 `SkySH`，由 RDG 推导跨队列可见性。
- [SkyState::bind_frame](../../crates/engine-render-core/src/signals.rs) 在每帧首次绑定天空资源时登记球谐缓冲并命名为 `sky_sh_buf`。`SkyResources.sky_sh_id: RdgBufferId` 供当帧所有写入与读取节点共用，`sky_sh_bda` 供着色器按地址读取。资源图中的缓冲 ID 只在所属帧有效。
- [Gi12Resolve](../../shaders/lighting/gi/gi_resolve.slang) 在探针缺失时尝试用 `WorldCache` 的近期样本补光。[queryWorldSurface](../../shaders/lighting/world_cache/world_cache_trace.slang) 仅在硬件射线确认未命中时写入天空。表面 TLAS 有效时，解析阶段读取 `sky_sh_buf` 并扣除已经计入环境光的天空项。纯屏幕射线未命中返回零，此时直接使用缓存辐射度。屏幕优先且接受硬件续查的 `Mega` 仍按硬件路径处理。`IrradianceResolve` 只支持硬件表面查询，有世界缓存时也扣除天空项。
- 在 [缓存切换测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/indirect.rs) 中，保持 `RadianceMode::World`，按 `Mega → Screen → Mega` 切换。每次切换由 `worldStamp` 的硬件标志区分缓存代次，`ViewHistory` 依据表面查询能力变化停止复用旧的像素与方向历史。测试检查 `TraceWorldCache`、`GiTraceBounces` 和 `Gi12Resolve` 的天空资源读取，以及切换首帧和下一帧的 `GiPixels`、`GiAtlas` 读取。

#### 逻辑光照产品与实际 GPU 读取

`DiffuseExitance` 是用于间接光的漫反射出射信号。`RawDirect` 是直接光图像，含义不同。高层系统在 [schedule.rs](../../crates/render-lighting/src/schedule.rs) 与 [schedule/indirect.rs](../../crates/render-lighting/src/schedule/indirect.rs) 声明所需的逻辑产品，RDG 在实际访问它的 GPU 节点登记读写。

| 消费者 | 使用 `DiffuseExitance` 的节点 | 约束 |
| --- | --- | --- |
| 世界缓存 | `TraceWorldCache` | 使用表面出射光，不采样 `RawDirect`。 |
| 方向辐射缓存、辐照度场 | `RadianceDecodeHits`、`IrradianceDecodeHits` | [radiance/trace.rs](../../crates/render-lighting/src/radiance/trace.rs) 将高层追踪节点拆成 `Trace`、`DecodeHits` 和 `ShadeHits`。首段只查找命中，解码时才查表面光照。 |
| 屏幕探针与二次弹射 | `Gi12DecodeHits`、`GiBounceDecodeHits`（及纯屏幕 `Gi12TraceProbes` / `GiTraceBounces`） | 硬件波前路径将命中解码拆至独立 Pass 再查询出射光缓冲，与方向探针区分。 |

世界缓存、Gi12 和方向探针共用 [engine-render-core 的 dispatch.rs](../../crates/engine-render-core/src/dispatch.rs)。`dispatch_groups` 接收工作组数量，`dispatch_64` 接收任务数量。相应的 [Slang 队列辅助函数](../../shaders/sampling/dispatch_queue.slang) 按 `DISPATCH_ROW_GROUPS = 65535` 还原线性下标。

### 3.1 Hillaire 物理大气无穷散射闭合与 Jimenez 余弦加权 GTAO
- **多重散射各向同性闭合与云影蚀（`shaders/lighting/sky_atmosphere.slang`）**：在 $R_b = 6360\text{ km}, R_t = 6460\text{ km}$ 球壳大气内沿 16 个球面 Fibonacci 方向积分二次内散射 $L_2$ 与散射转移因子 $f_{\text{ms}}$（已消除冗余 `1/(4π)` 衰减并补齐云层地球本影遮挡），按几何级数求和闭合高阶散射：
  $$\Psi_{\text{ms}} = \frac{L_2}{\max(1 - 0.92\,f_{\text{ms}},\ 0.08)}$$
- **GTAO 解析视界余弦积分（`shaders/lighting/gtao_pass.slang`）**：每像素 2 条 IGN 旋转切片 $\times$ 两侧 3 步二次步进（Vulkan Y-flip `dir_v` 符号对齐、纹素中心吸附、宽步读取 HZB mip 0/1 深度缓存与薄壁厚度衰减），对法线投影倾角 $n$ 与左右最大仰角 $(h_1, h_2)$ 求精确解析积分，并由 `3×3` 深度与法线双边滤波器降噪。天空直接返回中性遮蔽。有效中心以权重 1/4 初始化，余下 8 个邻点直接采样，无工作组共享内存或同步屏障。
  $$\text{AO}_{\text{slice}} = \frac{1}{4}\Big(-\cos(2h_1 - n) + \cos n + 2h_1\sin n - \cos(2h_2 - n) + \cos n + 2h_2\sin n\Big)$$

### 3.2 24 级联空间哈希 `WorldCache`（`shaders/lighting/world_cache/world_cache*.slang`）
- 基础体素宽 $w_0 = 0.128\text{ m}$，级联层宽 $w_l = 0.128 \cdot 2^l$（$l \in [0, 23]$）：
  $$l = \operatorname{clamp}\!\left(\left\lfloor \frac{1}{2}\log_2\!\left(\frac{\|\mathbf{p}\|^2}{2.56^2}\right) \right\rfloor,\ 0,\ 23\right)$$
- 采用毫米级整数锚点哈希与 4 步线性探测 XXHash32 目录表；哈希键内编码法线量化方向与局部平面有向偏移扇区版本号 `worldTag`，从键空间隔离薄墙正反两面，消除空间哈希穿墙漏光；新分配格优先继承上一级粗父级联辐照度实现零黑斑冷启动。

### 3.3 视差重投影方向缓存与 `Gi12` 恒定 64 射线 PDF 分裂（`shaders/lighting/radiance/radiance_cache.slang`, `shaders/lighting/gi/gi_*.slang`）
- **方向探针视差重投影与能量守恒**：复用相邻探针命中点重投影至当前着色方向时直接对 `bounce + sky` 做角重采样（已移除失真的立体角雅可比 `t^2/(Rh)` 缩放避免近场过曝或衰减），并经 64 线程空间滤波与 `rcBlocked` 局部遮挡门控保持漏光隔离。
- **`Gi12` 恒定工作量重要性分裂与二次天空弹射（`GiScheduleRays` / `GiTraceBounces`）**：融合归一化时间亮度先验、`farGuide`（对未观测方向回退至探针均值）与接收面 L2 余弦瓣密度后，选出 PDF 最高的 **16 个立体角格点各 1 拆 4**（产生 64 条精细子射线，`cs_scatter` 先钳制权重再乘分裂系数保证精确 4× 上限），同时**停用 PDF 最低的 48 个格点**，使每个 $8\times 8$ 探针在零可变长度发散的前提下严格保持 $64 - 16 - 48 + 16\times 4 = \mathbf{64}$ 条射线；首跳命中后按俄罗斯轮盘赌 $p_{\text{rr}} = \operatorname{clamp}(\max_{\text{rgb}}(\rho_d), 0, 0.75)$ 追踪余弦加权二次漫反射弹射，未命中几何时经 `GiPush.sky` 采样 `SkyPrefilter` 闭合二次天空漫反射。

---

## 4. 相关文档

- 漫反射 GI À-Trous 降噪与合成：[render-denoise.md](render-denoise.md)
- 混合光线追踪反射、透射与积云合成：[render-effects.md](render-effects.md)
