# 模块边界、依赖约束与开放扩展指南

[项目首页](../README.md) · [全部 25 个模块](modules.md) · [引擎全景架构](architecture.md) · [查看执行图](system-graphs.md) · [光照装配](lighting/frame.md)

在 25 包工作区中评估一次改动，必须同时检查三层边界：**编译期包依赖**、**运行期数据读写依赖**、以及**内存表示与历史生命周期契约**。通过编译只代表第一层成立。

| 边界层级 | 核心问题 | 自动化校验与源码入口 |
| --- | --- | --- |
| **编译依赖** | 哪个包被允许导入哪些类型与实现 | 各包 `Cargo.toml`、[module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) |
| **数据依赖** | 谁生产、何时提交、消费者在哪一帧/哪一队列读取 | [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs)、[default_render_systems](../crates/engine-runtime/src/render_systems.rs)、[RDG 编译器](../crates/engine-render-core/src/rdg/plan.rs)、[动态 1D 区间瞬态堆](../crates/engine-render-core/src/rdg/transient.rs) |
| **表示与寿命** | 两侧是否对齐坐标系、单位、内存步长、实体代次与历史失效规则 | [motion 契约](../crates/engine-core/src/motion.rs)、[layout.rs](../crates/engine-render-core/src/layout.rs)、[history.rs](../crates/engine-render-core/src/history.rs)、[ResourceValidation](../crates/engine-rhi-vulkan/src/validation/frame.rs) |

---

## 1. 强制编译期边界（CI 自动化断言）

[crates/engine-runtime/tests/module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) 解析 `cargo metadata --no-deps --offline --locked`，对生产依赖（`normal`）执行硬性不变量，并由工作区 `Cargo.toml` 共同维护以下隔离规则：

1. **引擎/渲染层不可依赖场景层**：任何 `engine-*` 或 `render-*` 包禁止依赖 `scene-*`。
2. **渲染功能包彼此完全隔离**：8 个 `render-*` 包之间不可互相导入，`engine-render-core` 也不可导入任何 `render-*` 功能包；默认管线仅在 [engine-runtime/src/render_systems.rs](../crates/engine-runtime/src/render_systems.rs) 统一装配。
3. **后端无关 RHI 隔离与隐藏 `ash::vk`**：
   - [engine-rhi](../crates/engine-rhi/src/lib.rs) 零 `ash` / `gpu-allocator` / 平台 WSI 依赖；
   - `engine-rhi-vulkan` 不再公开 re-export `ash::vk`，仅保留窄范围的 [vulkan_interop.rs](../crates/engine-rhi-vulkan/src/vulkan_interop.rs) 专供厂商 SDK 插件（`render-ngx`）使用；
   - `render-geometry`、`render-material`、`render-lighting`、`render-denoise`、`render-effects`、`render-post` 全部**零 `engine-rhi-vulkan` 与零 `ash` 生产依赖**，仅依赖 `engine-render-core` 与 `engine-rhi`（`render-geometry` 通过 `engine-rhi::RenderEncoder` 与 `DynamicRenderingPassDesc` 录制二级光栅命令；目前仅有惰性持有 VSM 物理显存资源的 `render-shadow` 与 FFI 桥接的 `render-ngx` 依赖 `engine-rhi-vulkan`）。
4. **去中心化构建期着色器编译**：`engine-shader-build` 作为零工作区依赖的 `build-dependencies` 供 `engine-render-core` 及全部 7 个核心 `render-*` 包在各自 `build.rs` 中独立调用，避免单点中心编译。
5. **UI 与遥测严格单向收敛**：`engine-ui` 在工作区内仅依赖 `engine-telemetry`（`bridge` 特性）；`engine-telemetry` 默认零工作区依赖，开启 `bridge` 后仅允许依赖 `engine-core` 与 `engine-jobs`。
6. **动画与世界存储独立于执行器**：`engine-uaf` 生产依赖禁止导入 `engine-mover` 或 `engine-physics`（仅允许在 `dev-dependencies` 中用于端到端测试）；`engine-world` 禁止依赖 `engine-physics`、`engine-uaf`、`engine-mover` 或 `engine-render-core`。

