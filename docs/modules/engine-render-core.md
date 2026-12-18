# engine-render-core · 双 ECS 快照、静态场景/HLOD、GPU Scene、流送与 RDG 编译器

[模块索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [渲染架构](../rendering.md) · [系统图](../system-graphs.md) · [模块边界](../module-boundaries.md)

## 1. 模块作用与定位

`engine-render-core` 是连接游戏世界（`engine-world` + `engine-assets`）、7 个独立渲染功能包（`render-*`）与底层硬件（`engine-rhi-vulkan`）的核心渲染中台，负责五大关键机制：
1. **增量渲染快照提取与静态块/HLOD 复用**：`ExtractionCache` 与 `StaticScene` 将 World ECS 的实体、蒙皮、光源和 HLOD 切面投影为不可变 `RenderSnapshot`，未变更的静态块直接跨帧零拷贝复用。
2. **统一着色器与 ABI 契约**：`build.rs` 根据 [layout.rs](../../crates/engine-render-core/src/layout.rs) 生成 `engine_layout.slang`，并行调用 `slangc` 编译全引擎 131 条管线（105 计算 + 14 光追 + 12 光栅），保证 CPU 结构体与 GPU 着色器字节级一致。
3. **GPU Scene 与双流送系统**：管理全局实例/网格/材质/蒙皮/光源缓冲、`.ndag` 虚拟几何分页流送（`GeometryStreamingSystem`）、`.vtex` 稀疏虚拟纹理流送（`VirtualTextureSystem`）与光追加速结构（`RayScene`）。
4. **两层渲染图编译**：逻辑层 `RenderSystemGraph` 合并所有功能包的 `RenderRequests` 并排序；帧内物理层 `GpuSystemGraph`（RDG）执行死 Pass 裁剪、4 块瞬态显存堆别名验证、异步计算波次切分、Read→Read 屏障消除与 Split Barrier 降级，输出 `RhiFramePacket`。
5. **外部重建抽象**：提供 `ReconstructionProvider` 与 `GuideImages` 接口，令 `render-post` 无需依赖 `render-ngx` 即可调度 DLAA/DLSS/RR 并在出错时自动回退。

---

## 2. 核心架构与文件布局

| 子模块 / 文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [build.rs](../../crates/engine-render-core/build.rs) & [shader_catalog.rs](../../crates/engine-render-core/src/shader_catalog.rs) & [layout.rs](../../crates/engine-render-core/src/layout.rs) | 131 条管线清单、ABI 步长与标志常量 | 编译期导出 `engine_layout.slang`、并行编译 Slang→SPIR-V 1.6、修补 Mesh→Frag `PerPrimitiveEXT` 并烘焙 `stbn.rgba8` 蓝噪声 |
| [snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) & `snapshot/{extract/*,columns,atmosphere,shadow}.rs` | `ExtractionCache`、`RenderSnapshot`、`RenderScene`、`CameraSnapshot`、`SnapshotBuffers` | 追踪块头版本与 ECS 变更刻，复用 `StaticBlock` 与退役 `SnapshotBuffers`，向渲染线程移交不可变帧列 |
| [static_scene.rs](../../crates/engine-render-core/src/static_scene.rs) & `static_scene/{build,handoff,aggregate/*,archive/*}.rs` | `StaticScene`、`Handoffs`、`Archive` | 管理海量静态放置、`.hcut` HLOD 聚合缓存、`static.rpack` 按需读取与原始页/聚合页平滑交叉淡入淡出 |
| [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs) & `gpu_scene/{pipelines,targets,frame_buffers,instances,surfaces,systems,blocks,assemblies,light_history,lighting_luts,pools,programs,tables,traversal}.rs` | `GpuSceneCache`、`RenderPipelines`、`FrameRenderTargets`（4 块瞬态别名堆 `Heap A..D`）、`DynamicFrameBuffers`、`GpuMeshBuffers` | 管理全部 GPU 持久池、双缓冲帧槽缓冲、材质程序表、4 块瞬态显存别名堆与实时 VRAM 节省统计 |
| [geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs) & `geometry_streaming/{fixups,install,io,requests}.rs` | `GeometryStreamingSystem`、`PageBudgets`、`ViewHints` | 64 KiB 根页 + 128 KiB 流送页物理池管理：结合投影误差预取与 GPU 反馈，经 `IoPool` 异步拉取、应用 `FixupChunk` 修补、执行防子页驱逐父页保护并更新修订号 |
| [virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs) & `virtual_texture/{reads,upload}.rs` | `VirtualTextureSystem` | 解析屏幕 SVT 反馈瓦片、经 `IoPool` 异步读取 `.vtex` `TileBlock`、上传物理图集并重建页表 |
| [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) & `ray_scene/{surfaces,wind}.rs` & [cluster_templates.rs](../../crates/engine-render-core/src/cluster_templates.rs) | `RayScene`、`ClusterTemplate` | 按合并后的 `RayDemand` 驱动装配体、蒙皮、风动植被与静态块的 NV 簇加速结构 / BLAS 编译与 TLAS 上传 |
| [systems.rs](../../crates/engine-render-core/src/systems.rs) & [context.rs](../../crates/engine-render-core/src/context.rs) & [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) & [history.rs](../../crates/engine-render-core/src/history.rs) & [config.rs](../../crates/engine-render-core/src/config.rs) | `RenderSystemGraph`、`RenderSystem`、`RenderContext`、`RenderRequests`、`RenderBlackboard`、`HistoryValidity`、`RenderConfig` | 组织固定 CPU 前段与可插拔功能节点；管理命名逻辑资源与类型化自定义黑板槽；判定阴影/直接光/GI/反射/显示历史的局部失效 |
| [rdg.rs](../../crates/engine-render-core/src/rdg.rs) & `rdg/{plan,batches,lower,validation,capture}.rs` | `GpuSystemGraph`、`RdgImageAccess`、`RdgBufferUsage`、`RdgAliasRegion`、`RdgCompileReport` | 反向可达性死 Pass 裁剪、逐 Mip 布局追踪、`ComputeAtomicOverlap` UAV 重叠支持、跨堆别名冲突检测、`AsyncCompute` 波次划分与 `RhiFramePacket` 降级 |
| [reconstruction.rs](../../crates/engine-render-core/src/reconstruction.rs) | `ReconstructionProvider`、`Reconstruction`、`GuideImages`、`ExternalDispatch` | 外部图像重建后端协商、引导图分配与运行期自动回退 |

---

## 3. 渲染线程每帧执行流程

```mermaid
flowchart TD
  RX["1. 接收不可变 RenderSnapshot<br/>同步等待复用帧槽 (N - MAX_FRAMES_IN_FLIGHT)"] --> PRE["2. RenderSystemGraph 固定前段<br/>FeedbackReceive → AssetChanges → Geometry/SurfacePool → Skin/LightUpload"]
  PRE --> REQ["3. InstanceSync<br/>遍历全部 RenderSystem::request_resources() 合并 RayDemand 与 LightingDemand"]
  REQ --> STR["4. GeometryPrefetch → ViewUniforms → SceneTransfer<br/>→ SVT & GeometryStreaming 安装 → RayScene (BLAS/TLAS) → BindTargets"]
  STR --> REC["5. 执行全部启用的 Feature RenderSystem<br/>(render-geometry / material / shadow / lighting / denoise / effects / post)"]
  REC --> RDG["6. GpuSystemGraph::compile & lower<br/>死 Pass 裁剪 → 4 堆别名校验 → AsyncCompute 波次 → Sync2/SplitBarrier"]
  RDG --> PKT["7. 输出 RhiFramePacket + RdgCompileReport<br/>投递至 RhiThread，退役 SnapshotBuffers 归还 GT"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | `engine-assets`、`engine-core`、`engine-jobs`、`engine-rhi-vulkan`、`engine-telemetry`、`engine-world` |
| 外部依赖 | `anyhow`、`ash`、`bytemuck`、`glam`、`postcard`、`serde`、`tempfile` |
| 禁止依赖（CI 强制） | 任何 `render-*` 功能包与 `scene-*` |
| 上层使用者 | 全部 8 个 `render-*` 功能包、[engine-runtime](engine-runtime.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-render-core
```
覆盖 RDG 裁剪/别名/Split Barrier（`rdg/tests.rs`）、快照增量提取与运动历史（`snapshot/tests.rs`）、HLOD 切面与静态归档（`static_scene/*`）、虚拟几何流送与防驱逐（`geometry_streaming/tests.rs`）、SVT 流送与光学配置单测。
