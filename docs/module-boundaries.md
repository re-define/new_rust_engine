# 模块边界、系统装配与回归检查

[架构总览](architecture.md) · [模块手册](modules.md) · [扩展接口](system-graphs.md) · [光照手册](lighting/README.md) · [与虚幻对照](lighting/comparison.md)

**模块之间仍有耦合。** 目前可以分别替换直接光、反射、探针追踪和降噪的实现。若修改一个信号的编码、显存寿命或历史失效条件，就要同步检查下游。判断一项改动会影响谁，需要同时看包依赖、逻辑产品、实际 GPU 访问和跨帧历史。

## 1. 谁编译谁

以 `fcfc322` 为基线。对当前 23 个工作区包运行 `cargo metadata --locked --no-deps --format-version 1`，统计内部普通依赖声明，每个有向包对计一次，包括可选依赖。基线 70 条，第一次拆分后 64 条，独立出遥测包后 68 条。另有 6 条仅用于测试。外部库和着色器的导入不计入这一数字。

| 包 | 直接引用的内部包数 | 直接引用它的包数 | 全部下游依赖数 | 边界 |
| --- | ---: | ---: | ---: | --- |
| `engine-core` | 0 | 12 | 0 | 身份、时间、图、动作数据和追踪基础 |
| `engine-world` | 2 | 4 | 2 | 只依赖 Core 和 Jobs，持有 ECS 与分区数据 |
| `engine-mover` | 2 | 2 | 3 | 查询物理世界，负责胶囊实际接受的位移 |
| `engine-uaf` | 3 | 3 | 3 | 只需要资产、Core 和 Jobs |
| `engine-telemetry` | 2 | 4 | 2 | GPU 报表本身零依赖，`bridge` 引入 Core 和 Jobs |
| `engine-rhi-vulkan` | 2 | 5 | 3 | 解析 Vulkan 查询并发布共享报表 |
| `engine-render-core` | 6 | 10 | 6 | 快照提取、GPU Scene、GPU 图、内建管线与后端桥接 |
| `render-lighting` | 1 | 1 | 7 | 通过渲染核心间接使用世界数据和 Vulkan |
| `engine-runtime` | 17 | 2 | 17 | 构造默认系统图、连接执行器、管理线程和帧提交 |
| `engine-ui` | 1 | 1 | 3 | 通过共享协议收发事件、读取状态 |
| `scene-afterlight` | 7 | 1 | 18 | 选择场景内容、规则与配置。引擎包不导入该场景 |

最后一列数字按声明递归统计去重后的所有下游包，包含可选特性可能引入的依赖。单包构建按实际特性裁剪。独立构建 RHI 不启用 `bridge`，实际只依赖两个内部包。Runtime 的直接引用较多，主要来自它负责选择具体实现。

界面过去通过 Runtime 间接依赖 17 个工作区包。运行 `cargo tree --locked -p engine-ui -e normal` 可以验证当前只需 [Telemetry](modules/engine-telemetry.md)、Core 和 Jobs。实际驱动相机的 Win32 测试保留 Runtime 开发依赖。GPU 查询偏移、驱动句柄和命令录制都留在 RHI，界面只读取已解析的数据。GPU 内存压力、时间戳和提交批次的公共数据结构仍会影响两端编译。

`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post` 和 `render-ngx` 之间没有直接包依赖。去掉了材质、光照、降噪、效果、后处理对 `engine-rhi-vulkan` 的五条直接依赖，也移除了运行时未使用的 `ash`。几何、阴影和 NGX 仍需要直接操作底层接口。Vulkan 类型、设备地址、绑定和管线格式仍存在于公共渲染层，换图形后端需要继续改造。

[包边界测试](../crates/engine-runtime/tests/module_boundaries.rs)检查引擎反向引用场景、渲染功能包互相引用、计算模块直接访问后端，以及动画库和世界存储重新引入执行器等情况。它检查清单中的直接边。着色器包含、内存布局和帧时依赖需要下面的检查。

## 2. 世界、移动和动画怎样协作

下图表示执行时的数据流。双向的数据交换可以通过基础接口实现，无需两个包互相导入。

