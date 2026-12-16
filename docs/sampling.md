# 实时光照的公共采样框架

[渲染流程](rendering.md) · [直接光](direct-lighting.md) · [方向探针](directional-probes.md) · [世界缓存](world-cache.md) · [霓虹地砖复现](stationary-lighting.md)

**理解这个框架可以先问三个问题。** 有哪些候选？这次为什么选中了它？它在当前帧还贡献多少光？前两问解决“把有限的射线花在哪里”，最后一问由真实的接收面、材质与可见性回答。三条光路都保留当帧测量，旧样本只能参与选择和重建。

## 怎么打开与比较

默认 `--restir off`。默认照明已使用公共分布、序列、探针布局、更新预算、射线起点和历史校验。开关只控制额外的蓄水池重采样。可以在[命令行](../apps/citadel-studio/src/cli.rs)或[渲染配置](../crates/engine-render-core/src/config.rs)中分别控制三条光路。

| 参数 | 实际执行条件 | 改变的工作 | 旁路 |
| --- | --- | --- | --- |
| `--restir di` | `--direct mega` 或 `mega-full`，一个代表有超过四盏需随机选择的灯 | 在 `MegaLightsGenerate` 和 `MegaLightsVisibility` 之间执行 `ResampleLocalLights` | 少量灯逐盏求值。`clustered` 不分配该历史 |
| `--restir gi` | `--gi gi12` | 在 `GiScheduleRays` 和 `Gi12TraceProbes` 之间执行 `GiResample` | `ibl` 旁路。细分子格和地平线附近的格子继续原采样 |
| `--restir reflection` | 屏幕或混合反射，参与追踪的最窄波瓣粗糙度大于 0.20 | 选择 `ResampledScreenReflections` 或 `ResampledHybridReflections` 入口 | 镜面仍发出确定射线。关闭反射后没有这份历史 |
| `--restir di,gi` 或 `--restir all` | 分别检查各自条件 | 可以同时启用 | 没有活动候选时基准不打印该通道 |

`--denoise off` 可以用来检查原始采样。它关闭图像降噪和 GI 时间、空间滤波。额外启用 `--restir gi` 时会保留前帧方向图来匹配候选，但不会因此开启颜色累积。联合光线重建读取当前信号和距离，采样过程不调用 NVIDIA 接口。比较不同方法时保持分辨率、抗锯齿、投影抖动、模拟步长、曝光和镜头相同。

```powershell
cargo build --release --locked -p citadel-studio
$studio = ".\target\release\citadel-studio.exe"
& $studio --scene afterlight --hour 20.65 --particles off --npcs 48 --width 1280 --height 720 --restir off --benchmark 1200 --gpu-profile target/off.csv
& $studio --scene afterlight --hour 20.65 --particles off --npcs 48 --width 1280 --height 720 --restir gi,reflection --benchmark 1200 --gpu-profile target/gi-reflection.csv
```

## 一次采样经过哪些阶段

```mermaid
flowchart TD
    Q[光源列表或方向格] --> P[概率分布与预算]
    U[蓝噪声 / Sobol / 分层坐标] --> C[新候选]
    P --> C
    C --> R[可选初始 RIS]
    H[上一帧蓄水池] --> V[重投影、接收面和支持域校验]
    V --> T[时间复用]
    R --> T
    T --> K[写下帧可读的时间历史]
    T --> S[空间复用]
    V --> S
    S --> W[归一化]
    C -->|关闭复用| M[当帧追踪和材质求值]
    W --> M
    M --> F[命中检查与重建]
```

图中时间与空间是共享的操作。探针和反射先写时间结果，之后才合入空间样本。直接光把两个操作分配给不同位置。所有空间候选来自已完成的上一帧，没有跨工作组读取本帧正在写的结果。切镜和中断后，一个有效的新样本就足以重新开始。