---

## 2. 跨模块依赖倒置的五大关键契约

### 2.1 后端无关 RHI 与去中心化管线/资源契约

- **抽象层（`engine-rhi`）**：统一不透明句柄（`BufferHandle`、`ImageHandle`、`PipelineHandle` 等）、格式与屏障枚举、`ComputePipelineDesc`/`GraphicsPipelineDesc`、`RenderEncoder`/`ImmediateEncoder`、`RayTracingBackend` 与跨平台 `SwapchainConfig`。
- **着色器归属（`engine-shader-build`）**：各渲染包在自己的 `build.rs` 中通过 [compile_crate_shaders](../crates/engine-shader-build/src/lib.rs) 编译专属 Slang 入口；工具自动生成与 [layout.rs](../crates/engine-render-core/src/layout.rs) 对齐的 `engine_layout.slang`，并递归跟踪 `#include` / `import` 传递依赖，修改某功能包的着色器不会触发其他 6 个渲染包重编。
- **运行期所有权（`PipelineRegistry` + `FeatureStorage`）**：[pipeline_registry.rs](../crates/engine-render-core/src/pipeline_registry.rs) 彻底取代了中心化管线结构体。每个 `render-*` 包在首次启用时经 `PipelineRegistry` 并行编译专属管线（自动读写磁盘 `VkPipelineCache`），并将管线句柄、持久缓冲/图像（`get_or_init`）或随视口自动淘汰的分辨率相关目标（`get_or_init_extent`）保存在自己的 `FeatureStorage` 类型槽内。

### 2.2 Mover ↔ UAF 协作契约（经 `engine-core::motion`）

`engine-mover` 与 `engine-uaf` 均只依赖 `engine-core`，通过共享契约完成翻越选片与固定步根运动驱动：

```mermaid
sequenceDiagram
  participant C as 场景行为 (AgentBehavior)
  participant M as engine-mover (MoverComponent)
  participant Q as engine-physics (QueryView)
  participant A as engine-uaf (AnimationGraph / EvaluationGraph)
  participant R as engine-runtime (NpcMover)

  C->>M: 提交移动 / 跳跃 / 翻越 / 滑铲意图
  M->>Q: 探测障碍正面、顶面与落点支撑 (静/动分离 Qbvh)
  Q-->>M: 返回 TraversalProbe 几何测量
  M->>A: TraversalMotion::select_traversal(probe, admissible)
  A->>M: 按代价给出候选片段的累计根轨迹
  M->>Q: 分段胶囊扫掠验证整条路径是否无穿插
  M-->>A: 回调返回接受或拒绝
  A-->>M: 返回通过校验的片段标识与按相位采样函数
  M-->>R: 输出实际接受的 RootMotionDelta、支撑与预测轨迹
  R->>A: 传入 PhysicsAnimFeedback 与显示根局部接触目标
```

### 2.3 UAF 骨架解耦与逐角色 Skeletal LOD（`AbstractSkeleton` + `JointPlan`）

- 经 `engine-uaf::abstract_skeleton`，动画资产（`MotionBank`）、混合遮罩（`AbstractBlendMask`）与 Pose Search 通道通过语义标签和集合解耦具体骨架命名；绑定阶段一次性烘焙为 O(1) 整型表。
- `RigConsumers`（`engine-runtime`）与 `SkeletonBankBinding::set_required_joints`（`engine-uaf`）按所有网格蒙皮影响、挂点与 IK 生成父封闭的 `JointPlan`，并对拥有 `BoneCollider`/`AssemblyComponent` 的单个角色以 `full_skeleton_actors` 单独要求全骨架 FK，不影响共享同一骨架的其他远景角色。

