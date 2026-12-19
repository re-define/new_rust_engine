# 双 ECS 的执行图、动态 RDG 与扩展调试

[帧生命周期](architecture.md) · [导出图的逐项检查](operations.md#核对系统图) · [World 的存储与流送](world-ecs.md) · [渲染与资源池](rendering.md) · [GPU 内存与瞬态别名](gpu-memory.md) · [当前场景实测](afterlight.md)

一个场景由两张可编译校验的系统图驱动。**World ECS** 在游戏线程按统一 60 Hz 时间基准推进世界状态；**Render ECS** 在渲染线程消费不可变 `RenderSnapshot`，经 7 个去中心化 `render-*` 包录制逻辑工作，再展开为帧内 **GpuSystemGraph（动态 1D 区间 RDG）** 并下沉为多队列 `RhiFramePacket`。两张图通过快照严格解耦：渲染线程不持有 `&mut World`，物理线程不直接写 ECS 列。

```mermaid
flowchart LR
    Package["场景包与开放 UiCommand"] --> World["WorldSystemGraph (GT + Game Workers)"]
    Cells["分区 IO 与暂存页"] -- "渐进发布" --> World
    Solver["PhysicsThread (Rapier 1 帧异步)"] -- "帧 N-1 输出 + 回收输入缓冲" --> World
    World -- "封印 PhysicsInputBuffer" --> Solver
    World -- "不可变 RenderSnapshot" --> Render["RenderSystemGraph (7 个去中心化 render-* 包)"]
    Assets["AssetRegistry (修订日志)"] --> World
    Assets --> Render
    Render -- "TransientLifetimePlan + 具体资源读写" --> GPU["GpuSystemGraph (动态 1D 区间 RDG)"]
    GPU -- "RhiFramePacket" --> RHI["Vulkan RHI 线程 (3 硬件队列)"]
    RHI -- "槽位 N-2 反馈" --> Render
```

---

## 1. 直接导出与查看运行中的系统图

在仓库根目录执行以下命令（不同运行模式请输出到独立目录避免覆盖）：

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --system-graphs target/graphs/auto --graph-frame 12
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --shadows vsm --system-graphs target/graphs/vsm
Invoke-Item target/graphs/auto/systems.html
```

`--graph-frame` 从 1 开始，默认第 12 帧。采集前会排空在途帧，对目标帧开启一次 Overlap GPU 计时，待 CPU 图与同帧号 GPU 时间戳回读全部齐备后写出离线包；稳态吞吐评测请改用 `--benchmark`。

| 文件 | 重点核对内容 |
| --- | --- |
| `world.json` | 27 个内建 World 节点、ECS 相位任务、自适应并行批次与线程归属；`metadata.component_pages` 列出常驻页、单元页、空闲页与活跃行数 |
| `render.json` | `systems`（逻辑渲染系统图与去中心化功能包节点）、`gpu`（展开并裁剪后的帧内 GPU 系统图）、`batches`（Graphics / AsyncCompute 队列批次与等待边）、`rhi`（硬件提交实测与传输记录） |
| `systems.html` | 离线交互网页：搜索节点或资源、追踪直接上下游与子调度、从 GPU 批次跳入 RHI 队列、未选节点时在侧栏展开 `memory.classes` 与 `memory.after_flush`（含 `RdgDynamicTransientHeap_*` 别名块） |

典型核对路径：
- **光追风动与 MegaLights**：在默认 `--shadows auto` 图中可追踪 `RayScene` 产出的 `MegaGeometryCompileWindTemplates`（每风动资产首次编译一次）、`MegaGeometryWindVertices`、`MegaGeometryInstantiateWindCLAS`、`MegaGeometryBuildWindBLAS`（均按 `active_poses` 裁剪）与 `MegaGeometryBuildTLAS`，随后进入 `MegaLightsGenerate → MegaLightsVisibility → DirectLighting`。
- **VSM 阴影路径**：切至 `--shadows vsm` 后，惰性初始化的 `VsmShadowState` 生效，`VsmMark → VsmAllocate → ShadowCull → ShadowCheck → ShadowRetry → ShadowCheckRetry` 与 `IndexedShadowCull` 写入深度并汇总至 `VsmResolve`；开启网页中的“显示未执行项”可直观对照被裁剪的分支。
- **时间与显存口径**：两份 JSON 的 `metadata.time` 记录游戏时间、60 Hz 整步数、`alpha` 插值权重以及 `query_frame/query_step`（本帧同步 `QueryWorld`）与 `simulation_frame/simulation_step`（已完成异步 `RapierBackend`）。`render.json` 的 `memory.frame` 与目标帧一致，`feedback_frame` 反映退役槽，`memory.after_flush` 给出清空在途工作后的具名块清单。

---

## 2. 四层依赖如何编译形成

[通用系统图引擎](../crates/engine-core/src/system_graph.rs)负责名称索引、显式 `before`/`after` 边界与读写冲突追踪（读跟随上一次写、写等待上一次写及中间所有读、相邻只读可并行），重名/未知节点/环在校验期直接报错：

| 层次 | 访问描述 | 调度与执行约束 |
| --- | --- | --- |
| **World 命名系统** | `SystemSpec` 逻辑资源名与前后置边界；支持 `add_uaf_module_event` 按 UE6 `TickGroup` 锚定 | 引擎节点独占运行时阶段；连续的已声明场景只读/写任务按依赖排入最早合法波次，由 `WaveCost` 自适应选择游戏线程或 `engine-game-worker`，按确定性声明顺序提交 `Commands` |
| **World 类型化相位系统** | 回调签名自动推导组件与资源的 `TypeId` | 按 10 个固定 `Phase` 分段（如 `FixedSimulation` 按 `steps.ids()` 逐 60 Hz 步推进 `RotationMotor` 等），按波次/系统/页确定性合并命令，相位末统一提交 |
| **渲染命名系统** | `RenderSystemGraph` 的 `SystemSpec` 与 `is_enabled` / `request_resources` | 确定逻辑顺序并通过 `transient_lifetimes()` 生成 `TransientLifetimePlan` 驱动动态 1D 区间瞬态堆装箱；通过类型化 `RenderBlackboard` 传递信号 |
| **逐帧 GPU 系统（RDG）** | 逐 Mip 图像子资源、缓冲用途（含 `ComputeAtomicOverlap`）、TLAS、队列偏好与外部输出 | 每帧根据实际命令展开，从外部输出反向做死 Pass 裁剪，结合 `RdgAliasRegion` 注入别名屏障、划分 AsyncCompute 重叠波次并生成 Sync2 与 Split Barrier |

### 自适应场景波次调度（`WaveCost`）

[WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 针对连续独立场景任务波次，比较理想并行节省时间 `T - max(L, T/P)` 与实测调度/不均衡开销（前 3 次与每 64 次采样，带 `0.8 / 1.2` 进入退出迟滞），决定 inline 留在游戏线程还是派发给 `engine-game-worker`。无论线程归属如何，波次内 `Commands` 始终严格按声明顺序提交，回调不可依赖线程局部状态。

---

## 3. 扩展 WorldSystemGraph

场景可通过 `SceneBuilder::world_graph()` 在固定阶段边界之间注册命名任务（也可通过 `add_uaf_module_event` 注册 UE6 风格 `UafModule` 事件）。下面示例在 `SceneQuery` 完成后、`PreMovement` 前借用只读的静/动分离 `QueryView` 执行环境探地，并在 `PhysicsFeedback::stamp()` 有效时核对同步与异步步号：

```rust
use engine_physics::PhysicsSceneQuery;
use engine_runtime::{PhysicsFeedback, SceneQueries, SystemSpec, scene::SceneBuilder};
use engine_world::World;
use glam::DVec3;

struct GroundClearance(f32);

fn register(scene: &mut SceneBuilder<'_>) {
    scene.world_graph().add(
        SystemSpec::new("SampleGroundClearance")
            .after(&["SceneQuery"])
            .before(&["PreMovement"])
            .reads(&["Queries", "Impacts"])
            .writes(&["GroundClearance"]),
        |world: &World, _, commands| {
            let Some(queries) = world.resource::<SceneQueries>() else { return };
            let spatial = queries.spatial();
            let _last_sim = world
                .resource::<PhysicsFeedback>()
                .and_then(PhysicsFeedback::stamp);
            for (id, clearance) in world.query_active::<GroundClearance>() {
                let Some(pos) = world.world_position(id) else { continue };
                let next = spatial
                    .raycast_down(pos + DVec3::Y * 0.5, 4.0, Some(id))
                    .map_or(4.0, |hit| (pos.y - hit.point.y).max(0.0) as f32);
                if (next - clearance.0).abs() > 1e-3 {
                    commands.insert(id, GroundClearance(next));
                }
            }
        },
    );
}
```

需要注意：`SceneQueries::spatial()` 返回的 `QueryView` 借用自本帧同步更新的 `QueryWorld`，生命周期无法跨越写入边界；`PhysicsFeedback::stamp()` 在首帧尚未收到后台 `PhysicsThread` 回传时返回 `None`。常规大批次组件更新见 [World ECS](world-ecs.md)。

---

## 4. 扩展 RenderSystemGraph 与动态瞬态目标

图工厂只在渲染线程启动时构建一次。替换单个槽位时调用 `replace`，自动继承其已有读写约定与前后置边；新增节点时调用 `add`，框架自动将其约束在 `BindTargets` 之后、`FrameOutput` 之前：

```rust
use engine_render_core::{
    RenderSystemGraph, TransientExtent, TransientImageDesc,
};
use engine_rhi::{Format, ImageUsage};
use engine_runtime::{EngineConfig, default_render_systems};
use render_lighting::DirectLighting;

fn pipeline() -> RenderSystemGraph {
    let mut graph = default_render_systems();
    // 1. 替换既有插槽（此处示例将自定义或内建实现装入 DirectLighting）
    graph
        .replace("DirectLighting", DirectLighting::Shade)
        .expect("direct lighting slot");

    // 2. 如需新增瞬态颜色靶，直接声明描述符；RDG 将按编译后的读写寿命自动 1D 区间装箱别名
    graph.declare_transient_image(TransientImageDesc::color_2d(
        "CustomEdgeMask",
        TransientExtent::FullInput,
        Format::R16Sfloat,
        ImageUsage::SAMPLED | ImageUsage::STORAGE,
        &["CustomEdge"],
    ));

    graph.validate().expect("valid render graph");
    graph
}

fn config() -> EngineConfig {
    EngineConfig {
        pipeline,
        ..Default::default()
    }
}
```

编写自定义 [RenderSystem](../crates/engine-render-core/src/context.rs#L329) 的五条核心规范：
1. **去中心化管线与状态**：功能包在自己的 `build.rs` 中通过 `engine-shader-build` 编译专属 Slang，运行期经 `env.gpu_scene.pipeline_registry` 编译（自动共享磁盘 `VkPipelineCache`）并存入 `env.gpu_scene.features`（`FeatureStorage`），无需修改 `engine-render-core`。
2. **声明式资源请求**：在 `request_resources(&mut RenderRequests)` 中按配置声明所需服务（`primary_shadows` / `local_visibility` / `surface_queries` / `camera_light_grid` / `world_lights` / `occluder_revisions` / `lighting_cache`）。`InstanceSync` 后由框架统一聚合，单靠后续 `is_enabled` 无法撤回未申请或已申请的资源。
3. **动态 1D 区间瞬态堆别名（零手工复用声明）**：所有内建与自定义 `TransientImageDesc` 的显存别名完全由 `RenderSystemGraph::transient_lifetimes()` 派生的 `[first_use, last_use]` 区间与 `pack_transient_intervals` 自动计算。如果新插件延长了 `GBuffer` 等既有逻辑产物的读取区间，RDG 会自动将冲突图像重排至不重叠的偏移并按时间线安全淘汰旧 `TransientTargetPool`，不会再因硬编码堆分组产生伪环或覆盖事故。
4. **保持上游生产关系**：`default_render_systems()` 在返回前调用 `preserve_dependencies()` 锁定核心生产/消费边，允许新节点切入中间或并行执行，同时拒绝非法逆序。
5. **完整申报 GPU 访问**：`GpuSystemGraph::add_system` 必须覆盖着色器经 BDA 实际访问的所有图像子资源与缓冲（`fill_buffer`、`copy_buffer`、`copy_image_to_buffer` 与 `DispatchSize::Indirect` 的参数缓冲会自动补齐访问；光追着色器用 `reads_tlas` 声明 TLAS 依赖，额外读取的表面/材质缓冲仍需显式登记）。图内必须保留有效 `Ldr` 生产者。

---

## 5. 核对可选采样阶段与图像重建

- **采样分支核对**：对比默认、`--reflection-resampling on` 与 `--direct clustered --gi ibl --reflections off` 三组导出图。默认路径可见 `MegaLightsGenerate → MegaLightsVisibility → MegaLightsDirect` 与 `Gi12TraceProbes → GiScatterDirections`；启用重采样仅替换镜面候选复用节点；回退路径则自动裁剪局部灯提案与屏幕探针。
- **图像重建核对**：查看 `render.json` 的 `metadata.reconstruction`（`input`、`output`、`provider`、`jitter_phases`、`failed`、`evaluations`）。GPU 图中仅应存在唯一最终解析实现；若启用 `render-ngx`，RHI 视图中以 `kind = External` 记录外部求值队列与耗时，任何失败会在同帧无缝切回原生计算着色器。详见[重建分支对照](lighting/reconstruction.md)。

## 6. 性能边界

固定阶段独占入口、后台物理的 1 帧异步延迟、GPU 硬件队列能力以及物理显存别名屏障共同界定了单帧并行上限。当前调度器在保证确定性提交顺序的前提下尽早派发所有就绪波次，不做基于实测时长的全局关键路径重排。优化时请结合 `--trace` 与 `--system-graphs` 分别观察 `WorldStreaming`、`EvaluateAnimation`、`ExtractSnapshot`、`InstanceSync`、`RayScene` 及跨队列 `wait_batches`。