| 公共文件 | 负责的约定 | 使用示例 |
| --- | --- | --- |
| [distribution](../shaders/sampling/distribution.slang) | 质量、总量、PDF、逆 PDF、平衡权重、混合 PDF、四位置累积分布、漫反射球谐和光照引导 | 多灯选样与屏幕方向细分 |
| [sequence](../shaders/sampling/sequence.slang) | 无状态散列、二维 Sobol、时空蓝噪声、分层、圆盘和余弦半球 | 面光源、太阳、二次反弹、探针 |
| [equal_area](../shaders/sampling/equal_area.slang) 与 [probes](../shaders/sampling/probes.slang) | 等面积球面、方向格与子格、刷新比例、时间戳寿命 | 屏幕探针和稀疏 Radiance Cache |
| [budget](../shaders/sampling/budget.slang) 与 [dispatch_queue](../shaders/sampling/dispatch_queue.slang) | 64 项排名、优先级直方图、分组轮转、压紧与二维间接调度 | 世界表面刷新、方向探针预算、光源包和反弹队列 |
| [reservoir](../shaders/sampling/reservoir.slang) 与 [resampling](../shaders/sampling/resampling.slang) | `Reservoir<T>`、初始 RIS、时间与空间合并、样本数限制 | 对整数灯 ID 或编码方向进行在线选择 |
| [storage](../shaders/sampling/storage.slang) 与 [phase](../shaders/sampling/phase.slang) | 方向相位编码、历史权重和单位方形的复用 | 探针格内抖动和反射波瓣内采样 |
| [validation](../shaders/sampling/validation.slang) 与 [ray_origin](../shaders/sampling/ray_origin.slang) | 旧像素坐标、接收平面、法线、深度和标识，以及射线起点偏移 | 光照、阴影、运动与降噪 |
| [metrics](../shaders/sampling/metrics.slang) | 波内合计、按通道反馈 | [GPU 反馈布局](../crates/engine-render-core/src/layout.rs)与[基准](../apps/citadel-studio/src/benchmark.rs) |

## 为什么把空间和时间一起采样

如果一片地面上许多探针在同一帧恰好都打中蓝色灯箱，邻域滤波后仍会留下大块亮斑。即使每帧看起来都很均匀，一个探针连续多帧只朝格子的同一侧取样，反射光也会缓慢起伏。需要同时约束同一帧的相邻位置，以及同一个位置连续多帧的采样。

[生成器](../crates/engine-render-core/src/lighting_luts/blue_noise.rs)在编译着色器时用 Rust 生成一张 256×256 的 `RG8_UNORM` 纹理，每个 32×32 的小块存一帧，8×8 块共 64 帧，128 KiB。随可执行文件嵌入，[初始化场景](../crates/engine-render-core/src/gpu_scene/lighting_luts.rs)时与其他查找表同批上传。没有运行时优化过程，也无需下载贴图。

1. 每个空间位置从一组独立数字平移的二维 Sobol 点开始，低两位抖动只在 1/64 宽的小区间里移动。
2. 同一帧、相邻位置的两点越相像，代价越大。同一位置、相邻时间也如此。代价分别比较两轴与二维距离，空间和时间边界都循环计算。只交换同一位置、同一个对齐的八帧分组里的两点，而且只有总代价降低才接受。
3. 因此每个对齐的 8 帧内，两轴各自完整覆盖 8 段。64 帧内各轴完整覆盖 64 段，8×8 二维格也恰好各一次。这个结论针对图集坐标。遮挡拒绝、重要性细分和 ReSTIR 的重新选择会改变最终射线的分布。
4. [序列接口](../shaders/sampling/sequence.slang)按整数帧号选择小块。静态布点使用平移半个空间周期的固定切片。2×2 接收像素与面光源坐标继续在固定秩上做 256 帧数字平移，当前帧和历史查询共享 [lightRepresentative](../shaders/light_packet.slang)。直接光累积分布、探针方向和空间滤波用时空向量，滤波另在横向平移半个周期。这样第一帧选接收点和选灯不会直接共享相同的坐标对。

[CPU 验证](../crates/engine-render-core/src/lighting_luts.rs)检查每个格子和每个八帧组，也检查任意起点的 4×4 空间和 8 帧时间窗口。在独立白噪声假设下，求和能量约随样本数线性增加。测试要求两通道的空间和时间能量分别低于该参考的 45% 和 40%。[GPU 验证](../shaders/tests/sampling_contracts.slang)覆盖纹理边界、周期、帧号回绕和数字平移。