```mermaid
flowchart LR
    S[场景与玩家输入] --> W[World 分区与 ECS]
    W --> Q[同步查询快照]
    Q --> M[Mover 探测与路径检验]
    M -->|障碍与落点| A[动画图库]
    A -->|候选路径和根位移| M
    M -->|已接受的位移和预测轨迹| U[UAF 姿态求值]
    W --> P[刚体模拟]
    P -->|完成的状态和事件| W
    M --> R[不可变渲染快照]
    U --> R
    W --> R
    R --> G[渲染 ECS 与 GPU Scene]
```

原来动画库为获取几个类型就必须编译 Mover，并间接编译物理引擎。现在 [`engine_core::motion`](../crates/engine-core/src/motion.rs)只包含根位移、轨迹、翻越探测结果、候选路径和 `TraversalMotion` 接口。`engine_mover` 仍导出旧路径。

1. [Mover](../crates/engine-mover/src/traversal.rs)查询障碍的高度、厚度与接触位置，构造 `TraversalProbe`。
2. [动画图](../crates/engine-uaf/src/traversal.rs)按代价挑选候选片段，回调 Mover 的路径检验函数。通过后才从选定路径采样累计根位移。
3. Mover 使用扫掠和碰撞裁决实际位移。运行时把角色状态、接触和运动信息送给动画。独立编译动画库时无需物理后端，[翻越集成测试](../crates/engine-uaf/tests/traversal.rs)仍绑定真实 Mover 与查询世界。

剩余约束包括角色坐标系、米与弧度、三点预测轨迹、动作相位以及固定步号。仅替换动作来源可以实现 `TraversalMotion`，改变这些量的语义需要同时核对轨迹构造、检索和显示插值。Mover 依赖 `PhysicsSceneQuery` 所在的物理包，所以只换动画库不会把物理求解器从 Mover 的编译链中移走。

## 3. 渲染系统怎样组合

[默认工厂](../crates/engine-runtime/src/render_systems.rs)负责选模块、声明临时图像的复用点、交错放置生产者和降噪器。原来入口文件有 981 行，包含逐节点的读写清单和大量测试。现在入口只做装配，[图测试](../crates/engine-runtime/src/render_systems/tests.rs)单独存放。查某个节点，优先从所属包的清单跳到 `record`。

| 功能 | 逻辑声明 | 具体职责 |
| --- | --- | --- |
| 可见性与材质 | [几何](../crates/render-geometry/src/schedule.rs) · [材质](../crates/render-material/src/lib.rs) | 输出可见性、Hi-Z、GBuffer、运动和 VT 反馈。普通网格与簇仍有各自的光栅路径 |
| 主光阴影 | [阴影](../crates/render-shadow/src/schedule.rs) | 选择硬件或 VSM 路径，生成共享阴影输入。VSM 自己清空当帧页面请求 |
| 光照 | [光照](../crates/render-lighting/src/schedule.rs) | 环境、视锥与世界灯网格、直接光、表面缓存、方向缓存、屏幕探针 |
| 滤波 | [降噪](../crates/render-denoise/src/schedule.rs) | 分开处理主光、局部光、漫反射结果和镜面历史。具体像素、探针、缓存历史仍在各自算法中 |
| 效果 | [反射与合成](../crates/render-effects/src/schedule.rs) | 雾、反射追踪和合成、透射、大气、程序化散布与粒子 |
| 输出 | [后处理](../crates/render-post/src/lib.rs) · [重建](../crates/render-post/src/reconstruct.rs) | 导出材质和运动引导，再消费 HDR、曝光、Bloom 与显示输出 |

### 先合并能力请求，再决定使用哪些资源

以前世界灯网格读取多处功能开关来推测谁会消费它。现在 `InstanceSync` 完成后，[调度器](../crates/engine-render-core/src/systems.rs)对注册的功能调用 `request_resources`。此时材质和实例已同步，实际光线场景还未建立。功能根据自己的开关申请所需数据，重复请求只增加需求，不会取消其他消费者的请求。

