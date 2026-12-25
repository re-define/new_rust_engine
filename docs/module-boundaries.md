# 模块依赖边界、CI 静态守卫与开放扩展契约

> 本文档直接映射并逐条阐释 CI 边界测试 [`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 的全部审计规则，以及基于 `cargo metadata --no-deps --format-version=1 --offline --locked` 提取的全部 **26 个 Workspace Crate 真实依赖图**与禁止依赖矩阵。

[返回文档中心](./README.md) · [引擎全景架构](./architecture.md) · [26 个模块总索引](./modules.md) · [基础设施与并发原语](./infrastructure.md)

---

## 1. CI 静态依赖审计机制

在大型多 Crate 引擎仓库中，仅靠口头约定几乎必然发生“为了省事引入一个反向依赖”导致的架构腐化。`NewRustEngine` 将架构红线直接固化为自动化集成测试 [`feature_packages_do_not_import_their_consumers_or_peers`](../crates/engine-runtime/tests/module_boundaries.rs#L23-L94)：

1. **审计数据源**：测试执行 `cargo metadata --no-deps --format-version=1 --offline --locked`，直接解析 Cargo 真实依赖图 JSON，避免手工维护依赖清单漂移。
2. **受审计包集合（23 个库 Crate）**：覆盖所有名称以 `engine-`（15 个）或 `render-`（8 个）开头的库包；顶层消费包（`scene-afterlight`、`scene-meadow`、`citadel-studio`）处于依赖图顶端，不受反向禁止约束。
3. **仅审计生产依赖（`dep.kind.is_none()`）**：
   - 严格拦截 `[dependencies]` 下的架构越界；
   - 刻意放行 `[dev-dependencies]`（允许子系统在集成测试中装配真实对端验证端到端闭环，如 `engine-uaf` 测试引入 `engine-mover` + `engine-physics`、`render-lighting` 测试引入 `engine-rhi-vulkan`、`engine-ui` 测试引入 `engine-runtime`）；
   - 刻意放行 `[build-dependencies]`（允许 8 个渲染包在构建期调用 `engine-shader-build`、`render-ngx` 可选调用 `cc`），确保构建工具零污染运行时二进制图。

```mermaid
flowchart LR
    Meta["cargo metadata --no-deps --offline --locked"] --> Filter["筛选 23 个 engine-* / render-* 包"]
    Filter --> Prod["仅保留生产依赖 (dep.kind.is_none())"]
    Prod --> R1["规则 1: 禁依赖 scene-*"]
    Prod --> R2["规则 2: render-* 与 engine-render-core 禁依赖 render-*"]
    Prod --> R3["规则 3: 5 个纯特性渲染包禁依赖 engine-rhi-vulkan / ash"]
    Prod --> R4["规则 4: engine-ui / engine-telemetry 严格白名单"]
    Prod --> R5["规则 5: engine-uaf 禁依赖 engine-mover / engine-physics"]
    Prod --> R6["规则 6: engine-world 禁依赖执行器"]
```

---

## 2. 六条 CI 强制依赖红线逐条解析

下表逐条对应 [`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs#L49-L92) 中的每一条 `assert!` 断言：

| 规则编号 | 约束范围（源 Crate） | 禁止 / 白名单规则（目标 Crate） | 失败断言消息 | 架构设计动机 |
| :---: | :--- | :--- | :--- | :--- |
| **Rule 1** | 全部 `engine-*` 与 `render-*`（23 包） | **禁止** `to.starts_with("scene-")` | `"scene ownership reversed: {name} -> {to}"` | **单向场景归属**：引擎与渲染层必须保持完全场景无关（通过显式位标志与开放注册表驱动），场景包只能单向注册进 `engine-runtime::SceneRegistry`，绝不允许场景细节反向污染引擎内核。 |
| **Rule 2** | 全部 `render-*`（8 包）及 `engine-render-core`（共 9 包） | **禁止** `to.starts_with("render-")` | `"assemble features in runtime: {name} -> {to}"` | **去中心化渲染特性零互依**：渲染内核不依赖上层特性，8 个特性渲染包彼此完全隔离且可独立增删替换；跨特性通信仅通过 `engine-render-core` 的逻辑产品名、黑板与 `RenderRequests` 进行，最终在 `engine-runtime::default_render_systems()`（及 `citadel-studio` 对 `render-ngx` 的工厂注入）中装配。 |
| **Rule 3** | `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post`（5 包） | **禁止** `engine-rhi-vulkan` 或 `ash` | `"use render-core commands: {name} -> {to}"` | **后端抽象解耦**：强制核心特性包仅经由 `engine-render-core` 与 `engine-rhi` 录制 RDG / `RenderEncoder` 命令与托管资源（`FeatureStorage` / `PipelineRegistry`）。注：`render-geometry` 在当前 `Cargo.toml` 中同样保持零 `engine-rhi-vulkan` / `ash`（共 6/8 包零 Vulkan 直连）；仅 `render-shadow`（懒分配持久化 `VsmShadowState`）与 `render-ngx`（经 `vulkan_interop` 传原生句柄给 NVIDIA NGX SDK，且 `ash` 收口于可选 `sdk` feature）合法依赖 `engine-rhi-vulkan`。 |
| **Rule 4** | `engine-ui` 与 `engine-telemetry` | 当目标以 `engine-` 或 `render-` 开头时执行**严格白名单**：<br>• `engine-ui` 仅允许 `engine-telemetry`<br>• `engine-telemetry` 仅允许 `engine-core`、`engine-jobs` | `"keep UI reports independent: {name} -> {to}"` | **非阻塞 UI 与遥测极简隔离**：确保 `gpui` 编辑器永远无法触及 ECS `World`、物理引擎或 Vulkan 上下文，全部数据交换强制流经无锁 `UiBridge`；同时防止 `engine-telemetry` 膨胀为隐式万能总线（其默认构建更是零依赖，仅 `bridge` 特性引入 `engine-core` 与 `engine-jobs`）。 |
| **Rule 5** | `engine-uaf` | **禁止** `engine-mover` 或 `engine-physics` | `"use motion contracts: {name} -> {to}"` | **运动与动画契约解耦**：动画求解器仅消费纯数据契约 `engine-core::motion`（`RootMotionDelta`、`TrajectoryPrediction`、`TraversalMotion`、`MotionProgram`），彻底消除动画与物理/角色控制器间的循环耦合；双向运行时桥接（`Driver`、`PhysicalPose`）统一收口于 `engine-runtime`。 |
| **Rule 6** | `engine-world` | **禁止** `engine-physics`、`engine-uaf`、`engine-mover`、`engine-render-core` | `"world storage should not pull in executors: {name} -> {to}"` | **世界存储与执行器严格分离**：`engine-world` 只负责 64 KiB SoA 块、32 KiB 分页原型 ECS、World Partition 流送与空间索引；物理同步、角色控制、骨骼评估与渲染提取均为消费世界数据的上层执行器，严禁反向拉入存储层。 |

---

## 3. 全部 26 个 Workspace Crate 精确依赖全景表

下表由当前工作区 `cargo metadata --no-deps --format-version=1 --offline --locked` 直接导出，零手工估算（带 `*` 标注的依赖为 Cargo 可选 `optional` 特性依赖）：

| # | 层级 | Crate 名称 | Workspace 生产依赖 (`[dependencies]`) | Workspace 测试依赖 (`[dev-dependencies]`) | 构建依赖 (`[build-dependencies]`) | 关键外部依赖 |
| :---: | :---: | :--- | :--- | :--- | :--- | :--- |
| 1 | L0 | [`engine-core`](../crates/engine-core/Cargo.toml) | *（无）* | *（无）* | *（无）* | `anyhow`, `bytemuck`, `glam`, `serde`, `serde_json` |
| 2 | L0 | [`engine-jobs`](../crates/engine-jobs/Cargo.toml) | `engine-core` | *（无）* | *（无）* | `anyhow`, `crossbeam-channel`, `rayon` |
| 3 | L0 | [`engine-telemetry`](../crates/engine-telemetry/Cargo.toml) | `engine-core`*, `engine-jobs`* (`bridge`) | *（无）* | *（无）* | `crossbeam-channel`* (`bridge`) |
| 4 | L0 | [`engine-shader-build`](../crates/engine-shader-build/Cargo.toml) | *（无）* | *（无）* | *（无）* | *（零依赖，仅 `std`）* |
| 5 | L1 | [`engine-assets`](../crates/engine-assets/Cargo.toml) | `engine-core` | *（无）* | *（无）* | `anyhow`, `bytemuck`, `crc32fast`, `glam`, `gltf`, `image`, `lz4_flex`, `serde`, `serde_json`, `sha2`, `tempfile` |
| 6 | L1 | [`engine-procgen`](../crates/engine-procgen/Cargo.toml) | `engine-assets` | *（无）* | *（无）* | `glam`, `serde` |
| 7 | L1 | [`engine-world`](../crates/engine-world/Cargo.toml) | `engine-core`, `engine-jobs` | *（无）* | *（无）* | `anyhow`, `bytemuck`, `crc32fast`, `glam`, `postcard`, `serde`, `serde_json` |
| 8 | L1 | [`engine-physics`](../crates/engine-physics/Cargo.toml) | `engine-assets`, `engine-core` | *（无）* | *（无）* | `anyhow`, `crossbeam-channel`, `glam`, `rapier3d` |
| 9 | L1 | [`engine-mover`](../crates/engine-mover/Cargo.toml) | `engine-core`, `engine-physics` | *（无）* | *（无）* | `glam`, `serde` |
| 10 | L1 | [`engine-uaf`](../crates/engine-uaf/Cargo.toml) | `engine-assets`, `engine-core`, `engine-jobs` | `engine-mover`, `engine-physics` | *（无）* | `anyhow`, `glam`, `serde`, `serde_json`（dev: `tempfile`） |
| 11 | L2 | [`engine-rhi`](../crates/engine-rhi/Cargo.toml) | *（无）* | *（无）* | *（无）* | `anyhow`, `bytemuck`（零 `ash` / 零 WSI） |
| 12 | L2 | [`engine-rhi-vulkan`](../crates/engine-rhi-vulkan/Cargo.toml) | `engine-core`, `engine-rhi`, `engine-telemetry` | *（无）* | *（无）* | `anyhow`, `ash`, `bytemuck`, `crossbeam-channel`, `gpu-allocator`, `raw-window-handle`, `serde`, `serde_json` |
| 13 | L2 | [`engine-render-core`](../crates/engine-render-core/Cargo.toml) | `engine-assets`, `engine-core`, `engine-jobs`, `engine-rhi`, `engine-rhi-vulkan`, `engine-telemetry`, `engine-world` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck`, `glam`, `postcard`, `serde`, `tempfile` |
| 14 | L3 | [`render-geometry`](../crates/render-geometry/Cargo.toml) | `engine-render-core`, `engine-rhi` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 15 | L3 | [`render-material`](../crates/render-material/Cargo.toml) | `engine-assets`, `engine-render-core`, `engine-rhi` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 16 | L3 | [`render-shadow`](../crates/render-shadow/Cargo.toml) | `engine-render-core`, `engine-rhi`, `engine-rhi-vulkan` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 17 | L3 | [`render-lighting`](../crates/render-lighting/Cargo.toml) | `engine-render-core`, `engine-rhi` | `engine-rhi-vulkan` | `engine-shader-build` | `anyhow`, `bytemuck` |
| 18 | L3 | [`render-denoise`](../crates/render-denoise/Cargo.toml) | `engine-render-core`, `engine-rhi` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 19 | L3 | [`render-effects`](../crates/render-effects/Cargo.toml) | `engine-render-core`, `engine-rhi` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 20 | L3 | [`render-post`](../crates/render-post/Cargo.toml) | `engine-render-core`, `engine-rhi` | *（无）* | `engine-shader-build` | `anyhow`, `bytemuck` |
| 21 | L3 | [`render-ngx`](../crates/render-ngx/Cargo.toml) | `engine-render-core`, `engine-rhi-vulkan` | *（无）* | `cc`* (`sdk`) | `anyhow`, `ash`* (`sdk`) |
| 22 | L4 | [`engine-runtime`](../crates/engine-runtime/Cargo.toml) | `engine-assets`, `engine-core`, `engine-jobs`, `engine-mover`, `engine-physics`, `engine-render-core`, `engine-rhi-vulkan`, `engine-telemetry`, `engine-uaf`, `engine-world`, `render-denoise`, `render-effects`, `render-geometry`, `render-lighting`, `render-material`, `render-post`, `render-shadow` | *（无内部；ext: `tempfile`）* | *（无）* | `anyhow`, `crossbeam-channel`, `glam`, `raw-window-handle`, `serde`, `serde_json` |
| 23 | L4 | [`engine-ui`](../crates/engine-ui/Cargo.toml) | `engine-telemetry` (`bridge`) | `engine-runtime` | *（无）* | `anyhow`, `gpui (=0.2.2)`, `raw-window-handle`, `windows-sys` |
| 24 | L5 | [`scene-afterlight`](../scenes/afterlight/Cargo.toml) | `engine-assets`, `engine-core`, `engine-mover`, `engine-physics`, `engine-runtime`, `engine-uaf`, `engine-world` | *（无）* | *（无）* | `anyhow`, `glam`, `serde`, `serde_json` |
| 25 | L5 | [`scene-meadow`](../scenes/meadow/Cargo.toml) | `engine-assets`, `engine-core`, `engine-mover`, `engine-physics`, `engine-render-core`, `engine-runtime`, `engine-uaf`, `engine-vfx`, `engine-world` | *（无）* | *（无）* | `anyhow`, `glam` |
| 26 | L5 | [`citadel-studio`](../apps/citadel-studio/Cargo.toml) | `engine-assets`, `engine-baker`, `engine-core`, `engine-harness`, `engine-render-core`, `engine-runtime`, `engine-uaf`, `engine-ui`, `engine-world`, `render-ngx`, `scene-afterlight`, `scene-meadow` | `engine-mover`, `engine-rhi-vulkan` | *（无）* | `anyhow`, `crossbeam-channel`, `glam`, `image`, `serde_json` |

> **关键观察**：
> - `engine-runtime` 不依赖 `engine-ui`、`render-ngx`、`engine-procgen` 或任何 `scene-*`；
> - `citadel-studio` 是全仓库**唯一**同时装配 `engine-runtime`、`engine-ui`、`render-ngx`、`scene-afterlight` 与 `scene-meadow` 的顶层组合根（Composition Root）。

---

## 4. 禁止依赖矩阵（Forbidden-Edge Matrix）

下表直观呈现 CI 守卫 [`module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 与分层约定对生产依赖方向（行 $\to$ 列）的强制约束：

- **禁止（CI 硬断言）**：标记为 `X (Rule k)`，违反即令 `module_boundaries` 失败；
- **允许（生产依赖）**：标记为 `OK`；
- **仅限特例 / 可选特性 / dev-dep**：括号注明条件。

| 源 Crate（行 $\to$ 列） | `engine-core` / `jobs` | `engine-telemetry` | `engine-world` | `engine-physics` / `mover` | `engine-uaf` | `engine-rhi` | `engine-rhi-vulkan` / `ash` | `engine-render-core` | `render-*` 兄弟包 | `scene-*` |
| :--- | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`engine-telemetry`** | OK (`bridge`) | — | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R1)** |
| **`engine-ui`** | **X (R4)** | OK (`bridge`) | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R4)** | **X (R1)** |
| **`engine-world`** | OK | — | — | **X (R6)** | **X (R6)** | — | — | **X (R6)** | — | **X (R1)** |
| **`engine-uaf`** | OK | — | — | **X (R5)** *(dev OK)* | — | — | — | — | — | **X (R1)** |
| **`engine-render-core`** | OK | OK | OK | — | — | OK | OK (vulkan) | — | **X (R2)** | **X (R1)** |
| **`render-material` / `lighting` / `denoise` / `effects` / `post`** | — | — | — | — | — | OK | **X (R3)** *(lighting dev OK)* | OK | **X (R2)** | **X (R1)** |
| **`render-geometry`** | — | — | — | — | — | OK | *当前零依赖* | OK | **X (R2)** | **X (R1)** |
| **`render-shadow`** | — | — | — | — | — | OK | OK (vulkan, 无 ash) | OK | **X (R2)** | **X (R1)** |
| **`render-ngx`** | — | — | — | — | — | — | OK (`vulkan_interop`; `ash` 仅 `sdk`) | OK | **X (R2)** | **X (R1)** |
| **`engine-runtime`** | OK | OK | OK | OK | OK | — | OK (vulkan) | OK | OK (核心 7 包) | **X (R1)** |
| **`scene-*`** | OK | — | OK | OK | OK | — | — | — | — | — |
| **`citadel-studio`** | OK | — | OK | *(dev: mover)* | OK | — | *(dev: vulkan)* | OK | OK (`render-ngx`) | OK |

