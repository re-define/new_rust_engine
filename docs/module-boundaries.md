# 模块边界、依赖约束与扩展指南

[项目首页](../README.md) · [全部 23 个模块](modules.md) · [引擎全景架构](architecture.md) · [查看执行图](system-graphs.md) · [光照装配](lighting/frame.md)

在多包引擎中评估一次改动，必须同时检查三层边界：**编译期包依赖**、**运行期数据读写依赖**、以及**内存表示与历史生命周期契约**。单独通过编译只代表第一层成立。

| 边界层级 | 核心问题 | 自动化校验与源码入口 |
| --- | --- | --- |
| **编译依赖** | 哪个包被允许导入哪些类型与实现 | 各包 `Cargo.toml`、[module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) |
| **数据依赖** | 谁生产、何时提交、消费者在哪一帧/哪一队列读取 | [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs)、[default_render_systems](../crates/engine-runtime/src/render_systems.rs)、[RDG 编译器](../crates/engine-render-core/src/rdg/plan.rs) |
| **表示与寿命** | 两侧是否对齐坐标系、单位、内存步长、实体代次与历史失效规则 | [motion 契约](../crates/engine-core/src/motion.rs)、[layout.rs](../crates/engine-render-core/src/layout.rs)、[history.rs](../crates/engine-render-core/src/history.rs)、[ResourceValidation](../crates/engine-rhi-vulkan/src/validation/frame.rs) |

---

## 1. 强制编译期边界（CI 自动化断言）

[crates/engine-runtime/tests/module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) 解析 `cargo metadata --no-deps --offline --locked`，对普通依赖（`normal`）执行以下 6 条硬性不变量：

1. **引擎/渲染层不可依赖场景层**：任何 `engine-*` 或 `render-*` 包禁止依赖 `scene-*`。
2. **渲染功能包彼此完全隔离**：8 个 `render-*` 包之间不可互相导入，`engine-render-core` 也不可导入任何 `render-*` 功能包；默认管线仅在 [engine-runtime/src/render_systems.rs](../crates/engine-runtime/src/render_systems.rs) 中统一装配。
3. **高层着色功能包禁止穿透 Vulkan/ash**：`render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 不得依赖 `engine-rhi-vulkan` 或 `ash`（仅直接提交硬件光栅二级命令缓冲的 `render-geometry`、`render-shadow` 以及 FFI 桥接包 `render-ngx` 例外）。
4. **UI 与遥测严格单向收敛**：`engine-ui` 在工作区内仅可依赖 `engine-telemetry`；`engine-telemetry` 仅可依赖 `engine-core` 与 `engine-jobs`（默认特性下零依赖）。
5. **动画运行时独立于物理与移动实现**：`engine-uaf` 普通依赖禁止导入 `engine-mover` 或 `engine-physics`（仅允许在 `dev-dependencies` 中用于端到端集成测试）。
6. **世界存储层独立于执行器**：`engine-world` 禁止依赖 `engine-physics`、`engine-uaf`、`engine-mover` 或 `engine-render-core`。

---

## 2. 跨模块依赖倒置的四大关键契约

### 2.1 Mover ↔ UAF 协作契约（经 `engine-core::motion`）

`engine-mover` 与 `engine-uaf` 均只依赖 `engine-core`，通过共享契约实现翻越选片与固定步根运动驱动：

```mermaid
sequenceDiagram
  participant C as 场景行为 (AgentBehavior)
  participant M as engine-mover (MoverComponent)
  participant Q as engine-physics (QueryView)
  participant A as engine-uaf (AnimationGraph / EvaluationGraph)
  participant R as engine-runtime (NpcMover)

  C->>M: 提交移动/跳跃/翻越/滑铲意图
  M->>Q: 探测障碍正面、顶面与落点支撑
  Q-->>M: 返回 TraversalProbe 几何测量
  M->>A: TraversalMotion::select_traversal(probe, admissible)
  A->>M: 按代价给出候选片段的累计根轨迹
  M->>Q: 分段胶囊扫掠验证整条路径是否无穿插
  M-->>A: 回调返回接受或拒绝
  A-->>M: 返回通过校验的片段标识与按相位采样函数
  M-->>R: 输出实际接受的 RootMotionDelta、支撑与预测轨迹
  R->>A: 传入 PhysicsAnimFeedback 与显示根局部接触目标
