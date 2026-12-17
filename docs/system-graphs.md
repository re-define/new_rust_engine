# 双 ECS 的执行与调试

[帧生命周期](architecture.md) · [导出图的逐项检查](operations.md#核对系统图) · [World 的存储与流送](world-ecs.md) · [渲染与资源池](rendering.md) · [当前场景实测](afterlight.md)

一个场景有两张可执行的系统图。World ECS 决定本帧的世界状态，渲染 ECS 接收有帧号的只读 `RenderSnapshot`，将其中的组件列、资源池和当前视图编译成 `RhiFramePacket`。可以单独运行 World 测试，也可以替换一个光照节点而保留场景和物理代码。

```mermaid
flowchart LR
    Package[场景包与运行时输入] --> World[World 系统图]
    Cells[分区 IO 与暂存页] -->|完整发布| World
    Solver[物理线程] -->|最近完成的动态位姿与事件| World
    World -->|本帧物理输入| Solver
    World -->|RenderSnapshot 含实体列与静态页引用| Render[渲染系统图]
    Assets[资源注册表] --> World
    Assets --> Render
    Render -->|具体读写与命令| GPU[逐帧 GPU 系统图]
    GPU -->|RhiFramePacket| RHI[Vulkan 队列]
    RHI -->|槽位完成后的反馈| Render
```

GPU 图是本帧渲染图展开后的执行计划。它保留实际发生的绘制、调度、拷贝和加速结构构建。Vulkan 的屏障、时间线、命令缓冲区和资源寿命由后端负责。两张图通过快照交接，渲染线程没有 `&mut World`，物理线程也不写 ECS 列。

## 直接查看运行中的图

在仓库根目录执行以下命令。每次使用各自的输出目录，后一次采集会覆盖同名文件。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --system-graphs target/graphs/auto --graph-frame 12
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --shadows vsm --system-graphs target/graphs/vsm
Invoke-Item target/graphs/auto/systems.html
```

`--graph-frame` 从 1 开始，默认 12。相机固定在巡游起点，时间以 1/60 秒前进。采集前排空之前的帧，目标帧开启一次 Overlap 计时，等到 CPU 图和相同帧号的 GPU 回读都到达再导出。普通运行无需构造图的字符串、HTML 或 JSON。用 `--benchmark` 测稳态性能，采集时的等待会影响帧时间。

| 文件 | 应该查看的内容 |
| --- | --- |
| `world.json` | 世界任务、组件系统及阶段提交点。`nodes` 给出读写、层级、批次与线程，`edges` 的两端是数组下标。`metadata.component_pages` 包含常驻页、单元页、空闲缓存页和活跃行数 |
| `render.json` | `systems` 是逻辑节点，`gpu` 是按实际资源生成的图，`batches` 是编译的队列和等待，`rhi` 是设备实测。传输提交有独立记录。导出前逐批检查队列和等待关系 |
| `systems.html` | 内嵌两份数据，可离线打开。搜索系统或资源，选择节点查看直接上下游、读写和子调度。点击 GPU 批次进入 RHI 队列，再从指令返回 GPU 图 |

例如查 `MegaLightsGenerate → MegaLightsVisibility → DirectLighting`。生成阶段读取法线、运动和灯光网格，可见性阶段读取间接命令头与可选 TLAS，着色阶段读取已测样本和主光阴影。比较 `FilterLightVisibility → TemporalDirect → SpatialDirect` 和实际的 Vulkan 批次，联合重建会跳过后两个阶段。切到 VSM 时，`VsmMark → VsmAllocate` 提供接收区和脏页。聚簇路径沿 `ShadowCull → ShadowCheck → ShadowRetry → ShadowCheckRetry` 检查重试，普通索引网格走 `IndexedShadowCull`。两条路径写入的深度最终交给 `VsmResolve`。启用“显示未执行项”可看到被裁剪的分支。

`skipped` 可表示空 World 阶段、关闭的逻辑系统或被裁剪的 GPU 工作。`level` 是依赖深度。`batch` 是实际编排的执行组。只看层级无法推断并发。`next_frame` 标记跨帧反馈，它不参加帧内拓扑排序。GPU 区间允许重叠，不能把各项直接相加当作整帧耗时。

两个 JSON 的 `metadata.time` 包含帧末游戏时间、整步数、末步、插值权重、丢弃时间和两对来源。`query_frame/query_step` 对应本帧同步查询，`simulation_frame/simulation_step` 对应已完成的动态求解，后者首次可能为空。参阅[引擎时钟](engine-time.md)。

`render.json` 的 `memory.frame` 与当前系统图同帧。`feedback_frame` 来自退役帧槽，`rhi_sample_frame` 来自 CPU 侧最近一次 RHI 提交统计，`heap_sample_frame` 标明驱动查询时点。GPU Pass 时间戳另按当前目标帧收齐。`memory.after_flush` 单独保留清空在飞工作后的具名分配清单。打开渲染 ECS 或 GPU 系统视图，未选节点时在侧栏展开内存分类和块列表。详见[GPU 内存诊断](gpu-memory.md)。

### 从同一个区块追到三个执行结果

- World 中查 `WorldStreaming → StreamingCommit → AgentActivity → PreSimulation → FixedSimulation → PhysicsBindings`。装配先于活动选择，查询发生在绑定之后。活动域和组件读写集分别控制可处理的行和任务依赖。
- 渲染中从 [`StaticFrame`](streaming.md#一块数据从-cpu-到-gpu-的变化) 追踪原始页、聚合页和预热页。预热只申请资源。用 `--stream-report` 的实际切换记录核对图，不能根据实体数推算绘制数。
- 图给出执行顺序和资源依赖。[Trace](infrastructure.md#trace-的读取顺序) 补充线程时间和每个队列的实际用时，`--resource-report` 则记录释放次序与非法使用。用于对图的测试见[分区验收](partition-validation.md)。

## 依赖如何形成

[公共图实现](../crates/engine-core/src/system_graph.rs)把系统编号映射为紧凑下标。命名层先检查 `before`、`after` 和生命周期边界，稳定拓扑排序后按访问历史加入数据依赖。读跟随上一个写，写等待上一个写和中间所有读，两个只读者可并行。重名、未知系统和环会在验证阶段报错。图结构不变时复用执行计划。

| 层次 | 访问描述 | 执行约束 |
| --- | --- | --- |
| World 命名系统 | `SystemSpec` 的逻辑资源名及前后置系统名 | 引擎入口独占所需运行时，连续的已声明场景任务按依赖分批，共享只读 World。每批按声明顺序提交自己的命令 |
| World 类型系统 | 回调签名给出组件和资源的 `TypeId`，分成两个命名空间 | 阶段固定。读写冲突按注册顺序定向，`after` 补充约束。独占回调形成边界。按波次、系统、页顺序合并命令，阶段末统一提交 |
| 渲染命名系统 | `SystemSpec` 描述帧产物及资源，`is_enabled` 选择当帧路径 | 渲染线程按计划录制，二级命令可由工作池录制。生产端通过类型化黑板共享资源 |
| GPU 系统 | 图像与 mip、缓冲区、加速结构、队列偏好、外部输出 | 每帧根据实际数据编译，沿输出反向裁剪，检查别名，划分队列批次，生成屏障与信号量等待 |

命名资源可以是相机、上一帧历史等外部输入。调度器不会猜测任意字符串代表的 Rust 类型，也不会检查回调内部读取了哪些字段。新插件应明确写出全部输入、命令目标和必要的前后置约束。若依赖后注册的生产者，应写 `after`。省略读写声明的场景回调串行运行。类型化回调更适合大量实体的组件更新。

### 何时并行运行场景任务

[World 调度器](../crates/engine-runtime/src/runtime/graph.rs)先把同一段中的命名场景任务排进依赖允许的最早批次。每批任务独立读取相同的 World，批内提交始终按声明顺序进行。只有执行位置随实测代价调整。

设所有回调耗时之和为 `T`，最长回调为 `L`，工作线程数为 `P`。理想并行时间至少为 `max(L, T/P)`。调度器将理论上可节省的时间与实际并行时长超过该下限的部分比较。后者包括唤醒、调度和负载不均。单线程直接在游戏线程执行。多线程先采样三次，以近期加权平均值和不同的进入、退出阈值减少反复切换，每 64 次重新采样。回调必须允许被不同线程调用，不能依赖特定线程的状态。

导出的 `queue` 反映本帧执行位置。`batch` 相同表示共享同一读视图和提交点。基准中的 `Named scene systems` 包含整批调度及命令提交的墙钟时间。`Streaming + ECS + bodies` 则包含分区、模拟前的类型化作业、角色激活和物理绑定。两者都已计入游戏线程总时间。

## 扩展 World 图

场景可在收到碰撞事件后更新受击标记，并在本帧流送前提交。要主动检查环境，可在 `Phase::PreMovement` 从 `SceneQueries::spatial()` 借用本帧只读查询。

```rust
use engine_runtime::{PhysicsFeedback, SystemSpec, scene::SceneBuilder};

struct ImpactMeter(f32);

fn register(scene: &mut SceneBuilder<'_>) {
    scene.world_graph().add(
        SystemSpec::new("ReadImpacts")
            .after(&["PostPhysics"])
            .before(&["PreStreaming"])
            .reads(&["Impacts"])
            .writes(&["ImpactMeter"]),
        |world, _, commands| {
            let Some(feedback) = world.resource::<PhysicsFeedback>() else { return };
            for (id, meter) in world.query_active::<ImpactMeter>() {
                let next = feedback.impact(id);
                if next != meter.0 {
                    commands.insert(id, ImpactMeter(next));
                }
            }
        },
    );
}
```

给关注的实体插入 `ImpactMeter(0.)`。首次可能还没有完成的求解，`PhysicsFeedback::stamp()` 返回 `None`，`impact` 返回零。若需要区分未推进和接触结束，还要检查 `steps.count`。常规组件更新和流入角色的接入见 [World ECS](world-ecs.md)。

## 扩展渲染图

用工厂构建一次图。替换单个节点时继承该节点输入输出约定及前后置关系。以下例子把内置实现显式装回直接光插槽，接入自定义实现时只需更换 `DirectLighting` 的实例。

```rust
use engine_render_core::RenderSystemGraph;
use engine_runtime::{EngineConfig, default_render_systems};
use render_lighting::DirectLighting;

fn pipeline() -> RenderSystemGraph {
    let mut graph = default_render_systems();
    graph.replace("DirectLighting", DirectLighting::Shade).expect("direct lighting slot");
    graph.validate().expect("valid render graph");
    graph
}

fn config() -> EngineConfig {
    EngineConfig { pipeline, ..Default::default() }
}
```

- [`RenderSystem`](../crates/engine-render-core/src/context.rs) 的 `record` 收到只读帧环境、可写 `GpuSystemGraph` 和 `RenderBlackboard`。自定义资源可以用 `insert_custom`、`get_custom` 或 `get_or_insert_custom` 在同一帧共享。
- 实现 `request_resources` 时，根据 `requests.config` 累加真正需要的能力。主光阴影用 `primary_shadows()`，局部可见性用 `local_visibility()`，次级表面用 `surface_queries()`。`world_lights()` 请求灯光，`occluder_revisions()` 同时请求灯光与遮挡修订。设备和视图的最终选择由渲染核心负责。
- 添加新节点使用 `graph.add(spec, system)`，所有功能节点都在 `BindTargets` 和 `FrameOutput` 之间。上传、帧边界和回读属于渲染基础设施。替换接口会拒绝修改它们。
- 默认工厂调用 `preserve_dependencies()` 固定已有生产者关系。例如在 `MegaLightsGenerate` 和 `MegaLightsVisibility` 之间插入检查节点，`DirectLighting` 仍会等到可见性写完。自建工厂可在完整管线交给扩展前调用同一接口。保留的是依赖边，可并行的节点仍可并行。
- [临时图像](../crates/engine-render-core/src/gpu_scene/targets.rs)的不同名字可能共用内存。`with_target_reuse` 在工厂里声明哪些通道会被下个写入者覆盖。读 `GBuffer` 的插件应在 `Atmosphere` 之前完成。若它还要求在大气合成之后运行，图在编译时报告环。需要延长生命期时，先复制到独立资源并声明读写。
- `GpuSystemGraph::add_system` 的资源声明必须覆盖着色器实际访问。设备地址里的读写不能靠 Rust 自动推断。`fill_buffer`、`copy_buffer`、`copy_image_to_buffer` 和间接调度参数会从命令操作数补齐访问。
- 图必须声明 `Ldr` 生产者，录制时还会检查实际的 LDR 目标是否有写入。若某个可选生产者被禁用，应为消费者提供对应的旁路或关闭它。常规计算可用 [`DispatchSize`](../crates/engine-render-core/src/rdg.rs) 选择固定工作组或间接参数缓冲及字节偏移。`GpuCommand::Dispatch` 的 `reads_tlas` 声明加速结构依赖，抓帧仍区分 `RayQuery` 和 `RayQueryIndirect`。光线读取的普通缓冲仍需单独登记。完整例子见[模块边界](module-boundaries.md)。

## 核对可选采样阶段

分别导出默认、`--restir all` 和 `--restir all --direct clustered --gi ibl --reflections off` 的 GPU 图。启用所有通道时，`ResampleLocalLights` 位于 `MegaLightsGenerate` 和 `MegaLightsVisibility` 之间。`GiResample` 位于 `GiScheduleRays` 和 `Gi12TraceProbes` 之间。反射在自己的追踪入口内完成候选复用。对照 [公共采样框架](lighting/sampling.md) 核对资源、开关和样本数。

## 核对图像重建

打开 `render.json` 的 `metadata.reconstruction`，先核对 `input`、`output`、`provider`、`jitter_phases`、`failed` 和 `evaluations`。逻辑图中 `ReconstructionGuides` 受模式控制，`ImageReconstruction` 写出 `ResolvedHdr`。GPU 图只应出现一个最终解析实现。RHI 图可从 `kind = External` 的记录确认队列与时间，API 求值后的内部工作统一记在这段时间中。[重建分支对照](lighting/reconstruction.md)列出各模式预期启用和跳过的系统。

## 性能边界

固定阶段中的独占入口、物理反馈的帧延迟、GPU 设备能力和资源别名都会限制并行度。当前方案在这些约束内尽早调度可运行任务，保留可复现的提交顺序。它没有做基于实测任务时长的全局最短工期搜索。建议在目标 GPU 上分别查看 `WorldStreaming`、`EvaluateAnimation`、`ExtractSnapshot`、`InstanceSync` 及实际批次等待，再决定下一处优化。