### 2.4 渲染功能包解耦契约（`RenderSystem` + `RenderBlackboard` + 动态 1D 区间 RDG）

- **声明式资源请求合并**：`InstanceSync` 后，框架调用全部 `RenderSystem::request_resources(&mut RenderRequests)` 聚合光追（`primary_shadows` / `local_visibility` / `surface_queries`）与缓存需求（`camera_light_grid` / `world_lights` / `occluder_revisions` / `lighting_cache` / `diffuse_hit_guide`），再结合 `RayTracingBackend` 硬件能力统一决策。
- **类型化黑板槽**：功能包通过 `RenderBlackboard` 的具名靶位及自定义 `TypeMap` 槽（`SkySpecular`、`FilteredShadow`、`SpecularSignal`、`LightingCacheFrame`、`DirectionalCache`、`DiffuseSignal`、`VsmResources` 等）传递中间产物。
- **声明式瞬态图像与自动寿命别名**：需要新增瞬态颜色靶的插件只需调用 `RenderSystemGraph::declare_transient_image(TransientImageDesc)`，指定其对应的逻辑产物名。RDG 在图编译期通过 `transient_lifetimes()` 与 `pack_transient_intervals` 自动计算所有靶位的精确生命周期并装箱到共享 `TransientMemoryHeap` 中，无需维护任何手工堆分组或复用顺序提示。

### 2.5 外部重建契约（`ExtensionRequest` + `ReconstructionProvider`）

`render-post` 与 `engine-runtime` 均不依赖 `render-ngx`。宿主仅在组合根 [apps/citadel-studio/src/packages.rs](../apps/citadel-studio/src/packages.rs) 注入工厂 `render_ngx::create`：
- 设备创建阶段通过 `engine_rhi::ExtensionRequest` 协商实例/设备扩展；
- `render-ngx` 仅通过 `engine_rhi_vulkan::vulkan_interop` 读取最小原生句柄（`VkInstance`/`VkPhysicalDevice`/`VkDevice`/`VkCommandBuffer`/`VkImage`）对接 NGX C++ FFI；
- 帧内通过 `engine_render_core::reconstruction::ReconstructionProvider` 发出 `ExternalDispatch`，任意运行时异常自动在同帧回退原生计算着色器解析。

---

## 3. 五大开放式可扩展注册表

为了支持不同题材游戏与外部插件在不改动引擎源码的前提下扩展核心语义，五个原本的封闭枚举已全部重构为线程安全、序列化兼容的开放注册表 / 类型擦除机制：

| 注册表 / 开放标识 | 所在模块与源码 | 内建空间 | 扩展接口与行为 |
| --- | --- | --- | --- |
| **`EntityTags` + `TagRegistry`** | [engine-core/src/tags.rs](../crates/engine-core/src/tags.rs) | 位 `0..40`（空间/物理/动画/渲染核心位） | 位 `40..128`（88 个自定义位）经 `EntityTags::register_custom("MY_TAG")` 或 `tag_registry().register(...)` 幂等分配，零位冲突，`describe()` 自动格式化诊断名。 |
| **`ShadingModel` + `MaterialSchemaRegistry` & `MaterialPassRegistry`** | [engine-assets/src/types.rs](../crates/engine-assets/src/types.rs)、[render-material/src/lib.rs](../crates/render-material/src/lib.rs) | `ShadingModel` `0..16`（PBR/Toon/Foliage/Water/Emitter/Terrain） | `>= 16` 经 `ShadingModel::register_custom(name)` / `material_schema_registry()` 注册并配合 `MaterialParam` 携带自定义参数；渲染端通过 `MaterialPassRegistry::register(MaterialBinDesc)` 与 `add_material_systems_with` 注入专属像素分桶着色 Pass。 |
| **`ModeId` + `MovementMode`** | [engine-mover/src/modes.rs](../crates/engine-mover/src/modes.rs)、[mover.rs](../crates/engine-mover/src/mover.rs) | `ModeId` `0..1024`（Walking/Falling/Vaulting/Mantling/Sliding） | `>= 1024` 经 `ModeId::custom(offset)` 或 `ModeId::from_name("Swimming")` 生成开放 ID，调用 `MoverComponent::register_mode(id, Arc::new(mode))` 与 `set_active_mode(id)` 动态切换。 |
| **`AnimState` + `TraitRegistry`** | [engine-uaf/src/graph.rs](../crates/engine-uaf/src/graph.rs)、[program/registry.rs](../crates/engine-uaf/src/program/registry.rs) | `AnimState` `0..11`（Idle..Dash） | `>= 1024` 经 `AnimState::from_name("ClimbLedge")` 线程安全动态驻留，JSON/Serde 自动按名称往返；自定义姿态求值节点经 `TraitRegistry` 注册到 `EvaluationGraph`。 |
| **`UiCommand` + `TelemetrySections`** | [engine-telemetry/src/bridge.rs](../crates/engine-telemetry/src/bridge.rs) | `engine_telemetry::commands::*` 内建命令集 | `UiCommand::new<T: Send + Sync + 'static>(cmd)` 封装任意自定义命令并经 `downcast::<T>()` 分发；`TelemetrySections::insert<T>(val)` 允许任意子系统向 `TelemetrySnapshot` 挂载只读面板数据。 |

