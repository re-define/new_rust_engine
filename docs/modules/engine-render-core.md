# engine-render-core · 双 ECS 快照、静态场景/HLOD、GPU Scene、去中心化管线注册与动态 RDG 编译器

[模块索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [engine-rhi](engine-rhi.md) · [engine-shader-build](engine-shader-build.md) · [渲染架构](../rendering.md) · [系统图](../system-graphs.md) · [模块边界](../module-boundaries.md)

## 1. 模块作用与定位

`engine-render-core` 是连接游戏世界（`engine-world` + `engine-assets`）、独立渲染功能包（`render-*`）与底层硬件（`engine-rhi` + `engine-rhi-vulkan`）的核心渲染中台。经去中心化重构后，本包**不再垄断全引擎着色器与管线或静态硬编码瞬态堆**，而是专注于五大核心基础设施：
1. **增量渲染快照提取与静态块/HLOD 复用**：`ExtractionCache` 与 `StaticScene` 将 World ECS 的实体、蒙皮、光源和 HLOD 切面投影为不可变 `RenderSnapshot`，未变更的静态块直接跨帧零拷贝复用。
2. **去中心化管线编译与特性存储**：提供 [PipelineRegistry](../../crates/engine-render-core/src/pipeline_registry.rs)（基于 `WorkerPool` 并行编译与持久化 `VkPipelineCache`）和类型安全的 `FeatureStorage`（区分持久资源与随视口缩放自动通过 `DeferredDeletionQueue` 退役的分辨率相关资源），各 `render-*` 包按需自管自身着色器、管线与私有缓冲；本包 `build.rs` 仅编译 1 个共享核心着色器（`ray_skin.slang`）并并行烘焙 `stbn.rgba8` 蓝噪声图集。
3. **GPU Scene、双流送与共享模板光追场景**：管理全局实例/网格/材质/蒙皮/光源缓冲、`.ndag` 虚拟几何分页流送（`GeometryStreamingSystem`）、`.vtex` 稀疏虚拟纹理流送（`VirtualTextureSystem`）与 `RayScene`（支持每 `AssetId` 编译一次的 `SharedWindAsset`、`WindSlotBatch` 单调容量桶、`Slot::wind_scratch` 复用暂存池及共享 `topology` 指针的 48B `Header`）。
4. **两层渲染图编译与动态 1D 区间瞬态堆别名**：逻辑层 `RenderSystemGraph` 合并所有功能包的 `RenderRequests` 与自定义 `TransientImageDesc` 并导出 `TransientLifetimePlan`；物理层 `GpuSystemGraph`（RDG）执行死 Pass 裁剪、基于 `pack_transient_intervals` 的自动 1D 寿命区间装箱别名、异步计算波次切分、Read→Read 屏障消除与 Split Barrier 降级，输出 `RhiFramePacket`。
5. **外部重建抽象与上层零 Vulkan 转发**：提供 `Reconstruction` / `ReconstructionProvider` / `GuideImages` 接口解耦 `render-post` 与 `render-ngx`，并重导出 `GpuBuffer` 使 `render-geometry` 等功能包无需直接依赖 `engine-rhi-vulkan`。

---

## 2. 核心架构与文件布局

| 子模块 / 文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [build.rs](../../crates/engine-render-core/build.rs) & [layout.rs](../../crates/engine-render-core/src/layout.rs) & [lighting_luts/blue_noise.rs](../../crates/engine-render-core/src/lighting_luts/blue_noise.rs) | `RAY_SKIN_COMP`、共享 ABI 常量、`stbn.rgba8` | 并行烘焙时空蓝噪声图集（源码哈希缓存避免改着色器时重烘）并通过 `engine-shader-build` 仅编译核心蒙皮着色器 `ray_skin` |
| [pipeline_registry.rs](../../crates/engine-render-core/src/pipeline_registry.rs) | `PipelineRegistry`、`FeatureStorage` | 去中心化管线编译注册表（`compile_compute_batch`/`compile_graphics_batch` + 持久化 `.vkcache`）与线程安全 `TypeMap` 特性资源容器（`get_or_init` / `get_or_init_extent` / `retire_extent_dependent`） |
| [snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) & `snapshot/{extract/*,columns,frame_column,atmosphere,shadow}.rs` | `ExtractionCache`、`RenderSnapshot`、`RenderScene`、`CameraSnapshot` | 追踪块头版本与 ECS 变更刻，复用 `StaticBlock` 与退役缓冲，向渲染线程移交不可变帧列 |
| [static_scene.rs](../../crates/engine-render-core/src/static_scene.rs) & `static_scene/{build,handoff,aggregate/*,archive/*}.rs` | `StaticScene`、`Handoffs`、`Archive` | 管理海量静态放置、`.hcut` HLOD 聚合缓存、`static.rpack` 按需流式读取与原始页/聚合页平滑交叉淡入淡出 |
| [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs) & `gpu_scene/{targets,frame_buffers,instances,surfaces,systems,blocks,assemblies,batches,light_history,lighting_luts,memory,pools,programs,tables,traversal}.rs` | `GpuSceneCache`、`FrameRenderTargets`（`BuiltInTransient` 13 个内置瞬态靶 + 持久屏靶）、`DynamicFrameBuffers`、`GpuMeshBuffers`、`HiZLayout` | 管理全局 GPU 持久池、双缓冲帧槽缓冲、材质程序表、动态装箱 `TransientTargetPool`、内存压力监控与实时 VRAM 节省统计 |
| [geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs) & `geometry_streaming/{fixups,install,io,requests}.rs` | `GeometryStreamingSystem`、`PageBudgets`、`GeomStreamStats` | 64 KiB 根页 + 128 KiB 流送页物理池管理：结合投影误差预取与 GPU 反馈，经 `IoPool` 异步拉取、应用 `FixupChunk` 修补、防子页驱逐父页保护并更新修订号 |
| [virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs) & `virtual_texture/{reads,upload}.rs` | `VirtualTextureSystem`、`RuntimeTileProducer` | 解析屏幕 SVT 反馈瓦片、经 `IoPool` 异步读取 `.vtex` 瓦片块、上传物理图集并重建页表 |
| [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) & `ray_scene/{surfaces,wind}.rs` & [cluster_templates.rs](../../crates/engine-render-core/src/cluster_templates.rs) | `RayScene`、`ClusterTemplate`、`SharedWindAsset`、`WindSlotBatch`、`Header`（48B） | 按合并 `RayDemand` 构建静/动态与风动植被 NV 簇加速结构与 TLAS：`SharedWindAsset` 每 `AssetId` 仅编译一次 NV 模板，各帧槽 `WindSlotBatch` 与 `Slot::wind_scratch` 仅实例化活跃姿态，共享 48B `Header.topology` 指针 |
| [systems.rs](../../crates/engine-render-core/src/systems.rs) & `systems/{output,stats}.rs` & [context.rs](../../crates/engine-render-core/src/context.rs) & [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) & [signals.rs](../../crates/engine-render-core/src/signals.rs) & [history.rs](../../crates/engine-render-core/src/history.rs) & [config.rs](../../crates/engine-render-core/src/config.rs) & [exposure.rs](../../crates/engine-render-core/src/exposure.rs) | `RenderSystemGraph`、`RenderSystem`、`RenderContext`、`RenderRequests`、`RenderBlackboard`、`SkyState`、`ExposureState`、`VsmResources`、`HistorySignal`、`RenderConfig` | 组织固定前段步骤与可插拔功能系统；通过类型化黑板与信号契约（`SkyState`/`ExposureState`/`VsmResources` 等）解耦各功能包并驱动局部历史失效判定 |
| [rdg.rs](../../crates/engine-render-core/src/rdg.rs) & [rdg/transient.rs](../../crates/engine-render-core/src/rdg/transient.rs) & `rdg/{plan,batches,lower,validation,capture}.rs` | `GpuSystemGraph`、`TransientTargetPool`、`TransientLifetimePlan`、`TransientImageDesc`、`pack_transient_intervals`、`RdgAliasRegion`、`RdgCompileReport` | 自动 1D 寿命区间贪心降序首次适应装箱别名、反向可达性死 Pass 裁剪、逐 Mip 布局追踪、`ComputeAtomicOverlap` UAV 重叠、`AsyncCompute` 波次划分、资源寿命验证与 `RhiFramePacket` 降级 |
| [reconstruction.rs](../../crates/engine-render-core/src/reconstruction.rs) & [reconstruction/images.rs](../../crates/engine-render-core/src/reconstruction/images.rs) | `Reconstruction`、`ReconstructionProvider`、`ReconstructionFrame`、`GuideImages`、`RayGuides` | 外部图像重建后端协商、分辨率与 Halton 抖动适配、引导图分配与运行期自动回退 |

---

## 3. 渲染线程每帧执行流程

```mermaid
flowchart TD
  RX["1. 接收不可变 RenderSnapshot\n同步等待复用帧槽 (N - MAX_FRAMES_IN_FLIGHT)"] --> PRE["2. RenderSystemGraph 固定前段\nFeedbackReceive → AssetChanges → GeometryPool / SurfacePool → SkinUpload / LightUpload"]
  PRE --> REQ["3. InstanceSync\n遍历全部 RenderSystem::request_resources() 合并 RayDemand 与 LightingDemand"]
  REQ --> STR["4. GeometryPrefetch → ViewUniforms → SceneTransfer\n→ TextureStreaming & GeometryStreaming → RayScene (SharedWindAsset / BLAS / TLAS) → BindTargets"]
  STR --> REC["5. 执行全部启用的 Feature RenderSystem\n各包从 PipelineRegistry / FeatureStorage 懒取管线与私有资源并写入 GpuSystemGraph"]
  REC --> RDG["6. GpuSystemGraph::compile & lower\n死 Pass 裁剪 → 动态 1D 区间瞬态堆别名校验 → AsyncCompute 波次 → Sync2 / SplitBarrier"]
  RDG --> PKT["7. 输出 RhiFramePacket + RdgCompileReport\n投递至 RhiThread, 退役缓冲归还游戏线程"]
```

- **自动动态瞬态别名**：`RenderSystemGraph::transient_lifetimes()` 扫描编译后的拓扑顺序，计算所有内置与插件通过 `declare_transient_image()` 声明的逻辑产品起止区间，再由 `pack_transient_intervals()` 按 Vulkan 兼容 `memory_type_bits` 自动分桶并在 `TransientMemoryHeap` 中执行 1D 区间装箱，无需任何手工堆划分或复用字符串提示。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-rhi](engine-rhi.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-telemetry](engine-telemetry.md)、[engine-world](engine-world.md) |
| 构建依赖 | [engine-shader-build](engine-shader-build.md) |
| 外部依赖 | `anyhow`、`bytemuck`（`min_const_generics`）、`glam`、`postcard`、`serde`、`tempfile`（无直接 `ash` 依赖） |
| 禁止依赖（CI 强制） | 任何 `render-*` 功能包与 `scene-*` |
| 上层使用者 | 全部 8 个 `render-*` 功能包、[engine-runtime](engine-runtime.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-render-core
```
覆盖动态瞬态区间装箱与 RDG 裁剪/别名/Split Barrier（`rdg/tests.rs`）、`FeatureStorage` 持久/分辨率退役生命周期（`pipeline_registry::tests`）、快照增量提取与运动历史（`snapshot/tests.rs`）、HLOD 切面与静态归档（`static_scene/*`）、虚拟几何流送与防驱逐（`geometry_streaming/tests.rs`）、SVT 流送与光学配置单测（`optics_tests.rs`）。
