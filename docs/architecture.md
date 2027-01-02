# 系统架构与单帧交接

从一帧的输入追到输出，可以分清三类所有权。世界拥有实体和驻留状态。渲染端拥有设备资源及其完成时间线。交互宿主拥有窗口、输入与场景音频。计算池和 I/O 池按职责复用，跨线程交换快照、命令与回执。

| 要解决的问题 | 生产者与消费者 | 何时可见或可回收 |
| --- | --- | --- |
| 大区块进入视野 | I/O 工作者 → 分帧构建 → 世界 | 解码完成仍不可查询，在整区发布时写入位置索引与变更刻度 |
| 活跃角色跨区 | 移动和物理写入 → 迁移屏障 → 提取 | 同一实体只处理最新位置。满池可沿运行时路径搬移或轮转，空块在修复尾行索引后归还 |
| 场景事件到点 | 游戏时钟 → 时间线 → 世界消息 → 播放工作线程 | 只在推进帧派发，每个订阅者独立推进游标 |
| 画面与 HUD | 提取器 → 只读快照 → 渲染系统 → 后处理 | 快照交接后仿真不能改写。设备完成最后一次使用后才能复用 GPU 槽 |
| 控制台操作 | 工作台 → 类型化命令 → 宿主或运行时 | 接收者验证意图。UI 从最新遥测读取处理结果 |

详细字段见[接口契约](contracts-and-interfaces.md)，布局和格式见[数据结构与 ABI](data-structures-and-abi.md)，按包定位见[手册目录](README.md)。

## 六层依赖与包的职责

从基础设施（0）向上，资产与仿真领域（1）不接触设备。渲染接口、图和后端（2）提供执行能力。渲染特性（3）通过黑板和资源声明协作，禁止横向引用。仿真、总装与工具（4）负责装配。项目、场景和可执行入口（5）选择内容。