| 请求 | 适用场景 | 最终约束 |
| --- | --- | --- |
| `primary_shadows()` | 主方向光 | 阴影模式、设备能力和页预算 |
| `local_visibility()` | 局部灯采样或逐灯模式 | 局部投影设置与硬件能力。与主光分开选择 |
| `camera_light_grid()` | 在相机空间选灯，供采样直接光和逐灯参考路径使用 | 独立于世界灯表。可见灯超过 128 盏时先筛父块，再构建有序细网格 |
| `diffuse_exitance()` | 屏内命中复用漫反射出射光 | 避免把主视角的镜面高光当成二次反弹的漫反射。屏内复用仍须核对命中位置和朝向 |
| `diffuse_hit_guide()` | 光线重建输入 | 仅请求间接光提供命中距离与遮挡变化提示，不能打开 GI 或改变追踪后端 |
| `surface_queries()` | GI、反射或透射的命中材质 | 设备支持且允许硬件射线时使用表面 TLAS。有实际表面查询也会启用灯网格 |
| `world_lights()` | 只核对局部光变化 | 需要灯网格，无需扫描遮挡修订 |
| `lighting_cache(mode)` | 表面缓存、方向缓存或两者 | 合并各消费者需求，自动声明世界灯网格、修订、漫反射出射光与表面查询。方向缓存需要可用的硬件光追场景 |
| `occluder_revisions()` | 需要核对光源和遮挡变化 | 在世界灯网格上增加遮挡版本，无需请求光照缓存 |

[六种切换测试](../apps/citadel-studio/src/capture/tests/optics/lights.rs)在同一设备上依次运行逐灯加 IBL、只加屏幕反射、只加采样直接光、只加探针 GI、只加 VSM、恢复起始模式。这里关闭主光和局部阴影，只在 VSM 子用例打开主光。屏幕反射的时域滤波单独需要遮挡修订，直接光在测试配置下只要灯网格。最后一帧检查旧需求已经解除。

### 谁决定信号的内存布局

[信号定义](../crates/engine-render-core/src/signals.rs)描述每个系统可读写的数据和可选字段。普通类型检查无法发现设备地址后面的一条记录比预期少四字节。例如第三个 `DirectSignal` 本来从第 24 字节开始。若分配端按 8 字节计算、着色端仍按 12 字节写，前半段可能看起来正常，到了图像后半段才越界。

[lighting_stride](../crates/engine-render-core/src/layout.rs)把 18 种记录的字节数交给 Rust 分配端，并经[构建脚本](../crates/engine-render-core/build.rs)导出同值的 `STRIDE_*` 常量。各着色器在首次解释记录的函数里用 `static_assert(sizeof(...))` 验证。它只在编译时执行。

| 范围 | 受检记录和当前步长，单位为字节 |
| --- | --- |
| 直接光 | 采样包 48、可见性块 40、随机信号 12、降噪历史 32、DI 复用记录 32 |
| 跨光路历史 | 方向相位历史 16、含射线方向的镜面路径 32 |
| 屏幕探针 | 种子 48、方向格 12、整张方向图块 784、续射任务 24 |
| World Cache | 表面 32、辐射度 32、路径顶点 48、累加记录 32 |
| Radiance Cache | 目录单元 32、射线 12、整页 13,312 |

按帧或按表的头部、空闲表、历史签名和索引目录还要另计。例如单页 13,312 字节不含空闲表里的 4 字节行号。验证时在隔离的 `engine_layout.slang` 中将 18 个步长各增加 4 字节，重编对应生产入口，18 种断言均拦截了不匹配。单纯交换两个 32 位字段仍可能通过大小检查，所以继续保留[光学校验](../shaders/tests/optical_contracts.slang)与图像测试。

### 一次切换会丢掉多少历史

[ViewHistory](../crates/engine-render-core/src/history.rs)先检查帧号、显式重置、视角和投影。切镜头、尺寸或投影变化会让各屏幕通道重新积累。连续视图则按本帧实际解析出的能力比较，`HistorySignal` 分别回答主光阴影、直接光、漫反射间接光和反射能否使用上一帧。

- 替换局部光估计器使直接光重新起步。只改变选灯预算、提议引导或显示曝光时，场景线性光照历史可以继续使用。
- GI 比较激活的缓存层。反射只比较自己能读到的层。例如反射禁用缓存时，单独切换 GI 的方向缓存不必清空反射历史。
- 几何版本和可见性变化可以同时影响多个通道。各通道还要在着色器内验证重投影、表面身份和局部光源变化。最终显示与天空有各自的重置标志。

[真机切换验证](../apps/citadel-studio/src/capture/tests/optics/lights.rs)同时检查 GPU 图、方向缓存请求和间接光历史的实际命中。切换只改变请求者时，不能因系统的注册顺序切断其他消费者。

### 两种不同的先后关系

