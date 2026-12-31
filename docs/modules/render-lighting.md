# `render-lighting` — 直接光、间接光与世界空间缓存

- **所属层级**　Layer 3
- **Crate 路径**　[`crates/render-lighting`](../../crates/render-lighting/Cargo.toml)
- **实现入口**　[schedule.rs](../../crates/render-lighting/src/schedule.rs) · [direct.rs](../../crates/render-lighting/src/direct.rs) · [gi.rs](../../crates/render-lighting/src/gi.rs) · [light_grid.rs](../../crates/render-lighting/src/light_grid.rs) · [world_grid.rs](../../crates/render-lighting/src/world_grid.rs)

## 职责与边界

光照阶段将材质表面、光源、可见性和环境数据合成为辐亮度。投影与反射各自维护查询与历史，最终色调映射交给后处理。

按 [`DemandSet` 契约](../contracts-and-interfaces.md)声明所需输入。关闭功能时同时核对上游资源与历史。

## 数据流与生命周期

先建立可见光源列表并选择直接光样本，再结合大气、遮蔽和间接照明。世界空间数据随视图更新，历史样本需通过空间与几何一致性检查才能复用。

### 协作模块与运行条件

[运行时](../../crates/engine-runtime/src/render_systems.rs)依次注册环境、直接光和间接光系统。[构建脚本](../../crates/render-lighting/build.rs)按入口和编译宏声明计算着色器目标。纯求交按遮罩材质能力选择管线，命中解码按完整材质能力选择管线。反射可独立请求方向缓存，两个探针卷按实际表面 TLAS 和需求分别启用。

1. **全异步环境与空间光源结构（`add_environment_systems`，全部运行于 `AsyncCompute`）**
   - Bruneton / Hillaire 2020 物理天空 4 张 LUT + L2 球谐辐照度 + 4 段分帧八面体 GGX 预滤波环境图（太阳/大气未变时整组脏跳过）；
   - 半分辨率 HZB 视界积分环境光遮蔽（GTAO + Bent Normal + Vulkan Y-flip 与纹素中心对齐 + HZB mip 0/1 宽步深度读取 + `3×3` 深度与法线双边滤波）；
   - `LightGrid` 用两级对数深度 Froxel 筛选局部光源。只有全局光时只写全局头。`WorldLightGridReset` 在有次级光源、初始化或刚清空列表时重置整张表。列表持续为空时只重置列表之后的三段修订号。`WorldOccluders` 对静态与动态遮挡分别累加修订。
2. **MegaLights 随机多光源直接照明（`add_direct_systems`）**
   - **灯带（`TubeArea`）逐采样点 BRDF 积分（[tube_light.slang](../../shaders/lighting/direct/tube_light.slang)）**　在裁剪至接收面地平线（`dot(N, q(s)) >= -r`）的脊线区间 $[s_{\min}, s_{\max}]$ 上，以无三角函数的双分支 Student-t $(1 + x^2)^{-3/2}$ 混合分布（50% 以垂直投影 $s_\perp$ 为中心的漫反射分支 + 50% 以反射射线最近点 $s_R$ 和局部半程导数 $\|d\mathbf{H}/ds\|$ 标定的高光分支）逐点采样，独立计算前柱面阴影终点并在采样方向 $\mathbf{L}_j$ 上按 $1/(L\cdot p(s_j)\cdot\max(\ell_j^2, r^2))$ 权重积分漫反射与镜面高光（横截面仅保留局部管径 $r$）。无投影灯带在 `Clustered` 采用 8 点确定性积分、在 `MegaLights` 提案与着色采用 4 点确定性积分。
   - **着色管线选择**　没有局部灯时只运行全局光。有局部灯时，`MegaLights` 的可见性队列每项独占 `(包号, 通道)`，只读同包共享头和自身的标量权重。GI12 没有表面查询 TLAS 时，着色与无光追的 `Clustered` 共用 `lighting_direct`，由整次派发一致的非零 `packets` 选择采样分支，以减少与异步探针投影并发时的等待。其余采样路径使用专用 `lighting_mega`。两者均消费同一批可见性结果。`Clustered` 需要逐灯光追时使用 `lighting_rt`。两种模式共用接收面、采样和 BRDF 数学。
   - **MegaLights 与 Clustered 双路径统一**　`LightPacket`（`STRIDE_LIGHT_PACKET = 40`）复用 `ids` 每条 16-bit 通道的 14..15 位打包 8-bit 接收面粗糙度与地平线裁剪标志，使 `cs_visibility` 与 `cs_main` 无需额外读取 GBuffer 即可复现每个投影灯带槽位的精确样点与混合 PDF（投影灯带置 `LIGHT_INDEPENDENT` 保持分层抽样不合并）。[逐灯参考路径](../../shaders/lighting/direct/mega_lights.slang) 在 `Clustered` 开启直接光滤波时，对长度超过 8 倍直径的投影灯带取 8 个确定性分层样点（4 高光 + 4 漫反射）逐点测阴影并积分 BRDF（不进入随机光照历史）；短灯带取 4 样点，关闭滤波时取 1 随机样点。
   - 在 `AsyncCompute` 上结合历史可见性引导、预曝光 BRDF 重要性、逆时针 LTC 与镜面感知 `lightInRange` 构建 4 层分层 CDF（`StratifiedCdf4`），非投影灯投票在 `cs_generate` 直接发布，仅将需追踪的阴影射线压入 1-线程-1-射线紧致队列，由 `MegaLightsVisibility`（`fixed_rt`/`no_vm_rt`/`rt`/`screen_rt` 四变体 + 子群同瓦片去重 `publishGuide`）发射屏幕 Hi-Z + 硬件 `RayQuery` 阴影光线并与主阴影并发执行；经 `AsyncCompute` `FilterLightVisibility` 解调 YCoCg 时间滤波与法线一致性门控（`< 0.75`）`sDisk8` 视空间圆盘空间滤波；零局部光时提案/时域/空域/可见性滤波均走 `[1,1,1]` 哨兵快路径并跳过 `STOCHASTIC_DIRECT` 分配。