```

### 2.2 UAF 骨架解耦契约（`AbstractSkeleton`）

通过 `engine-uaf::abstract_skeleton`，动画资产（`MotionBank`）、混合遮罩（`AbstractBlendMask`）、Pose Search 通道（`BoneRotation` / `BonePosition`）与网格骨架（`SkeletonAsset`）不再强绑定具体骨骼命名规范（如 Mixamo vs UE Mannequin）：
- 逻辑侧引用语义标签（如 `"Pelvis"`、`"RightHand"`）或层级集合（如 `"UpperBody"`、`"LeftArm"`）。
- 加载/绑定阶段通过 `AbstractSkeletonLabelBinding::map_bones_from` 与 `AttributeSchema::bake` 一次性生成 O(1) 整型映射与多 LOD 表，运行时热路径零字符串查找。

### 2.3 渲染功能包解耦契约（`RenderSystem` + `RenderBlackboard` + `RenderRequests`）

- **声明式资源请求合并**：`InstanceSync` 后，框架统一调用全部 `RenderSystem::request_resources(&mut RenderRequests)` 聚合 `lighting_cache`、`camera_light_grid`、`world_light_grid`、`occluder_revisions`、`diffuse_hit_guide`、`primary_shadows` 等需求，再由 `GpuSceneCache` 决定实际开启哪些缓冲与硬件 TLAS。任何功能包都不必窥探另一个功能包的配置开关。
- **类型化黑板槽与逻辑复用**：渲染功能包通过 `RenderBlackboard` 固定靶位及类型化自定义槽（`SkySpecular`、`FilteredShadow`、`SpecularSignal`、`LightingCacheFrame`、`DirectionalCache`、`DiffuseSignal`）传递中间结果；并通过 `RenderSystemGraph::with_target_reuse` 约束别名显存堆上旧读者的完成时序。
- **插件式替换与插入**：宿主可通过 `RenderSystemGraph::replace` 替换现有系统，或通过 `add` 在 `BindTargets` 与 `FrameOutput` 之间插入新诊断/后处理节点；`preserve_dependencies` 锁定固有生产关系防止非法逆序。

### 2.4 外部重建契约（`ExtensionRequest` + `ReconstructionProvider`）

`render-post` 与 `engine-runtime` 均不依赖 `render-ngx`。应用层仅在组合根 [apps/citadel-studio/src/packages.rs](../apps/citadel-studio/src/packages.rs) 注入工厂函数 `render_ngx::create`：
- 设备初始化阶段通过 `engine_rhi_vulkan::ExtensionRequest` 注入所需 Vulkan 实例/设备扩展。
- 帧内通过 `engine_render_core::reconstruction::ReconstructionProvider` 在 `ImageReconstruction` 阶段发出 `ExternalDispatch`；若运行时 SDK 调用失败，RHI 在同帧内无缝插入屏障并回退至原生计算着色器。

---

## 3. 已知架构取舍与演进边界

| 现有耦合点 | 当前保持原因 | 未来若需拆分的判定条件 |
| --- | --- | --- |
| `engine-render-core` 集中维护着色器目录、固定 `RenderPipelines`、靶布局与 `layout.rs` ABI 常量 | 保证 Slang 着色器编译期与 Rust 端 `#[repr(C)]` 结构严格一致（零布局漂移），降低跨包编译碎片 | 当需要支持热加载独立第三方渲染插件包且自带着色器时，可将管线注册下放至各功能包 |
| `render-geometry` 与 `render-shadow` 直接使用 `ash::vk` 与 `mesh_shader_fn` | 硬件光栅二级命令缓冲与 `VK_EXT_mesh_shader` 间接绘制对热路径封装开销敏感 | 当引入第二套图形后端（如 DX12/WebGPU）时，需在 `engine-rhi-vulkan` 之上抽离公共光栅录制 trait |
| `engine-mover` 直接依赖 `engine-physics::QueryView` | 确定性子步运动学扫掠直接消费 Rapier QBVH 索引以保持零拷贝高性能 | 当需要接入第二套独立物理查询后端时，将 `PhysicsSceneQuery` 下沉至 `engine-core` |
| `engine-procgen` 当前未接入 `scene-afterlight` | 作为纯 CPU 离线程序化资产与生态位生成套件独立演进并保留完整单测 | 场景需要运行时/离线程序化生成植被与地形岩块时，直接由 `scene-*` 引入 |

---

## 4. 边界核对命令

```powershell
# 1. 工作区编译期边界检查
cargo test --locked -p engine-runtime --test module_boundaries
# 2. 渲染装配、别名寿命与固定帧边界检查
cargo test --locked -p engine-runtime render_systems
# 3. RDG 物理资源依赖与别名堆冲突检查
cargo test --locked -p engine-render-core rdg
# 4. 查看关键包生产期依赖树
cargo tree --locked -p engine-ui -e normal --depth 1
cargo tree --locked -p engine-uaf -e normal --depth 1
cargo tree --locked -p engine-world -e normal --depth 1
```