**生产者和消费者。** 旧图的扩展顺序可能改变冲突方向。复现方式是在 `MegaLightsGenerate` 之后、`MegaLightsVisibility` 之前加一个 `Inspect`。原编译器先满足显式顺序，再按照得到的遍历顺序决定该资源的读写方向。生产者被延后时，`DirectLighting` 可能先于可见性执行，导致逻辑图把读者放到了写者之前。这个问题需要新增节点才触发，不能用它解释未扩展管线中的画面跳变。

[`preserve_dependencies`](../crates/engine-core/src/system_graph.rs)保留已编译计划的共享引用。替换已有实现保留插槽，新增节点时才把原依赖作为前缀复制进新计划。已有生产者关系不能倒转，扩展仍可在两点之间插入工作。相互矛盾的约束会报告带系统名的环。稳定图在每帧录制时直接复用计划。

**临时显存交接。** [图像分配](../crates/engine-render-core/src/gpu_scene/targets.rs)把生命周期不同的目标绑定到同一块显存。读写不同名字的资源也可能互相覆盖。默认管线用 `with_target_reuse` 声明旧产品与下一个可能覆盖它的系统，所有读写者包含后来追加的系统都遵守它。

| 复用区域 | 首先存放 | 后续用途 | 容易遗漏的依赖 |
| --- | --- | --- | --- |
| A | 材质基色 | HDR，再到 LDR | RR 的 `ReconstructionGuides` 必须在 `Atmosphere` 前取出基色 |
| B | 局部与主光合成的原始直接光 | 原始雾、屏幕反射或透射、Bloom | `RelaxAtrous` 在 `FogInject` 前完成。`FogIntegrate` 在反射写图前读完原始雾，反射追踪本身只写信号缓冲 |
| C | 阴影遮罩和两张相互错开的 GTAO 图 | 合成光照 | 阴影与 AO 可以共存，合成写图需要等待两者的消费者 |
| D | 原始间接光 | 积分后的雾 | 漫反射合成读完间接光后，`FogIntegrate` 才能复用 |

这张表约束逻辑录制顺序。GPU 图仍按实际使用的图像、子资源和字节范围[检查存活区间](../crates/engine-render-core/src/rdg/plan.rs)，再由[后端编译](../crates/engine-render-core/src/rdg/lower.rs)插入屏障。修改 `targets.rs` 的物理绑定时需要复核工厂的对应表。扩展如果想在大气之后查看基色，可提前复制所需区域，独立声明复制结果的生命周期。

## 4. 替换实现时要改什么

| 旧用法或需求 | 当前入口 | 保持的约定 |
| --- | --- | --- |
| 三个 `uses_*` 光线开关 | [`RenderSystem::request_resources`](../crates/engine-render-core/src/context.rs) | 按本系统配置累加需求。钩子在 `is_enabled` 之前调用，关闭的分支不要请求资源 |
| 自行对帧号取模，读取 `frame_bufs` | `env.frame_buffers()` | 使用调度器已等待完成的帧槽。上一帧历史和飞行中的帧槽是不同概念 |
| 手工列出表面查询和透明遮挡材质访问 | `env.secondary_reads`、`env.shadow_reads` | 登记实际 BDA 缓冲。独有的历史、可见性输出和间接命令仍由对应节点声明 |
| 读取上代与本代像素历史 | [`PixelHistory::read_pair`](../crates/engine-render-core/src/signals.rs) | 首次分配的上一代地址为零，不能作为有效读者。历史生产者用 `declare` 标出写入 |
| 在四种计算命令间手写分支 | [`DispatchSize::command`](../crates/engine-render-core/src/rdg.rs) | 工作组数或间接参数缓冲与是否读取 TLAS 独立。材质、几何和 VSM 的非零偏移也用同一条命令，检查 4 字节对齐 |
| 新增内建计算着色器 | [`shader_catalog.rs`](../crates/engine-render-core/shader_catalog.rs) | [构建脚本](../crates/engine-render-core/build.rs)生成 SPIR-V 引用与管线字段。光线管线按设备能力创建，图形管线仍需配置深度与光栅状态 |
| 实现新的图像重建 | [重建接口](../crates/engine-render-core/src/reconstruction.rs) | 后处理只交付输入、调度尺寸和回退管线。每个视图一份协商结果，保持颜色、抖动、深度、运动和重置约定 |

`RenderContext` 的帧槽、`GpuSceneCache` 的帧缓冲数组已收回到核心内部。树外实现如果依赖原有字段或三个旧钩子，需要按上表迁移。只通过 `replace` 选择内置实现的场景无需改动。

### 检查器如何减少数据复制