## 先确定概率对应的量

拿两个亮度不同的候选举例。以相同概率各生成一个，用 1 和 3 作为目标权重，选中第二个的概率是 3/4。如果这两个候选在真实着色后实际贡献 5 和 7，最终应估计它们的和 12。直接显示获选候选会偏亮或偏暗。要同时考虑候选出现的概率、它获选的概率和它所代表的数量。

记 `q` 为提议概率，`h` 为接收点上非负的重要性，`F` 为实际贡献。离散灯按编号求和，单位方形按面积积分，球面方向按立体角积分。只能在同一测度下合并。

1. 新样本用 `w = h / q` 进入蓄水池，累加 `S = Σw` 与代表数 `M`。以 `w / S` 的概率替换当前赢家。权重为零的合法候选计入 `M`。非法 PDF、溢出和非有限数被拒绝。
2. 获选样本为 `y` 时，归一化系数 `W = S / (M h(y))`，估计为 `F(y) W`。上例的 `S=8`、`M=2`，两种可能的估计为 20 和 28/3，按概率加权后得到 12。
3. 历史记录保存样本、`W` 与 `M`。在新表面重新计算 `h'`，取 `m=min(M,预算)`。用 `h' W m J` 和 `m` 合入，`J` 为变量转换的雅可比。当前的离散灯集合以及单位方形都用 `J=1`。若未来改为跨接收点复用真实路径顶点，需要重新推导这个量。
4. 先约束 `m`，然后乘入权重，只改分母会把历史放大。实际使用的有限寿命、历史筛选、归一化辐照度与图像滤波都会影响偏差，亮度误差仍要通过逐灯图和运动序列验证。

`balanceMIS(a,b)` 提供 `a/(a+b)` 的平衡权重，`mixturePdf` 提供混合密度。当前多灯 CDF 使用前者更新区间。屏幕探针的球谐与光照联合密度用来分配细分预算，原有的等面积积分保留投影面积。直接再除一次分配概率会重复补偿。当前没有跨屏幕射线、World Cache 和 Radiance Cache 的多策略路径 MIS。

## 直接光怎样保留分层

[生成器](../shaders/mega_lights.slang)和[提议规则](../shaders/light_proposal.slang)先从单一累积分布取 `--light-samples` 指定的 1、2 或 4 个分层位置。两个及以上位置时，特别亮的灯可能占据一个固定位置。该位置直接贡献一次，其余位置估计随机部分。这个阶段不增加遮挡查询预算。

[可选 DI](../shaders/restir_direct.slang)只处理随机部分。用与 CDF 相位独立的散列选择循环起点。最多取两个不同的尾部位置。第一个与重投影后的时间候选合并，仍有空间才用第二个合并附近的旧帧候选。余下的位置保留分层结果。假如四个位置都各自随机替换，原本相互补充的分层关系就会削弱。96 灯测试里，这种早期实现的滤波后帧间误差为 1.49，超过回归门槛 1.4。

若随机部分有 `k` 个样本，原包的单样本系数是 `1/(k q)`。放入 RIS 前乘回 `k` 得到逆概率，输出时再把 `W` 除以 `k`。灯列表按索引和稳定灯键计算 32 位无序摘要，同时区分确定灯。重投影还要匹配帧号、法线、深度、接收面和灯键。由遮挡变化导致屏幕可见性提示被拒绝时，这一帧保留新 CDF，照常为下帧建立历史。摘要存在碰撞概率，不能用来替代灯索引边界和真实遮挡查询。

`MegaLightsVisibility` 对最终的光源做本帧遮挡测试，`MegaLightsDirect` 在实际输出像素处计算 BRDF。可见性提示、灯编号历史、照明颜色历史各自有独立的写入时机，关闭其中一项不会直接关闭其余两项。

## GI 怎样在方向格内复用

[调度](../shaders/gi_schedule.slang)先把接收者附近法线投影到球谐，结合历史亮度和远场方向提示计算联合密度。每个有效屏幕探针有 8×8 个初始方向。高概率方向可以分成四个子格，代价由三个低贡献格提供。背向射线在进入追踪队列前已经压掉。详见[方向分配](directional-probes.md)。