---

## 4. 已知架构取舍与演进边界

| 现有耦合点 | 当前保持原因 | 未来若需拆分的判定条件 |
| --- | --- | --- |
| `render-shadow` 仍保留对 `engine-rhi-vulkan` 的直接依赖 | 仅用于 `VsmShadowState` 惰性创建 `GpuBuffer`/`GpuImage` 与标注 `MemoryClass::Shadow`（其二级光栅录制已迁至后端无关 `RenderEncoder`） | 当 `engine-rhi` 抽离通用缓冲/图像分配器 trait（`RhiAllocator` / `MemoryClass` 下沉）后，可移除 `render-shadow` 对 `engine-rhi-vulkan` 的依赖 |
| `engine-render-core` 持有 `Arc<VulkanDevice>` 与具体 `GpuBuffer`/`GpuImage` | 避免热路径高频缓冲/BDA 访问引入虚表分发，同时保持 RDG 下沉与 `ResourceValidation` 零开销 | 当引入第二套完整图形后端（如 DX12 / WebGPU）时，将 `GpuSceneCache` 后端资源分配抽离至 `engine-rhi` 的泛型或后端 trait |
| `engine-mover` 直接依赖 `engine-physics::QueryView` | 确定性子步运动学扫掠直接消费 `QueryWorld` 的静/动双 `Qbvh` 视图，保持零拷贝高性能 | 当需要接入第二套独立物理查询后端时，将 `PhysicsSceneQuery` 下沉至 `engine-core` |
| `engine-procgen` 当前未直接链接进 `scene-afterlight` | 作为纯 CPU 离线程序化资产与生态位生成套件独立演进并保留完整单测 | 场景需要运行时或离线程序化生成植被与岩块时，直接由 `scene-*` 引入 |

---

## 5. 边界核对命令

```powershell
# 1. 工作区编译期边界自动化检查
cargo test --locked -p engine-runtime --test module_boundaries
# 2. 渲染装配、动态 RDG 寿命区间与固定帧边界检查
cargo test --locked -p engine-runtime render_systems
# 3. RDG 物理资源依赖、1D 区间装箱与别名冲突检查
cargo test --locked -p engine-render-core rdg
# 4. 核对关键包生产期依赖树（确认零逆向/零 Vulkan 穿透）
cargo tree --locked -p engine-rhi -e normal --depth 1
cargo tree --locked -p render-geometry -e normal --depth 1
cargo tree --locked -p engine-ui -e normal --depth 1
cargo tree --locked -p engine-uaf -e normal --depth 1
cargo tree --locked -p engine-world -e normal --depth 1
```