---

## 5. 不破坏边界的开放式扩展点指南

当需要为引擎或具体游戏新增能力时，必须遵循下表对应的开放式契约与注册点，避免在错误层级硬编码枚举或新增跨层依赖：

| 扩展需求 | 正确扩展接口与所属 Crate | 遵循的边界原则 |
| :--- | :--- | :--- |
| **自定义实体高频率位标签** | `engine_core::EntityTags::register_custom("MY_TAG")`（动态分配 `40..128` 共 88 个无冲突槽位） | 无需修改 `engine-core` 源码，跨场景零位冲突 |
| **自定义资产类型** | 为任意类型实现 `engine_assets::Asset` 并存入类型擦除 `AssetRegistry` | `engine-assets` 无需感知业务资产具体结构 |
| **自定义材质着色模型 / 字节码图** | 注册 `engine_assets::ShadingModel` + `MaterialGraph` / `SurfaceProgram`，在 `render-material` 通过 `MaterialPassRegistry` 与开放 `MaterialBinId` 挂载 | 保持 `engine-assets` 与渲染器解耦 |
| **自定义角色移动模式 / 叠加层** | 通过 `engine_mover::ModeId::from_name(...)`（$\ge 1024$ 空间）实现 `MovementMode` / `LayeredMove` | 仅依赖 `engine-mover` + `engine-physics` 查询 trait |
| **自定义动画状态 / Trait / 节点操作** | `engine_uaf::AnimState` 驻留自定义状态、`TraitRegistry` 注册 `AnimOp` / `AnimationTrait` / `StateTreeTask` | `engine-uaf` 严禁引入 `engine-mover` / `engine-physics` |
| **新增渲染特性 Pass / 瞬态资源** | 创建新 `render-*` 包（仅依赖 `engine-render-core` + `engine-rhi`，本地 `build.rs` 调 `engine-shader-build`），用 `FeatureStorage`、`PipelineRegistry`、`RenderBlackboard` 与 `declare_transient_image`，在 `engine-runtime` 中注册进 `RenderSystemGraph` | 满足 Rule 2（零 `render-*` 互依）与 Rule 3（零直连 Vulkan） |
| **接入外部 GPU 重建 / SDK 插件** | 实现 `engine_render_core::reconstruction::ReconstructionProvider` + `engine_rhi::ExtensionRequest` + `ExternalKernel`（附强制 `fallback_pipeline`），仅在宿主 `citadel-studio` 注入工厂 | 满足 Rule 2 与零核心 SDK 污染 |
| **新增自定义游戏世界系统** | 在场景构建期向 `engine_runtime::WorldSystemGraph::add(SystemSpec, ...)` 声明逻辑 `reads`/`writes` 挂载 `SceneJob` | 不修改 `engine-world` 或 `engine-runtime` 内置图 |
| **新增 Studio 侧边栏面板 / 遥测字段 / UI 命令** | 面板实现 `engine_ui::StudioPanel`；后端向 `TelemetrySnapshot::sections`（`TelemetrySections`）写入只读结构，UI 经 `UiCommand::new(MyCmd)` 发送至 GT | 严格守卫 Rule 4（`engine-ui` 仅依赖 `engine-telemetry`） |
| **新增完整场景包** | 在 `scenes/<name>/` 创建 `scene-<name>` Crate，仅暴露 `register(&mut SceneRegistry<SceneClock>)`，在 `apps/citadel-studio/src/packages.rs` 注册 | 严格守卫 Rule 1（零场景归属倒置） |

---

## 6. 边界验证命令

```powershell
# 运行 CI 静态生产依赖边界守卫测试（6 条硬红线全覆盖）
cargo test --locked -p engine-runtime --test module_boundaries

# 验证 engine-telemetry 默认零依赖编译与 bridge 特性编译
cargo check --locked -p engine-telemetry
cargo check --locked -p engine-telemetry --features bridge

# 验证 render-ngx 默认零 SDK / 零 ash 桩编译
cargo check --locked -p render-ngx
```