[方向重采样](../shaders/restir_probes.slang)只改变**未细分、完全面向接收者的格子内部位置**，不改变射线数。方向格中心余弦不大于 0.5 的格子保持原坐标。这保护了已经接受过半球筛选的格子。其余格子的操作如下。

1. 在一个等面积格内放入蓝噪声相位和另一个加扰 Sobol 坐标。两个新候选先做便宜的目标函数计算，只发一条被选中的射线。
2. `ProbeHistory` 最多给出四个匹配的上一帧接收者。按几何相容度选最好的两个，依次作为时间和空间来源。运动接收面、动态命中、遮挡突变标志或没有支持的方向会被拒绝。
3. 当前法线的余弦与 8×8 方向图上的局部梯度共同构成引导。梯度取同一格四侧的亮度差，跨八面体接缝时翻折坐标。缺测的邻格使用中心亮度。方向格内的修正系数限制在 0.5 到 2 之间。跳过的帧、没有写入的槽和上帧已细分的格子没有可复用的记录。
4. 稳定历史下标为 `probe × 64 + cell`。压紧队列的下标可能每帧重排，只用于本帧。每个任务开始时用 8 字节传递相位和 `W`，追踪后同一位置被实测辐射度与距离覆盖。
5. [追踪](../shaders/gi_trace.slang)默认优先硬件求交。在已确认的交点复用屏内漫反射、查世界表面或单独着色，无遮挡的远段可查方向缓存。二次反弹只处理未完成的路径。投影面积乘一次 `W`，[散射与积分](../shaders/gi_filter.slang)按总投影面积归一化，所以常量光场仍能保持常量。

这里实现的是方向域重采样。它不存完整反弹路径，也不把旧的交点连到当前接收点。World Cache 的表面辐射度和 Radiance Cache 的稀疏方向页各自更新。它们与屏幕探针共享坐标、时效、预算及序列规则中适用的部分，不要求三种存储使用相同的空间索引。

### 队列位置和采样身份

`GiRayQueue` 由线程组原子压紧。不同帧即使产生完全相同的任务集合，写入顺序也可能变化。首段和反弹的离屏选灯以打包的探针、方向和子格编号为随机序列的输入，使用独立的反弹维度。`GiBounce` 为此显式声明原任务队列只读。方向页按空间槽位和实际方向格编号确定样本，基础格与细分格使用互不重叠的编号区间。帧号仍推进随机序列。这能消除写入先后对选灯的影响，无法消除并行缓存竞争和有限采样带来的全部变化。