3. **三层协同全局光照架构（`add_indirect_systems`）**
   - **世界层 `WorldCache`**　24 级联（$0.128\text{ m} \sim 1073\text{ km}$）毫米级整数锚点 XXHash32 空间哈希辐射缓存，含平面扇区 `worldTag` 防穿墙漏光、过渡带一致 `s -> worldParent` 查询、屏外 `WC_TERMINAL` 终态着色与尾部逆序碎片整理；`!ray` 路径的 `LightingCache::Direct` 运行于 `AsyncCompute`；
   - **远场方向层 `ProbeUpdate`**　泛型三段式波前追踪（`Trace -> DecodeHits -> ShadeHits`，其中 `RadianceTrace` 位于独立 `AsyncCompute` 节点与直接光并发，含单面背面剔除、`65535u` 溢出守卫与 `limitRadiance(sky)`）同时驱动 32×32 八面体自适应方向 `RadianceCache`（`sRankHist[33]` LDS 直方图 + 波前聚合 `cs_mark`/`cs_scatter` + 4 子瓦片中心 `cs_tiles`，`ProbeUpdate::Filter` 运行于 `AsyncCompute`）与带 Chebyshev 矩和视无关重定位的 `IrradianceVolume`（`fieldVisibility` 直接使用 Chebyshev 可见度无人工下限、64 线程 `radiance_filter`、`AsyncCompute` `IrradianceIntegrate`/`IrradianceOcclusion` 与 WorldCache 补洞扣减重复天空 SH）；
   - **探针容量**　冷启动与热更新共用按代价计算的[工作队列上界](../data-structures-and-abi.md#35-方向与辐照度探针队列)。方向卷与辐照度卷都校验实际射线数、冷启动超额条件和瓦片整除，原始网格与采样预算保持不变。异步求交只重置命中队列。`RadianceShadeJobs` 与 `IrradianceShadeJobs` 在图形队列解码前才重置，着色完成后允许复用这块内存。
   - **近场屏幕层 `Gi12`**　以 $16\times 16$ 均匀屏幕探针与半数额外自适应探针覆盖几何突变，每探针恒定 64 条射线并按 PDF 将方向 1 拆 4。默认 `Auto` 在有表面 TLAS 时与 `Hardware` 共用波前路径。`Mega` 先查屏幕再用硬件查询漏失，与纯屏幕模式均使用单核追踪。混合反射另有独立的屏幕预查策略。波前路径拆为 1024 桶空间+八面体方向相干计数排序（4×4 屏幕瓦片 × 64 八面体方向锥：`GiBinCount -> GiBinPrefix -> GiBinScatter`）+ 纯射线追踪（`Gi12TraceProbes` / `Gi12EvalFar` / `Gi12TraceResume` / `GiTraceBounces`）+ 命中解码（`Gi12DecodeHits` / `GiBounceDecodeHits`）+ 命中着色（`Gi12ShadeHits` / `GiBounceShadeHits`）；`AsyncCompute` 执行 `Gi12::{Scatter, Filter1..3}`，`cs_scatter` 先钳制再乘倍率。硬件二次弹射通过 `GiPush.sky` 采样 `SkyPrefilter` 并跳过零值续写；滤波与积分共享 `filterProbeBin`，以波内矩规约与寄存器内 L2 SH 卷积重建间接光，接收面保留电介质 Fresnel 权重 `(1 - F)`。

### 分辨率、灯光和缓存切换

[提案容量](../../crates/render-lighting/src/direct.rs)按实际上传的局部光和采样步长计算。每个阴影任务用低两位存样本槽，剩余 30 位存提案索引。申请缓冲前还要保证队列计数加 63 后能用 32 位整数求派发组数。

| 当帧路径 | 瞬态资源与失效规则 |
| --- | --- |
| 有局部光的 MegaLights | 每个采样格分配一个数据包和所选样本数对应的任务槽，每个 8×8 像素块有一条可见性投票记录 |
| 仅全局光的 MegaLights | 保留一个数据包、一条投票记录和 16 B 的间接派发头。提案立即返回，可见性派发组数为零。可见性历史与启用的颜色历史保持完整尺寸，分别清空头部与尾部的有效标记 |
| Gi12 纯屏幕 | 保留每探针 64 条主射线。放置阶段写入 16 B 空弹射队列头，二次派发组数为零，不申请 `GiShadeQueue` |
| Gi12 表面 TLAS 可用 | 波前或屏幕优先混合路径都按每条主射线最多一个弹射任务和一个着色任务预留容量。波前路径在方向缓存未发布时，`GiFarMissQueue` 和 `GiResumeQueue` 各只保留 16 B 头 |

[屏幕探针](../../crates/render-lighting/src/gi.rs)按 64 位整数计算网格和一半自适应余量，检查 23 位探针索引后再收窄。[硬件追踪](../../crates/render-lighting/src/gi/wavefront.rs)根据本帧发布的 `DirectionalCache` 决定远场容量。切换时以实际绑定为准，其他功能也可能请求该缓存。瞬态池按尺寸检查复用，历史缓冲按视口、帧号和信号校验。申请字节之差不能直接当成设备显存峰值之差。

### 图契约、计算方法与适用条件

#### 图资源、缓存有效性与 `DiffuseExitance` 消费约束

- **天空与云场缓存键**　`SkyLut` 的晴天空视、球谐与预滤波缓存键包含地面海拔、夜间地平线辉光强度与三通道颜色。云场按实际上传覆盖率复用，`Overcast` 取 `1.0`。管线创建并记录节点后登记缓存状态。
- **世界缓存工作集**　每个 8×8 分块发射一条路径，跟踪和直接光保留两个顶点。末端顶点只提供延续辐射，不单独发布观测。`WorldLightSums` 在 16 B 头之后依次存放每条路径的 48 B 累加记录、每个缓存行的选举索引、每条路径的反向行号。传播与发布按路径数调度。该缓冲只在帧内使用。
- **探针卷的预算与发布**　两种探针卷共用一条 `cs_budget` 管线，只读取队列控制字和偏移 16 B 的空闲页数，分别写回各自的预算。`Begin` 取得当前卷的管线句柄，与帧内缓冲一起发布，后续阶段从黑板取用。滤波时，本帧已调度的邻居使用原始测量，未调度的邻居读取已发布页。发布只更新本单元的帧号、更新次数和就绪句柄，不重写相邻工作组正在读的坐标与页号。
- **屏幕探针的阶段复用**　`GiScheduleRays` 每个有效探针只查询一次全精度蓝噪声相位，供追踪、解码、散射共用。八个角均有物理页时同时记录裁剪层。积分后原相位字段改存命中距离倒数与运动比例。`GiScratch` 先存自适应候选，波前路径重置头部后存排序索引，主射线读取完毕才由第一遍滤波覆盖。详见[探针布局](../data-structures-and-abi.md#35-方向与辐照度探针队列)。
- **跨阶段工作集与 `SkySH` 依赖**　直接光提案与随机样本、世界缓存分配、Gi12 资源与 BRDF、两类探针卷（按常量泛型分槽）、辐照度图集与插值样本均通过 `BlackboardSlot` 发布并接受写审计。光源网格父/子层声明相机与主光缓冲读取，世界缓存直射与 Gi12 硬件命中着色声明经相机间接读取的 `SkySH`（由 `SkyState::bind_frame` 绑定 `sky_sh_buf`）。
- **间接地址与材质读取**　`GiProjectBrdf` 在判断像素历史有效性前就读取 `world_light_grid`。远场求值 `Gi12EvalFar` 与世界缓存传播 `PropagateWorldCache` 都经 `vis_frame_buf` 取得反馈地址，后者包括父级联查询被拒绝的分支。硬件 `TraceWorldCache`、两种探针卷与 Gi12 的命中解码、Gi12 混合追踪经 [secondary_surface_reads](../../crates/engine-render-core/src/context.rs) 登记 RVT 卷表、页表和物理图集。纯求交和仅着色阶段不增加 RVT 采样依赖。
- **WorldCache 天空补洞扣减**　[Gi12Resolve](../../shaders/lighting/gi/gi_resolve.slang) 探针缺失时用 `WorldCache` 近期样本补光。由于仅硬件射线确认未命中才在 [queryWorldSurface](../../shaders/lighting/world_cache/world_cache_trace.slang) 中写入天空，表面 TLAS 有效时（含屏幕优先且允许硬件续查的 `Mega`），`Gi12Resolve` 与 `IrradianceResolve` 读取 `sky_sh_buf` 扣除已计入环境光的天空项。纯屏幕射线未命中返回零则直接使用缓存辐射度。模式切换时 `worldStamp` 硬件标志隔离缓存代次，`ViewHistory` 在表面查询能力变化时重置像素与方向历史。
- **二维派发共享工具**　世界缓存、Gi12 与方向探针共用 [dispatch.rs](../../crates/engine-render-core/src/dispatch.rs)（`dispatch_groups` / `dispatch_64`）与 [dispatch_queue.slang](../../shaders/sampling/dispatch_queue.slang)（按 `DISPATCH_ROW_GROUPS = 65535` 还原线性下标）。
- **`DiffuseExitance` 消费节点**（与 `RawDirect` 语义分离，详见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）：

| 消费者 | 使用 `DiffuseExitance` 的节点 | 说明 |
| --- | --- | --- |
| 世界缓存 | `TraceWorldCache` | 采样表面漫反射出射光，不读 `RawDirect` |
| 方向辐射缓存、辐照度场 | `RadianceDecodeHits`、`IrradianceDecodeHits` | [radiance/trace.rs](../../crates/render-lighting/src/radiance/trace.rs) 将追踪拆为 `Trace`/`DecodeHits`/`ShadeHits`，仅解码阶段查询表面光照 |
| 屏幕探针与二次弹射 | `Gi12DecodeHits`、`GiBounceDecodeHits`（及纯屏幕 `Gi12TraceProbes` / `GiTraceBounces`） | 硬件波前路径在独立解码阶段读取出射光缓冲 |

#### Hillaire 物理大气无穷散射闭合与 Jimenez 余弦加权 GTAO
- **多重散射各向同性闭合与云影蚀（`shaders/lighting/sky_atmosphere.slang`）**　在 $R_b = 6360\text{ km}, R_t = 6460\text{ km}$ 球壳大气内沿 16 个球面 Fibonacci 方向积分二次内散射 $L_2$ 与散射转移因子 $f_{\text{ms}}$（含云层地球本影遮挡），按几何级数求和闭合高阶散射：
  $$\Psi_{\text{ms}} = \frac{L_2}{\max(1 - 0.92\,f_{\text{ms}},\ 0.08)}$$
- **GTAO 解析视界余弦积分（`shaders/lighting/gtao_pass.slang`）**　每像素 2 条 IGN 旋转切片 $\times$ 两侧 3 步二次步进（Vulkan Y-flip `dir_v` 符号对齐、纹素中心吸附、宽步读取 HZB mip 0/1 深度缓存与薄壁厚度衰减），对法线投影倾角 $n$ 与左右最大仰角 $(h_1, h_2)$ 求解析积分，并由无 LDS 无屏障的 `3×3` 深度与法线双边滤波器降噪（天空直接返回中性遮蔽，中心以权重 1/4 初始化并直接采样 8 邻点）：
  $$\text{AO}_{\text{slice}} = \frac{1}{4}\Big(-\cos(2h_1 - n) + \cos n + 2h_1\sin n - \cos(2h_2 - n) + \cos n + 2h_2\sin n\Big)$$

#### 24 级联空间哈希 `WorldCache`（`shaders/lighting/world_cache/world_cache*.slang`）
- 基础体素宽 $w_0 = 0.128\text{ m}$，级联层宽 $w_l = 0.128 \cdot 2^l$（$l \in [0, 23]$）：
  $$l = \operatorname{clamp}\!\left(\left\lfloor \frac{1}{2}\log_2\!\left(\frac{\|\mathbf{p}\|^2}{2.56^2}\right) \right\rfloor,\ 0,\ 23\right)$$
- 采用毫米级整数锚点哈希与 4 步线性探测 XXHash32 目录表；哈希键内编码法线量化方向与局部平面有向偏移扇区版本号 `worldTag`，从键空间隔离薄墙正反两面；新分配格优先继承上一级粗父级联辐照度以消除冷启动黑斑。

#### 视差重投影方向缓存与 `Gi12` 恒定 64 射线 PDF 分裂（`shaders/lighting/radiance/radiance_cache.slang`、`shaders/lighting/gi/gi_*.slang`）
- **方向探针视差重投影**　复用相邻探针命中点重投影至当前着色方向时直接对 `bounce + sky` 做角重采样（不做立体角雅可比缩放），并经 64 线程空间滤波与 `rcBlocked` 局部遮挡门控保持漏光隔离。
- **`Gi12` 方向分裂与弹射**　[方向调度器](../../shaders/lighting/gi/gi_schedule.slang)融合时间亮度先验、远场引导与接收面 L2 余弦瓣密度。每次分裂将一个高权重方向拆成四条子射线，同时停用三个可让出预算的低权重方向。单个探针最多分裂 16 次，始终保留 64 条射线。硬件路径对缺少缓存的漫反射命中按反射率抽样二次弹射，射线未命中几何时采样 `SkyPrefilter`。

## 修改与扩展

新增光源参数先定义单位和范围，再同步场景提取、GPU 布局、光源筛选、采样和回退。改缓存时明确新旧坐标原点、重投影条件与覆盖范围。

### 源码导览

```text
crates/render-lighting/
├── build.rs                # Slang 计算目标与材质特化宏
└── src/
    ├── lib.rs              # 天空大气 LUT（SkyLutDirtyKey 脏跳过）与半分辨率 HZB GTAO 系统
    ├── pipelines.rs        # SkyGtao / Direct / WorldCache / Gi12 / Radiance / IrradianceField 六组惰性管线束
    ├── light_grid.rs       # 两级对数 Froxel 光源裁剪与全局光头
    ├── world_grid.rs       # WorldLightGrid 与 WorldOccluders 世界空间体素光源/遮挡索引
    ├── direct.rs           # MegaLights 提案、可见性追踪与主直接光
    │   └── filter.rs       # 直接光时域/空域重构（72 B FilterPush）与可见性引导哈希滤波
    ├── cache.rs            # 24 级联空间哈希 WorldCache（探测、尾部紧缩、多弹射追踪与父级联冷启动回填）
    ├── radiance.rs         # 泛型 ProbeUpdate<IRRADIANCE> 卷布局、管线与资源分配
    │   └── trace.rs & update.rs # 三段式波前探针追踪与异步调度/滤波/辐照度积分
    ├── irradiance.rs       # 带探针重定位与 Chebyshev 方差遮挡矩的世界辐照度体积（IrradianceSamples 单帧瞬态池化）
    ├── gi.rs               # Gi12 均匀+自适应屏幕探针、恒定 64 射线重分配与管线编排
    │   └── resolve.rs & wavefront.rs # 方向散射/三遍滤波/解析与 1024 桶空间+方向相干排序波前追踪
    ├── tests.rs            # 云场覆盖率与上传参数一致性回归
    └── schedule.rs         # add_environment_systems / add_direct_systems 环境与直接光图编排
        └── indirect.rs     # add_indirect_systems 间接光图编排（WorldCache / ProbeVolume / Gi12 / IrradianceField）
```

## 验证与排障

在仓库根目录执行 `cargo test --locked --offline -p render-lighting --lib`，核对奇数尺寸、采样预算、空局部光、表面 TLAS 与方向缓存切换、索引溢出和云场覆盖率。这些 CPU 用例只验证容量与缓存键。

运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`，在[实际帧图断言](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph/contracts.rs)中核查读依赖。首帧检查 `GiProjectBrdf` 的世界光网格读取，启用方向缓存后检查远场求值和续查。比较纯屏幕与硬件路径时同时检查射线计数、资源校验、画面和独立时间戳。设备未执行的路径单列。

### 关联文档

- 漫反射 GI À-Trous 降噪与合成：[render-denoise.md](render-denoise.md)
- 混合光线追踪反射、透射与积云合成：[render-effects.md](render-effects.md)
