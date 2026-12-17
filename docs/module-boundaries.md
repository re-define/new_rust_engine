# 模块边界与扩展方法

[项目首页](../README.md) · [全部模块](modules.md) · [一帧的生命周期](architecture.md) · [查看执行图](system-graphs.md) · [光照装配](lighting/frame.md)

要给街区加一盏会跟车移动的灯，应当改场景、World、渲染还是 RHI？先问哪一层知道车应该去哪里。Afterlight 已经有一个例子。[列车系统](../scenes/afterlight/src/lib.rs#L214) 保存车厢与灯具的相对位置，向 World 提交变换。[光源提取](../crates/engine-render-core/src/snapshot/extract/lights.rs) 读出变化，[光照系统](modules/render-lighting.md) 在需要处重新评估光照。只改路线，无需让着色器知道列车的存在。

判断改动范围时，分别看下面三种关系。一个包能单独编译，只说明其中一种关系成立。

| 关系 | 问题 | 用什么核对 |
| --- | --- | --- |
| 编译依赖 | 这段代码必须引入哪些类型与实现 | 各包的 `Cargo.toml`、[工作区边界测试](../crates/engine-runtime/tests/module_boundaries.rs) |
| 数据依赖 | 谁写入、何时提交、消费者在哪一次更新能看见 | [World 系统图](../crates/engine-runtime/src/runtime/graph.rs)、[渲染装配](../crates/engine-runtime/src/render_systems.rs)、[GPU 访问计划](../crates/engine-render-core/src/rdg/plan.rs) |
| 表示和寿命 | 两侧是否同意单位、编码、身份、有效期和回退行为 | [运动契约](../crates/engine-core/src/motion.rs)、[光照信号](../crates/engine-render-core/src/signals.rs)、[历史判断](../crates/engine-render-core/src/history.rs)、[提交校验](../crates/engine-rhi-vulkan/src/validation/frame.rs) |

## 哪些决定放在哪一层

| 如果要改 | 默认归属 | 下游应当知道什么 |
| --- | --- | --- |
| 店铺摆放、列车路线、角色去哪、天色怎样变化 | [场景](modules/scene-afterlight.md) | 放置、意图、变换、资源与灯光组件 |
| 游戏帧怎样分步、执行者何时交接 | [时钟和依赖](modules/engine-core.md) 与 [运行时](modules/engine-runtime.md) | 帧号、步计划、提交边界和结果来源 |
| 一格数据何时进入、迁移、休眠或卸载 | [World](modules/engine-world.md) | 有效实体、组件变化、区域和表示选择 |
| 查询支撑、驱动角色、计算刚体、修正姿态 | [物理](modules/engine-physics.md)、[Mover](modules/engine-mover.md)、[动画](modules/engine-uaf.md) | 各自有权写回的状态与事件 |
| 资源版本、快照列、共享表、GPU 工作编译 | [资源](modules/engine-assets.md) 与 [渲染核心](modules/engine-render-core.md) | 可消费的快照、表槽和资源访问 |
| 一个像素怎样着色、何时复用历史 | 各个 [渲染功能包](rendering.md) | 命名信号、读写范围和有效性 |
| 命令在哪里执行、何时完成、什么时候可释放 | [Vulkan RHI](modules/engine-rhi-vulkan.md) | 提交结果、时间线和观察记录 |
| 怎样选择场景、注入后端、操作和诊断 | [应用](modules/citadel-studio.md)、[界面](modules/engine-ui.md) 与 [遥测](modules/engine-telemetry.md) | 配置请求、输入和带来源帧的结果 |

当前的 [依赖检查](../crates/engine-runtime/tests/module_boundaries.rs#L24) 读取 Cargo 元数据里的普通依赖。引擎和渲染包不能反过来导入场景。World 存储无需引入物理、动画、移动或渲染执行器。渲染功能包不能相互导入，渲染核心也不直接导入具体功能包。默认装配集中在运行时。

界面在工作区内只直接依赖遥测。UAF 的普通依赖没有 Mover 与物理，集成测试仍可接入二者。测试依赖用于验证跨包协作。可选功能则决定一次具体构建是否真的编译某条边。判断发布依赖时可用 `cargo tree -e normal` 对照声明。

## 为什么移动可以选动画，动画又能读取移动结果

```mermaid
sequenceDiagram
  participant C as 场景行为
  participant M as Mover
  participant Q as 同步查询
  participant A as 动画图
  participant R as 运行时
  C->>M: 提供移动与翻越意图
  M->>Q: 测正面、顶面与落点
  Q-->>M: 支撑对象和接触位置
  M->>A: 请求匹配动作
  A->>M: 候选根轨迹交给准入回调
  M->>Q: 分段扫掠验证整条路径
  M-->>A: 接受或拒绝候选
  A-->>M: 给出通过检查的片段与相位采样
  M-->>R: 返回实际位移与动作事件
  R->>A: 提交已执行的根增量与接触目标
```

上图是运行时调用关系。[TraversalMotion](../crates/engine-core/src/motion.rs#L65) 放在共享契约层，[Mover](../crates/engine-mover/src/traversal.rs#L39) 接口只要求能够选动作和按相位采样。[动画图](../crates/engine-uaf/src/traversal.rs#L214) 按代价给出候选，由移动端回调验证。两边可以互相传递结果，无需引入对方的整套执行代码。

这里仍有具体约束。采样返回从起点算起的累计位移，脚底使用世界坐标，手脚接触点要转换到显示根的局部空间。若把累计位移当作每步增量，角色会越走越远。当前 [控制器作业](../crates/engine-runtime/src/runtime.rs#L205) 仍取具体的动画图并转成接口。引入另一套选片器时，既要满足契约，也要改装配端的来源。

## 一个渲染功能可以替换到什么程度

先找 [默认装配函数](../crates/engine-runtime/src/render_systems.rs#L5)。它将几何、材质、阴影、光照、滤波、效果和后处理的节点穿插组合。一个包可以提供多个系统，同一系统也能按实际层数产生多次 GPU 派发。应用通过 [EngineConfig.pipeline](../crates/engine-runtime/src/runtime.rs#L49) 选择整张图。

- **替换已有实现。** [replace](../crates/engine-render-core/src/systems.rs#L236) 按名字替换功能节点，保留原来的读写声明和位置。输入、输出以及关闭功能时的可读结果都应继续满足下游。帧边界和上传节点不能用这条接口替换。
- **加入新节点。** [add](../crates/engine-render-core/src/systems.rs#L220) 接收新的系统声明，约束在 `BindTargets` 与 `FrameOutput` 之间。若读写集合变化，应重新描述依赖。默认图用 [preserve_dependencies](../crates/engine-core/src/system_graph.rs#L309) 固定已成立的生产关系。允许把诊断节点插在选灯和可见性测试之间，不允许让消费方反过来先于生产方。
- **改变资源布局。** 在逻辑图里让诊断节点晚一点读，不一定还能读到旧内容。[with_target_reuse](../crates/engine-render-core/src/systems.rs#L211) 限制读者必须早于下一位复用者。比如默认布局中，读取 `Direct` 的工作必须在 `FogInject` 之前结束。若确实需要更晚观察，先把结果复制到独立资源，并让 GPU 图知道复制和消费的关系。

### 先合并需求，再判断能否执行

[RenderSystem](../crates/engine-render-core/src/context.rs#L323) 给出请求资源、判断是否启用和录制工作的入口。[InstanceSync 后的请求收集](../crates/engine-render-core/src/systems.rs#L359) 先遍历已注册的功能，合并各自按配置提出的需求，解析设备能力，再由后续录制阶段判断实际资源是否可用。只在 `is_enabled` 中检查资源、没有在 `request_resources` 申请它，可能让节点永远等不到所需输入。

例如 GI 和反射都能使用 [表面缓存](lighting/world-cache.md)。[lighting_cache](../crates/engine-render-core/src/context.rs#L311) 同时请求表面查询、遮挡物修订和漫反射出射量。只关掉 GI，反射仍可能需要这些资源。相机灯网格与世界灯网格同样有不同的使用者。一个消费者无需读取另一个功能的配置来猜它会不会工作。

### 谁决定信号的内存布局

以直接光为例。[lighting_stride](../crates/engine-render-core/src/layout.rs#L86) 规定记录步长。[分配端](../crates/render-lighting/src/direct.rs#L324) 用它计算缓冲长度，[构建脚本](../crates/engine-render-core/build.rs#L205) 将同一常量导出给着色器。[DirectSignal](../shaders/direct_signal.slang#L7) 的大小断言能发现 CPU 认为的记录长度与着色器不符，否则第二个像素就可能从错误位置开始读。

大小相等仍可能读错。交换漫反射与镜面分量、改变置信度的含义、把“光源被挡住的有效黑样本”记成“本次没有样本”，编译器都未必能发现。前者应该让历史响应阴影，后者可能需要邻域补充。改记录时应同时读 [写入方](../shaders/lighting_direct.slang)、[读取方](../shaders/direct_denoise.slang) 和 [滤波说明](lighting/direct-filter.md)。

### 修改一个开关，应该保留哪些历史

[历史比较](../crates/engine-render-core/src/history.rs#L94) 对有效视图逐项比较主光、直接光、间接光、反射和最终显示的依赖。改变直接光估计器时，直接光历史需要重新积累，探针历史未必需要重置。切换缓存层时，要看某一路实际是否读取它。镜头切换、投影变化、骨架重绑又有各自的重置路径。通过全局检查后，像素级重投影还会继续验证接收面和遮挡变化。

因此增加一个新的采样开关时，先明确它只改变选取样本的机会，还是改变了输出所代表的量。前者可以考虑复用，后者需要有针对性的失效规则。即使当前帧看起来正确，仍要检查第一次开启、连续使用、关闭和重新开启四个时刻。

## 还存在哪些耦合

| 现有约束 | 在什么情况下值得再拆 | 拆分后需要证明什么 |
| --- | --- | --- |
| Mover 使用 [物理包](modules/engine-physics.md) 的查询接口和子步视图 | 需要支持第二套查询后端 | 相同扫掠下命中比例、平台运动和落点一致 |
| 渲染核心同时理解 World 提取、GPU 资源和 Vulkan 执行 | 需要无设备的提取工具或另一图形后端 | 快照身份、运动历史和命令依赖不随实现改变 |
| 默认装配的逻辑复用关系与 [实际目标布局](../crates/engine-render-core/src/gpu_scene/targets.rs) 分别维护 | 需要支持多套临时目标布局 | 各布局中旧资源的末次读取都早于重叠范围的新写入 |
| 多个光照包共享设备地址、信号编码、坐标和历史版本 | 改变压缩格式或接入新的滤波器 | 记录步长、写入范围、无效值、切镜头和局部失效都符合约定 |
| 场景通过已注册的 Rust 构建器提供行为 | 希望仅分发数据就支持全新玩法 | 数据能完整表达新行为，或另有版本明确的加载接口 |

这些约束的代价取决于改动。换一件衣服只需要资产与部件绑定，新增一套骨架会涉及关节映射、历史失效和蒙皮切片。把两种改动混在一起，就很难判断哪个接口真的需要抽象。

## 如何复核一次扩展

先跑 [依赖检查](../crates/engine-runtime/tests/module_boundaries.rs) 和 [装配测试](../crates/engine-runtime/src/render_systems/tests.rs#L209)。后者还验证别名寿命、固定节点和逻辑输入。再用 [GPU 图测试](../crates/engine-render-core/src/rdg/tests.rs#L494) 检查实际资源。逻辑图合法并不能证明着色器访问全部写对。

```powershell
cargo test --locked -p engine-runtime --test module_boundaries
cargo test --locked -p engine-runtime render_systems
cargo test --locked -p engine-render-core rdg
cargo tree --locked -p engine-ui -e normal --depth 1
cargo tree --locked -p engine-uaf -e normal --depth 1
```

在具备 Vulkan 与 Afterlight 资产的环境里，继续运行 [独立缓存消费者](../apps/citadel-studio/src/capture/tests/optics/lights.rs#L651) 和 [直接光切换与探针历史](../apps/citadel-studio/src/capture/tests/optics/lights.rs#L879)。它们检查实际提交和历史变化，能发现功能开关引起的错误资源需求。

```powershell
cargo test --release --locked -p citadel-studio independent_cache_consumers -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio changing_direct_sampling_preserves -- --ignored --test-threads=1
```

复核早期模块拆分时，可以查 [当时的测量条件](https://github.com/re-define/new_rust_engine/blob/20be70851e8a8191fdd21369aaf960fa1d588fc1/docs/module-boundaries.md#6-如何复核本次改动)、[吞吐记录](measurements/module-throughput.csv)、[图像对照](measurements/module-images.csv)、[GPU 分项](measurements/module-lighting-gpu.csv) 与 [旧配置记录](measurements/module-lighting-modes.csv)。这些数据对应当时的算法版本。当前功能的检查入口见 [Studio 手册](modules/citadel-studio.md)。