[命中着色](../shaders/hit_lighting.slang)与可选的 ReSTIR DI 都用 `Reservoir<T>`。前者枚举有入选率补偿的离散集合，用 `enumeratedWeight()` 恢复总和。后者表示从概率分布产生的多次试验，使用 `normalization()` 恢复均值。两者多除或少除一次样本数，都会让同一片灯随预算变化而变暗或过亮。详见[离屏直接光](world-cache.md#多光源下的离屏直接光)。

## 反射怎样校验实际射线

[反射提议](../shaders/restir_reflections.slang)在理想反射轴周围选一个小方向。两份新坐标加上通过验证的时间、空间候选，仍然只执行一次原有的[混合追踪流程](../shaders/reflections.slang)。单位方形的一个轴控制方位，另一个轴经截断的 GGX 径向斜率分布转换。旧帧距离只用来猜测当前照明图的采样位置。屏幕外或缺少深度时，目标函数退回均匀权重。

屏幕反射本身已有材质相关的锥形滤波，硬件命中也已有材质足迹。额外方向的最大斜率取 `sqrt(3)` 倍尺度，将尺度限制到 `1/(sqrt(3) × |Pyy| × 高度)`。按投影中心的角分辨率估算，额外采样半径不超过半像素。掠射角再按法线余弦约束。斜面、屏幕边缘与远近交界处的实际投影偏移仍会变化。

`SpecularPath` 分别记录时间候选与最终实测射线。若空间样本获选，两者可以不同。命中与未命中的候选都参与下帧提议，避免只记住能命中的方向。[反射重建](../shaders/reflection_denoise.slang)用实测方向和距离还原两帧的交点，再检查表面运动、虚像位置和几何误差。对镜面和关闭复用的路径，仍用精确反射向量。切换路径时使用不同的颜色历史标记。

## 系统间的接口与内存

本项目的依赖可以分三层检查。先看 Cargo 的模块边，再看渲染系统图中的资源读写，最后看本帧 RDG 与 RHI 的实际访问。只核对其中一层会漏掉着色器约定或可选节点的依赖。

| 交界处 | 生产者和消费者的约定 | 更换时注意 |
| --- | --- | --- |
| [直接光](../crates/render-lighting/src/direct.rs) → [选灯](../crates/render-lighting/src/direct/resample.rs) | `LightProposals` 暴露 16 字节间接调度头、包数组、可选候选集摘要与上帧提示。原地更新随机位置 | 保留代表像素、包数量、确定灯和权重单位。禁用时直接提交原包 |
| [直接光信号](../shaders/direct_signal.slang) → [降噪](../shaders/direct_denoise.slang) | `StochasticDirect` 提供采样间距、每像素 12 字节信号和可选的可见性提示。第三个字区分随机选灯和完整灯表下的软阴影 | 用约定的编码器区分空样本、被遮挡的黑色样本、置信度和未遮挡亮度。后两者使用不同历史统计 |
| [GI 调度](../crates/render-lighting/src/gi.rs) → [方向提议](../crates/render-lighting/src/gi/resample.rs) | `ProbeRayQueue` 提供种子、压紧队列、重投影、旧图和输出缓冲。`ProbeRayPhases` 在生产者记录完工作后发布 | 追踪以实际发布的缓冲为准，允许独立输出，也可原地处理。无发布或系数为零时沿用原相位 |
| [反射追踪](../crates/render-effects/src/reflections.rs) → [时域重建](../crates/render-denoise/src/temporal.rs) | `SpecularSignal` 包含信号、是否已重建和可选的两帧路径。命中位置按帧号检查 | 源数据每像素 8 字节，内置时间滤波结果为 16 字节。外部光线重建只读未滤波状态 |
| [历史信号](../crates/engine-render-core/src/signals.rs)与[分配](../crates/engine-render-core/src/context.rs) | `sparse_history` 初次同时清空两份历史。每个记录带帧号，未写入的旧槽下一帧不再有效 | 必须声明读写与跨帧输出。关闭某个提供方会停止提交，已分配的缓冲可在同尺寸下再次使用 |

设内部像素数为 `P`，屏幕网格数为 `G=ceil(width/16)×ceil(height/16)`。下表是开启实验相对于已有方向图与图像重建的附加分配。关闭 GI 颜色滤波却开启方向复用时还需要另一份方向图。

| 通道 | 单份历史 | 额外空间 | 内部 1280×720 |
| --- | --- | --- | ---: |
| DI | 每个潜在代表 32 字节 | 两代与每包 4 字节的候选集摘要，合计 `68P` | 59.77 MiB |
| GI | 每个稳定方向槽 16 字节 | 两代、每格最多两个探针、每个探针 64 格，合计 `4096G` | 14.06 MiB |
| 反射 | 每像素 32 字节 | 两代，合计 `64P` | 56.25 MiB |

### 还存在哪些耦合

- 通过 `cargo metadata --no-deps --format-version 1 --locked` 核对工作区。八个渲染功能包共用 `engine-render-core`，彼此没有包依赖。几何、阴影及 NGX 仍直接依赖 Vulkan RHI。详见[依赖审查](module-boundaries.md)。场景和世界模拟无需识别灯光蓄水池。
- [运行时](../crates/engine-runtime/src/render_systems.rs)装配具体模块。[着色器清单](../crates/engine-render-core/shader_catalog.rs)同时供[构建脚本](../crates/engine-render-core/build.rs)和[运行时管线](../crates/engine-render-core/src/gpu_scene/pipelines.rs)使用。BDA、推送常量与绑定表也保留 Vulkan 约定。
- 公共采样目录只包含同目录文件。具体着色器通过 `common` 提供相机、纹理表、法线编码和数值常量。当前实现替换采样策略时要遵守这些二进制布局。渲染器的世界表面缓存和方向缓存仍按各自的物理含义分配页面、做命中判断。
- [视图历史](../crates/engine-render-core/src/history.rs)按阴影、直接光、GI 和反射分别判断。曝光、选灯预算、采样引导以及三路额外重采样不改变线性光照的目标。关闭再开启时，通道用帧号拒绝缺帧的记录。反射另用 `specularMode` 区分镜面与分布采样的方向记录。切镜或投影变化会让屏幕历史共同重置，相关的几何、天空或可见性变化仍可能同时影响几条光路。
- [光源与遮挡版本](../shaders/world_lights.slang)由所有需要它的系统声明。处理屏幕 GI 与反射时，灯光或静态几何改变会让历史过期，动态物体通过实测路径和运动检查影响对应位置。直接光阴影和世界缓存保留更保守的遮挡版本。把这些条件统一成一个全局失效位，会重现[花箱旁的跳变](stationary-lighting.md)。

### 怎样检查执行图

```powershell
& $studio --scene afterlight --width 1280 --height 720 --npcs 48 --particles off --system-graphs target/graphs/base --graph-frame 24
& $studio --scene afterlight --width 1280 --height 720 --npcs 48 --particles off --restir all --system-graphs target/graphs/reuse --graph-frame 24
& $studio --scene afterlight --width 1280 --height 720 --npcs 48 --particles off --restir all --direct clustered --gi ibl --reflections off --system-graphs target/graphs/bypass --graph-frame 24
```

在 [系统图](system-graphs.md) 里看 GPU 实际工作和队列。渲染系统注册图可以列出本帧跳过的节点。打开所有实验后，选灯与探针重采样都是 Graphics 队列上的间接计算。反射使用专用编译入口，实测记在包含追踪的整个反射阶段。

实际导出同一配置的第 24 帧，World 有 29 个系统，Render 有 140 个注册项，RHI 有 4 个提交批次。排除图中标为跳过的 `ClearVsmWantedBuf`，三组 GPU 活动项依次为 150、152 和 119。`bypass` 仍有 `TemporalDirect`，因为逐灯求值也能对面积光投射随机阴影。在 `bypass` 基础上再加 `--local-shadows off`，活动项为 113，`TemporalDirect` 和 `SpatialDirect` 都不再提交。

`render.json` 中 `MegaLightsGenerate → ResampleLocalLights` 传递包、支持域摘要和工作头，`ResampleLocalLights → MegaLightsVisibility` 传递更新后的包。`GiScheduleRays → GiResample` 传递探针、工作头和匹配结果，`GiResample → Gi12TraceProbes` 传递相位及权重。两组均有真正的先写后读边。共享反馈缓冲也会形成写入顺序限制，判断业务依赖时要查看具体缓冲名。

## 实测和取舍

2026 年 12 月 17 日，Windows、RTX 5070、Release、Vulkan、Afterlight 夜市默认巡游路线、20.65 时、48 个角色、关闭粒子与体积雾、晴空。每组预热 10 帧，再采集 1200 帧。上面的基准命令另加 `--gpu-memory-report` 和 `--stream-report` 并各自指定 CSV 路径。联合重建组使用 `--features dlss` 构建，启动参数为 `--aa dlss --denoise rr --width 1920 --height 1080`。内部渲染同为 1280×720。五次联合重建均成功 1200 次。详见[实测表](measurements/sampling.csv)。

| 重建 | 重采样 | 整帧耗时 ms | DI 复用 ms | GI 复用 ms | 反射追踪 ms | 本地峰值 MiB |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| RR 质量 | 关闭 | 14.95 | — | — | 1.386 | 2475.83 |
| RR 质量 | DI | 15.04 | 0.014 | — | 1.386 | 2535.59 |
| RR 质量 | GI | 15.01 | — | 0.027 | 1.380 | 2489.89 |
| RR 质量 | 反射 | 14.64 | — | — | 1.102 | 2532.08 |
| RR 质量 | 全部 | 14.84 | 0.014 | 0.022 | 1.100 | 2605.91 |
| 原生 TAA | 关闭 | 13.43 | — | — | 1.337 | 2538.63 |
| 原生 TAA | 全部 | 13.25 | 0.014 | 0.028 | 1.075 | 2668.70 |

整帧耗时由总墙钟时间计算。GPU 分项来自隔离计时，反射一列包含整个追踪入口，包含复用、屏幕查询和实际硬件追踪。不能把它当成单独的重采样耗时。采集时还会扫描流送目录并统计内存，多个任务有重叠，不能相加得到整帧时间。不同批次中不相关的渲染阶段也有波动。

另用相同的 1080p RR 质量配置移除 `--gpu-profile`、`--gpu-memory-report` 和 `--stream-report`。[六轮常规基准](measurements/sampling-throughput.csv)各跑 1,200 帧，顺序为关、全开、全开、关、关、全开。默认的中位帧时间 13.09 ms，范围 12.96 到 13.19 ms。全开中位数 12.94 ms，范围 12.91 到 13.01 ms。两者重叠，当前数据无法证明重采样改善了总体吞吐。这些是同一显卡上无窗口呈现、无逐帧读回时的测量。

### 怎么看重采样计数器

基准只打印有新候选的通道。四个计数都按帧平均。`fresh` 是放进 RIS 的新候选数，`temporal` 和 `spatial` 是通过校验、进入合并的历史数，`reused` 是最终获选的旧候选数。历史候选和当帧候选恰好指向同一盏灯时仍按获选来源统计。它们不等于缓存命中次数、实际发射的射线数或复用旧颜色的像素数。

| RR 质量全部开启 | 新候选 | 时间候选 | 空间候选 | 历史获选 |
| --- | ---: | ---: | ---: | ---: |
| DI | 6,271 | 568 | 398 | 512 |
| GI | 112,663 | 21,224 | 8,580 | 11,656 |
| 反射 | 584,637 | 201,312 | 107,136 | 114,788 |

可以用来校验的恒等关系有两条。`reused ≤ temporal + spatial`。按当前三个提供方的预算，`temporal + spatial ≤ fresh`。没有历史时第二至第四项应为零。只开 GI、只开反射或关掉所有光路时，不应再看到被关闭通道的反馈。固定在花箱镜头时，灯数没有超过随机选灯门槛，因此 DI 计数为零。96 灯的独立场景覆盖了真正需要选灯的情况。

### 为什么仍然默认关闭

96 灯测试里，屏幕可见性引导的滤波后误差为 0.929，加入 DI 复用后为 0.907。单独使用世界可见性提示的对照为 0.725。新路径下移开遮挡物后的首帧红通道均值为 153.68，逐灯参照为 153.29。花箱固定镜头的[逐像素统计](measurements/neon-floor.csv)中，固定模拟时刻、全开实验时地砖标准差从 0.68 降到 0.62，但两条灯带分别从 0.42、0.40 变成 0.47、0.43，亮点也从 0.52 变为 0.57。打开昼夜推进后，地砖标准差由 0.54 变为 0.65。不同材质和镜头不能从同一个配置稳定获益，三路合计还增加约 130 MiB 分配。常规运行保留原生分层和方向调度。遇到具体噪声时，优先单开相关通道，复测该材质与遮挡状态。

## 验证方法

```powershell
cargo test --locked -p engine-render-core optical_shader_contracts -- --ignored --test-threads=1
cargo test --locked -p citadel-studio --release resampled_ -- --ignored --test-threads=1 --nocapture
cargo test --locked -p citadel-studio --release stationary_wet_paving -- --ignored --test-threads=1 --nocapture
```

[设备端检查](../shaders/tests/sampling_contracts.slang)包含已知离散积分、零密度与零贡献、非有限权重、合并上限、不同测度缩放、采样序列、历史时间戳和方向编码。[密集光源测试](../apps/citadel-studio/src/capture/tests/optics/lights.rs)对照逐灯图，移除或换色、移动遮挡物并在同一运行时关闭与恢复 DI。[花箱镜头测试](../apps/citadel-studio/src/capture/tests/optics/market.rs)让人群继续移动，核对亮度与跳变，也在关闭图像滤波时测试切镜与按路开关。后两项需要已经烘焙的场景资产和支持簇加速结构的 Vulkan 设备。