层级只说明职责。合法依赖、构建依赖、可选特性与原生 SDK 例外见[边界契约](contracts-and-interfaces.md#5-本地依赖边界与源码检查)。[自动检查](../crates/engine-runtime/tests/module_boundaries.rs)对照离线 Cargo 元数据和源码。按包定位使用[六层模块目录](README.md#六层模块目录)。

## 两种交互宿主

[Studio](modules/citadel-studio.md)装配 GPUI、工具面板和内置场景注册表，也可以禁用 `ui` 只运行离线工具。[独立宿主](modules/engine-player.md)只创建一个 Win32 窗口。二者都把 HWND 交给输入模块，让渲染运行时管理交换链。关闭时先停止游戏循环并等待设备收尾，窗口线程最后销毁窗口。

独立应用的游戏库实现 [GameProject](../crates/engine-sim/src/game.rs)。入口把泛型参数传给 `engine_player::run`。清单选择匹配的逻辑和场景，注册表创建世界，系统与提取器由项目安装。流送改变行位置和激活集合，玩法只保存有代次的实体标识。项目在 `PreMovement` 将动作表转成按住状态和按下边缘，可为角色注册[固定步移动策略](modules/engine-mover.md#项目移动策略)。[跑酷移动](modules/engine-parkour.md)独立于场景和窗口，按角色选用。策略状态随 Mover 一起迁移和回滚，最终位移经过物理扫掠，UAF 消费实际运动并产生骨骼姿态。时钟、资产闭包和版本责任见[跨模块契约](contracts-and-interfaces.md)。

开发时从项目和源资产目录加载。发布时从同一个 CPU 世界生成区块、静态渲染目录和几何纹理归档，重新打开暂存目录验证后一次性发布。运行时按 EXE 所在目录定位只读数据。[归档目录](modules/engine-assets.md)分离已发布文件和可写缓存，用户目录不可写时允许只读启动。操作命令集中在[开发与导出](game-projects.md)。

[场景音频](modules/engine-audio.md)沿独立路径输出。`engine-sim` 将游戏时间命中的事件写入世界消息。交互宿主在帧末读取，已登记音频的场景独占一个播放控制线程，Kira 管理设备回调及长音频解码。关停时先断开该场景的命令通道并等待控制线程退出。

## 一帧如何在线程之间交接

交互模式由窗口（UI）、游戏（GT）、物理（PT）、渲染（RT）、RHI 五条主线程协作；GT 与 RT 共享统一的引擎级 `WorkerPool`，后台磁盘读取与解压进入 `IoPool`。无头模式省去 GPUI 窗口线程；资产预览按需使用独立工作线程。GPU 同时在途帧数上限 `MAX_FRAMES_IN_FLIGHT = 2`。

```mermaid
sequenceDiagram
    participant UI as UI Thread (GPUI / Win32)
    participant GT as Game Thread + shared WorkerPool
    participant PT as Physics Thread (Rapier3D)
    participant RT as Render Thread + shared WorkerPool
    participant RHI as RHI Thread (Vulkan 3-Queue)
    participant IO as IoPool (Async Disk Read/LZ4)
    participant AU as 可选的场景音频线程

    UI->>GT: engine-input 交换原生鼠标与键盘队列，Studio 另发类型化命令
    Note over GT: 每帧读取 XInput 并合并动作，按需输出震动
    IO-->>GT: .wcell 的 CellRows 与逻辑载荷字节数
    PT-->>GT: bounded(1) 回收 Frame N-1 PhysicsOutputBuffer
    Note over GT: WorldStreaming -> SceneQuery -> 并行 NpcMover<br/>-> 并行 UAF 动画 VM -> PhysicalPose
    GT->>PT: bounded(1) 提交 Frame N PhysicsInputBuffer
    par 物理后台步进 || 主线程后半帧并发
        Note over PT: Rapier FIXED_DT 子步求解 & 关节投影
    and
        Note over GT: AnimationPostPhysics -> BoneSockets<br/>-> Migration -> ExtractSnapshot
    end
    GT->>RT: bounded(1) 移交不可变 RenderSnapshot，含可选 HUD
    IO-->>RT: 已解码 .ndag 几何页 & .vtex SVT 瓦片
    Note over RT: GPUScene 脏槽同步 -> RayScene 构建<br/>-> RenderSystemGraph -> engine-rdg 四阶段编译<br/>-> WorkerPool 并行录制 Secondary CB
    RT->>RHI: RhiFramePacket (target_tl = N)
    Note over RHI: Sync2 屏障折叠 -> Graphics / AsyncCompute / Transfer<br/>4-Timeline 提交 -> Present -> 时间线延迟回收
    RT-->>GT: 上一提交的指标或当前同步读回
    GT-->>UI: 按订阅组装并发布三缓冲 TelemetrySnapshot
    opt 已启用场景音频
        GT->>AU: 独立游标读取本帧事件和暂停状态
        Note over AU: 加载流、混音控制、停止与回收
    end
```

### 并发与关停

- GT 的运动、动画与 RT 的录制共享[计算池](modules/engine-jobs.md)。不要在工作线程阻塞等待同池任务。I/O 单独按字节限流，不能用计算任务数估算读入量。
- GT 与[物理](../crates/engine-physics/src/thread.rs)、[渲染](../crates/engine-runtime/src/render_thread/connection.rs)线程分别用容量为 1 的命令和回执通道。[RHI 通道](../crates/engine-rhi-vulkan/src/rhi_thread.rs)还收控制消息。实际在途上限取决于帧槽和设备时间线。
- 窗口过程短暂加锁交换[输入队列](modules/engine-input.md)，在锁外分发。控制台与视口由焦点隔离。关停先通知游戏循环，等交换链释放与桥接断开后再销毁 HWND。RHI 有独立退出通知，错误退出也能唤醒等待方。

## 从仿真到显示的执行顺序

### 游戏线程

[默认节点](../crates/engine-sim/src/graph/builtin.rs)定义前后依赖。玩法系统在 [Schedule](modules/engine-world.md) 中注册，宿主只提交动作和时钟。

1. 回收上一帧的物理结果，更新动态查询分区。按流送源推进区块驻留和程序化散布。严格碰撞需求可接管在途请求与部分构建。
2. 按物理、动画、移动和 AI 的独立激活范围筛选代理。低频角色分桶错峰，休眠角色由空间候选或事件唤醒。蒙皮需求归属[姿态来源实体](modules/engine-sim.md)，骨架绑定按有效关节集复用。[UAF](modules/engine-uaf.md)在动画时钟更新后按需生成姿态。
3. 从静态、动态分区建立只读查询视图。[Mover](modules/engine-mover.md)在固定步内处理平台跟随、模式转换与碰撞响应。[UAF](modules/engine-uaf.md)根据实际位移更新时钟、动作和事件。[展示任务](modules/engine-sim.md)按动作库、骨架和关节需求分组。虚拟机复用[稳定执行计划](modules/engine-uaf.md#执行计划与缓存寿命)，按需采样混合后计算矩阵。符合条件的远景角色可共享同相位蒙皮切片。
4. 提交本帧物理输入，与物理后台求解并行完成姿态融合和插槽传播。迁移屏障合并最新位置，随后[提取器](modules/engine-sim.md)构建不可变快照。静态页租约覆盖帧交接，HLOD 切换还要等待 GPU 驻留反馈。

### 渲染与设备线程

[默认渲染图](../crates/engine-runtime/src/render_systems.rs)按生产者和消费者装配，实际执行还受配置、设备能力和图裁剪影响。

1. [渲染内核](modules/engine-render-core.md)同步变更槽、几何页和纹理瓦片，按需准备射线场景。地表 RVT 更新先于读取它的光栅和细分。可见性决定材质分桶与表面求值。
2. 阴影和环境结果供直接光与间接光使用。先滤阴影，再滤漫反射与镜面历史。[反射](modules/render-effects.md)默认先查屏幕空间，硬件可用时补查。表面合成后准备重构辅助数据，接入大气和粒子。
3. [后处理](modules/render-post.md)执行原生时域抗锯齿或外部重构，再做曝光、泛光、色调映射和调试输出。HUD 在重构之后叠加，不进入曝光或时域历史。
4. [RDG](modules/engine-rdg.md)根据有效读写裁剪、跨队列调度、安排瞬态别名、生成屏障并录制帧包。别名要求因果顺序互斥，重排不能改写已录制的地址。
5. [Vulkan 提交线程](modules/engine-rhi-vulkan.md)合并兼容屏障并提交、呈现。中途分叉用单独的时间线，仅最后的图形批次发出本帧完成信号。对象、描述符和上传区按已完成的时间线退役。

## 三个容易混淆的时刻

- **读完与可查询**　异步票据完成后，`ready_bytes` 继续包含分帧构建的原始载荷。撤销请求时同时退还预留句柄、隐藏块与临时列页。只有发布后的实体才参与一般查询。
- **跨区与改变组件**　蓝图行第一次离开源区块时迁出区块组件页。此后仅改变空间行与索引，跨区本身不应触发新的原型搬迁。组件增删仍可能改变原型。
- **事件到期与听见声音**　到期由游戏时间确定。设备播放还要经过命令队列、解码和硬件缓冲。`audio status` 可区分时间未到、无设备和解码错误。

## 仿真调度与投影

[世界调度图](../crates/engine-sim/src/graph.rs)先校验 ECS 计划，再按已编译的非空阶段缓存当帧批次。插件变更、阶段移动或图约束变化会触发重新绑定。没有系统的阶段仍保留在顺序图中，执行时略过，不跨越原有屏障合并任务。固定步逐步提交，渲染提取位于跨区迁移之后。

[增量投影](contracts-and-interfaces.md)由消费者各自持有游标。[快照](render-snapshot.md)只共享已封存的静态列，同帧多个视口按自己的相机计算动态可见性。旧快照对共享页的引用在渲染线程读完后解除。CPU 回收容量由玩家报告的 `snapshot_buffer_bytes` 记录，不计共享页、插件包或设备内存。

## 已知边界与排障

| 现象 | 先查 | 仍需区分 |
| --- | --- | --- |
| 跨区重复、失踪或恢复错位 | [世界](modules/engine-world.md)中的实体代次、蓝图源槽、当前位置和晋升索引，再核对激活域、碰撞与渲染页 | 尾行回填会改变物理行号。休眠重访会产生新句柄 |
| 内存高或集中退场卡顿 | 分开测在途载荷、隐藏列、稀疏叶、活跃块与缓存。检查共享父级的反向关系及钩子 | 不同区块和归属不能共享尾行。槽表和分配器可能保留峰值。存档预检、最终发布和解除关系仍有逐行成本，见[测量](validation.md) |
| 音效重复或串场 | 游戏秒 → 时间线票据 → 订阅游标 → 声部 → 设备 | 暂停不补发墙钟时间。换场景清理混音器，换设备后可能需重载 |
| 画质或显存异常 | 固定机位、时钟、缓存和后端，对照快照、绑定、图顺序与[画质记录](validation.md) | 纯 KHR 为不同活跃蒙皮姿态保留独立 BLAS。[驻留高树](modules/engine-render-core.md#数据流与生命周期)按网格和风相位共享姿态，低矮植被沿用静态 BLAS。对照 PTLAS 时记录脏分区、GI 失效及阴影射线量 |
| 跨帧资源串用 | 交换链、视口历史、图像所有者与完成时间线 | 裸槽号不能识别旧持有者。辅助视口有隔离测试，`record_secondary_viewport` 尚未接入常用宿主 |
| 输入或 HUD 受限 | [设备输入](modules/engine-input.md)、[HUD](modules/engine-hud.md)与[发布验收](game-projects.md#发布验收) | 原生后端面向 Win32/XInput，摇杆、扳机、热插拔与振动还需物理设备。HUD 采用位图字形，不支持复杂文本排版 |