[运行时检查器](../crates/engine-runtime/src/runtime/inspection.rs)处理控制台、选择和遥测。没有 UI 桥时不生成分区摘要。开启后首次、每四帧或区块装卸时从 World 收集数据。驻留表直接用于排除重复的蓝图区块，共享的 `Arc<[ChunkSummaryItem]>` 在刷新之前保持不变。外部构造遥测时可将 `Vec` 用 `.into()` 转成只读切片。

[三缓冲](../crates/engine-jobs/src/triple_buffer.rs)通过 `latest(&mut self)` 换入最近一次发布，`current(&self)` 在绘制期间借用已经持有的槽。生产者连续发布也不能覆盖这个槽。`Sync` 约束保留在读端，避免通过共享引用跨线程访问非 `Sync` 数据。

[分区面板](../crates/engine-ui/src/studio/partition.rs)按坐标放置实际单元。两个孤立区块之间即使有十万行空白，也只创建两个区块控件。横纵坐标各占 32 位，跨度用无符号差计算。列表只完整排序前 120 项，选中状态来自同一份检查快照。极远的点仍可能在有限面板宽度上重叠。若要处理数百万个可见区块，下一步应按视口聚合或分页。

## 5. 哪些耦合值得继续改

| 优先级 | 改动会影响谁 | 建议与验证方法 |
| --- | --- | --- |
| 高 | 设备地址上的记录步长已在编译时检查。位域、通道语义、对齐和生产者是否写满有效范围仍影响消费者 | 继续检查方向历史、镜面路径和可见性标记的读写往返。用无样本、完全遮挡、极亮表面和首次读历史覆盖边界 |
| 中 | [渲染核心](modules/engine-render-core.md)同时管理快照提取、资源池、Vulkan 管线和设备特性 | 先抽出无需 GPU 的快照与信号类型，再按真实的第二后端需求抽取命令。保持目前的 CPU 数据测试和四配置 GPU 对照 |
| 中 | `engine-mover` 从物理包取得查询视图和碰撞结果。角色移动仍由 Mover 求解 | 接入第二套物理后端时，可先提取只读查询接口与子步视图。用同一输入复核接触点、运动平台与角色落点 |
| 低 | 默认工厂使用逻辑通道名，图像位置由核心分配，二者需要同步维护 | 若新增多种目标布局，可从同一份分配描述生成复用约束。保留 GPU 实际区间复核，防止错误的高层声明掩盖覆盖 |

不建议再把光照与降噪器合成一个大系统。它们需要共享运动、接收面和置信度的含义。保持明确的信号接口，可以单独关闭某一层并测量输出。

## 6. 如何复核本次改动

基线为 `fcfc322`。使用同一份 Afterlight 资产和相机路线，Ryzen 7 9700X、RTX 5070、驱动 621.47。Release 带 `dlss` 编译功能，以下常规对照使用原生分辨率、默认抗锯齿。重建后端单独在设备测试中运行。

本节记录结构调整阶段，时间与画面采集早于后续光照算法改动。当前有效配置和各阶段职责见[光照系统装配](lighting/frame.md)。

### 图与设备校验

- 两种构建分别运行 `cargo fmt --all -- --check`、全目标检查、`clippy -D warnings` 和工作区测试。默认配置和全功能配置各 326 项通过，包含重复用例，两组不能相加。全功能配置再串行执行 47 项显式启用的 Release 测试，启用 Vulkan 校验和同步校验。
- 由同一张清单生成 94 个常规计算入口、12 个光追计算入口及 13 个光栅阶段。按生成的符号和文件映射比较，119 项 SPIR-V 的 SHA-256 与基线一致。逐个运行 `spirv-val --target-env vulkan1.3 --scalar-block-layout` 通过。没有改写光照着色公式。
- 第 24 帧的 World 图均为 29 个节点，渲染系统图均为 140 个节点。逻辑边由 857 变为 899，消去 6 条旧边并显式标出 48 条临时目标约束。新增的边中有些已有间接路径。GPU 实际工作数、队列类型及依赖边数量见下表。
- 比较时以工作名和同名出现序号对齐，按缓冲读写者归一化临时编号，忽略时间戳。四组的有效工作与访问集合、GPU 依赖和批次间等待一致。唯一区别是 VSM 的 `ClearVsmWantedBuf` 从 Graphics 批次 0 移到 Graphics 批次 2，由 `VsmMark` 管理。关闭 VSM 时原来被裁掉的清零工作不再录制。

| 模式 | 额外选项 | GPU 有效工作数 | GPU 边 | 提交批次 |
| --- | --- | ---: | ---: | ---: |
| base | 默认 | 150 | 476 | 4 |
| vsm | `--shadows vsm` | 171 | 553 | 4 |
| reuse | `--restir all` | 152 | 484 | 4 |
| bypass | `--restir all --direct clustered --gi ibl --reflections off` | 119 | 340 | 4 |

### 画面

[静帧逐组记录](measurements/module-images.csv)使用 8 位 RGB。`market` 为默认路线 0.716 和 0.17，`neon` 与 `neon2` 为同一[霓虹地砖机位](../scenes/afterlight/cameras/neon-floor.json)，`reuseShot` 和 VSM 各组都在 0.716。平均值和分位数按单通道绝对差计算。`pixels_over_8` 统计至少一个通道差值超过 8 的像素。

- 9 组跨版本静帧的 P99 均为 1。7 组相同预热长度的平均绝对差为 0.021 至 0.072，P99.9 至多为 2。
- VSM 有两组分别预热 88 和 96 帧，平均差约 0.143。按相同帧数重拍后约 0.054。同一版本的 VSM 重拍差约 0.050 至 0.053。霓虹地砖同版本重拍约 0.025。
- 静帧没有逐位相等，个别像素差异依然可见。测量只覆盖给定机位。检查局部亮度和跳变时，按[连续帧实验](lighting/validation.md)分开固定相机与冻结模拟。

### 吞吐

[原始运行记录](measurements/module-throughput.csv)每次测 1,200 帧，不启用 GPU 分项计时、显存报告或流送审计。每组先运行旧、新、新、旧。默认和 VSM 再运行新、旧、旧、新。表中单位为毫秒，取每次整段运行平均帧时的中位数。原日志保留两位小数，偶数个样本的中位数可能出现第三位。

| 模式 | 每版次数 | 旧版中位数 | 新版中位数 | 旧版范围 | 新版范围 |
| --- | ---: | ---: | ---: | ---: | ---: |
| base | 4 | 10.495 | 10.465 | 10.42–10.53 | 10.39–10.61 |
| vsm | 4 | 12.465 | 12.440 | 12.29–12.49 | 12.43–12.46 |
| reuse | 2 | 10.495 | 10.445 | 10.47–10.52 | 10.41–10.48 |
| bypass | 2 | 7.200 | 7.245 | 7.20–7.20 | 7.20–7.29 |

在这台机器与这条路线下，默认模式的差值小于组内波动。没有证据把结构清理解释为稳定的帧率提升。离屏基准不会测到 GPUI 绘制和用户点击的开销。GPU 分项需另开一次采集，见[计时方法](rendering.md#查看某个-pass-跑在哪个队列)。

### 可复现命令

在仓库根目录执行。构建需要本机 Vulkan、Slang 和工程要求的资产环境，外部重建的条件见[重建手册](lighting/reconstruction.md)。其余三组在 `@sceneArgs` 后分别追加上表的选项，并使用不同输出目录。

```powershell
cargo metadata --locked --no-deps --format-version 1
cargo tree -p engine-uaf --edges normal
cargo test --locked --workspace --all-features
cargo clippy --workspace --all-targets --all-features --locked -- -D warnings
$env:VK_INSTANCE_LAYERS = 'VK_LAYER_KHRONOS_validation'
$env:VK_LAYER_VALIDATE_SYNC = '1'
cargo test --workspace --release --all-features --locked --no-fail-fast -- --ignored --nocapture --test-threads=1
```

性能复测在未启用校验层的新终端中执行。

```powershell
cargo build --release --locked -p citadel-studio --features dlss
$exe = './target/release/citadel-studio.exe'
$sceneArgs = @('--scene', 'afterlight', '--hour', '20.65', '--npcs', '48', '--particles', 'off', '--width', '1280', '--height', '720')
& $exe @sceneArgs --system-graphs target/review/base --graph-frame 24
& $exe @sceneArgs --benchmark 1200
& $exe @sceneArgs --at 0.716 --at 0.17 --shots target/review/market
& $exe @sceneArgs --camera scenes/afterlight/cameras/neon-floor.json --at 0 --shots target/review/neon
& $exe @sceneArgs --shadows vsm --at 0.716 --shots target/review/vsm
```
