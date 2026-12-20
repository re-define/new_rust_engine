# 全部 25 个工作区模块手册索引

[项目首页](../README.md) · [引擎全景架构](architecture.md) · [模块边界与扩展](module-boundaries.md) · [UAF 动画运行时](uaf.md) · [运行与排查](operations.md) · [光照手册](lighting/README.md)

工作区清单 [Cargo.toml](../Cargo.toml) 中的 **25 个 Crate** 按 5 层单向依赖组织，每个模块均对应独立手册，涵盖**模块职责、核心架构与数据结构、运行时执行流程、依赖边界与 Cargo 验证命令**。

```mermaid
flowchart TB
  subgraph L0["L0 · 基础、并发与遥测 (3)"]
    core["engine-core"]
    jobs["engine-jobs"]
    tel["engine-telemetry"]
  end

  subgraph L1["L1 · 资产、程序化、世界与模拟域 (6)"]
    assets["engine-assets"]
    procgen["engine-procgen"]
    world["engine-world"]
    physics["engine-physics"]
    mover["engine-mover"]
    uaf["engine-uaf"]
  end

  subgraph L2["L2 · 后端无关 RHI、着色器构建与渲染核心 (4)"]
    rhi["engine-rhi"]
    vk["engine-rhi-vulkan"]
    sbuild["engine-shader-build (build-dep)"]
    rcore["engine-render-core"]
  end

  subgraph L3["L3 · 独立可替换渲染功能包 · 互不依赖 (8)"]
    rgeom["render-geometry"]
    rmat["render-material"]
    rshd["render-shadow"]
    rlgt["render-lighting"]
    rden["render-denoise"]
    refx["render-effects"]
    rpost["render-post"]
    rngx["render-ngx"]
  end

  subgraph L4["L4 · 运行时、界面、场景与宿主 (4)"]
    rt["engine-runtime"]
    ui["engine-ui"]
    scene["scene-afterlight"]
    app["citadel-studio"]
  end

  core --> jobs & assets & world & physics & mover & uaf & vk & rcore
  jobs --> world & uaf & rcore
  tel --> vk & rcore & ui
  assets --> procgen & physics & uaf & rcore & rmat
  physics --> mover
  world --> rcore
  rhi --> vk & rcore & rgeom & rmat & rshd & rlgt & rden & refx & rpost
  sbuild -. "build.rs" .-> rcore & rgeom & rmat & rshd & rlgt & rden & refx & rpost
  vk --> rcore & rshd & rngx
  rcore --> rgeom & rmat & rshd & rlgt & rden & refx & rpost & rngx
  L1 --> rt
  L2 --> rt
  rgeom & rmat & rshd & rlgt & rden & refx & rpost --> rt
  rt --> scene & app
  ui & rngx & scene --> app
```

---

## 1. 基础、并发与遥测层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [engine-core](modules/engine-core.md) | 引擎最小公共内核：身份、开放标签、块内存、统一时间、系统图、运动契约与追踪 | `EntityId`、`AssetHandle`、`EntityTags` + `TagRegistry`（88 自定义位）、`WorldMemoryArena`（64 KiB）、`EngineClock`（60 Hz + `alpha`）、`SystemGraph<T>`、`TraversalMotion`、`MotionProgram`、`Trace` | 无（工作区根） |
| [engine-jobs](modules/engine-jobs.md) | 并发计算线程池、无锁三缓冲与优先级异步磁盘 IO | `WorkerPool`、`TripleBuffer`、`IoPool`、`IoLane`、`IoTicket<T>`（句柄缓存与滴答老化队列） | `engine-core` |
| [engine-telemetry](modules/engine-telemetry.md) | 跨线程性能/显存观测与开放 UI/GT 无锁通信桥 | `GpuFrame`、`RenderMemoryStats`、`MemoryPressure`；`bridge` 特性提供 `UiBridge`/`EngineBridgeEnd`、类型擦除 `UiCommand`、`TelemetrySections` 与 `TelemetrySnapshot` | 默认零依赖；`bridge` 依赖 `engine-core`、`engine-jobs` |

---

## 2. 资产、程序化与世界分区层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [engine-assets](modules/engine-assets.md) | 开放资产注册表、开放着色模型、材质图编译、纹理/SVT 与虚拟几何离线烘焙 | `AssetRegistry`（4096 项修订日志）、开放 `ShadingModel` + `MaterialSchemaRegistry` + `MaterialParam`、`MaterialGraph`/`SurfaceProgram`、`.vtex` v5 BC5/BC7 烘焙、`.ndag` v12 混合三角+SGGX 体素 DAG、glTF 装载、12 骨植被风动 | `engine-core` |
| [engine-procgen](modules/engine-procgen.md) | 纯 Rust CPU 程序化植被、岩石地质、生态位分布与虚拟几何烘焙 | `FoliageRecipe`、`GeologyRecipe`、`evaluate_pcg_chunk`、`bake_cluster_lod_and_voxels`（共享确定性 `Rng`） | `engine-assets` |
| [engine-world](modules/engine-world.md) | 双索引世界存储（空间 SoA + 分页原型 ECS）、并行调度与世界分区流送 | `World`、64 KiB 空间块（736 实体/块）、32 KiB 组件原型页、`Schedule`（10 相位）、`StreamPlan`/`.wcell` v2 流送、`RepresentationIndex` HLOD | `engine-core`、`engine-jobs` |

---

## 3. 物理、角色移动与 UE6 UAF 动画层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [engine-physics](modules/engine-physics.md) | 同步空间查询树（静/动分离 `Qbvh`）与 1 帧异步 Rapier 刚体求解器（LWC 浮动原点） | `QueryWorld`/`QueryView`（`statics`/`dynamics` 双 `Qbvh`、64 编辑懒平衡、子步运动学插值与全过滤对齐）、`RapierBackend`（128 m 量化原点/球形关节驱动/按需 CCD）、`PhysicsThread`（回收复用 `PhysicsInputBuffer`/`PhysicsOutputBuffer`） | `engine-assets`、`engine-core` |
| [engine-mover](modules/engine-mover.md) | Mover 2.0 角色 60 Hz 确定性移动、开放移动模式、障碍翻越与轨迹预测 | `MoverComponent`、`MoverSyncState`、开放 `ModeId` + `MovementMode`（内建走/落/滑铲/翻越 + `register_mode` 自定义模式）、`LayeredMove`（`DashMove`）、`StepGraph`、`TrajectoryPrediction` | `engine-core`、`engine-physics` |
| [engine-uaf](modules/engine-uaf.md) | UE6 风格 UAF 动画运行时、抽象骨架解耦、Pose Search、StateTree、Chooser 与骨架 LOD | `UafModule`/`UafModuleInstance`、`AbstractSkeleton`/`AttributeSchema`/`BoneSpace`、`JointPlan` 逐角色骨架 LOD、`PoseCadence` 迟滞降频、`PoseSearch`（PCA KD-Tree/VP-Tree/Event-Tag）、开放 `AnimState` + `TraitRegistry`、`EvaluationGraph`/`StateTree`/`Chooser`/`ProxyTable`/`EvaluationVm`、`FullBodyRig` | `engine-assets`、`engine-core`、`engine-jobs`（测试期含 mover/physics） |

---

## 4. 图形 RHI、着色器构建与渲染核心层（4 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [engine-rhi](modules/engine-rhi.md) | 后端无关渲染硬件接口（RHI）契约，零 `ash`/`gpu-allocator`/WSI 依赖 | 不透明句柄（`BufferHandle`/`ImageHandle`/`PipelineHandle` 等）、格式/用途/屏障描述（`BarrierPlan`/`DynamicRenderingPassDesc`）、`ComputePipelineDesc`/`GraphicsPipelineDesc`、`RenderEncoder`/`ImmediateEncoder`、`RayTracingBackend`/`ExtensionRequest`、`SwapchainConfig`/`PresentMode` | 无（仅外部 `anyhow`/`bytemuck`） |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | 基于 Vulkan 1.3 实现 `engine-rhi`：Bindless、跨平台表面、持久化管线缓存、多队列 RHI 线程与 NV 簇光追 | `VulkanDevice`（隐藏 `ash::vk`，仅保留 `vulkan_interop` 窄接口）、跨平台 `VulkanSwapchain`（`raw-window-handle` + HDR）、`PipelinePool`（磁盘 `VkPipelineCache`）、`BindlessHeap`、`GpuBuffer`/`GpuImage`/`TransientMemoryHeap`、`MegaDevice`（`SharedClusterTemplate`/`SharedScratchPool`/`compile_trusted`）、`RhiThread`、`GpuProfiler`、`ResourceValidation` | `engine-core`、`engine-rhi`、`engine-telemetry` |
| [engine-shader-build](modules/engine-shader-build.md) | 构建期 Slang → SPIR-V 1.6 增量并行编译工具（各渲染包 `build-dependencies`） | `ShaderTarget`、`compile_crate_shaders`、自动生成共享 `engine_layout.slang`、传递 `#include`/`import` 监听 `emit_transitive_shader_watches`、Mesh Shader 片段 `PerPrimitiveEXT` SPIR-V 补丁注入 | 无（零工作区依赖，纯标准库构建工具） |
| [engine-render-core](modules/engine-render-core.md) | 双 ECS 快照提取、去中心化管线/资源注册、静态场景/HLOD、GPU Scene、SVT/NDAG 流送、光追场景与动态 1D 区间 RDG | `ExtractionCache`、`StaticScene`、`GpuSceneCache`（`SharedGpuScratch` 跨槽共享）、`PipelineRegistry`、`FeatureStorage`、`TransientTargetPool`/`pack_transient_intervals`（动态 1D 区间别名）、`RayScene`（`SharedWindAsset` 共享风动模板）、`GeometryStreamingSystem`、`VirtualTextureSystem`、`RenderSystemGraph`、`GpuSystemGraph`、`Reconstruction`（自身 `build.rs` 仅编译 `ray_skin` 与烘焙 STBN） | `engine-assets`、`engine-core`、`engine-jobs`、`engine-rhi`、`engine-rhi-vulkan`、`engine-telemetry`、`engine-world`；`build-dep`: `engine-shader-build` |

---

## 5. 独立可替换渲染功能层（8 个包，彼此零依赖）

7 个核心功能包均在各自 `build.rs` 中通过 `engine-shader-build` 编译专属 Slang 着色器，经 `PipelineRegistry` 与 `FeatureStorage` 拥有专属管线与状态，并向 `RenderSystemGraph` / `GpuSystemGraph` 注册 Pass：

| 模块 | 核心作用 | 关键 Pass / 系统与核心特性 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [render-geometry](modules/render-geometry.md) | 两阶段 Hi-Z 遮挡剔除与混合硬件/软光栅/MeshShader 64-bit VisBuffer | `VisibilityStage`（13 阶段：`Main` + `Recovery`、BVH8 遍历、深度分桶、HW/SW 光栅、双次 Hi-Z）；**零 `engine-rhi-vulkan` 依赖**，经 `RenderEncoder` 录制二级命令 | `engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-material](modules/render-material.md) | 基于 VisBuffer 的开放式分桶延迟着色、运动向量与 SVT 反馈 | `MaterialStage`（`Clear` → `Count` → `Reserve` → `Scatter` → 间接 `Shade`）、开放 `MaterialBinId` 与 `MaterialPassRegistry`（`add_material_systems_with`） | `engine-assets`、`engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-shadow](modules/render-shadow.md) | 主方向光硬件光追阴影与惰性 256 页虚拟阴影图（VSM）+ 远景级联回退 | `RayShadows` 或 `Vsm`（15 阶段分页标记、分配、簇剔除、物理深度光栅与掩码解析）；`VsmShadowState` 存入 `FeatureStorage`，光追主光开启时不分配（省约 118 MiB） | `engine-render-core`、`engine-rhi`、`engine-rhi-vulkan`；`build-dep`: `engine-shader-build` |
| [render-lighting](modules/render-lighting.md) | 天空/云 LUT、GTAO、灯光网格、MegaLights 直接光、表面缓存与 GI12/辐照度场 | `SkyLut`、`Gtao`、`LightGrid`、`WorldLightGrid`、`WorldOccluders`、`DirectLighting`、`DirectFilter`、`LightingCache`、`Gi12`、`RadianceCache`/`IrradianceCache`、`IrradianceField` | `engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-denoise](modules/render-denoise.md) | 分信号时域累积滤波与 3×3 边缘保持 À-trous 漫反射合成 | `Temporal::Shadow`、`RelaxAtrousDenoiser`、`Temporal::Reflection` | `engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-effects](modules/render-effects.md) | 体积雾、混合光追反射/透射、大气合成与程序化粒子 | `Atmosphere`（160×90×64 Froxel）、`Reflections`、`Transmission`、`WorldScatter`、`ParticleStage` | `engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-post](modules/render-post.md) | 重建引导图、原生 TAA / 外部重建派发、自动曝光、Dual-Kawase 泛光与色调映射 | `ReconstructionGuides`、`PostStage`（`Reconstruct` → `Histogram`/`Adapt` → 6 级 `Bloom` → `Tonemap`） | `engine-render-core`、`engine-rhi`；`build-dep`: `engine-shader-build` |
| [render-ngx](modules/render-ngx.md) | 可选 NVIDIA NGX Vulkan 后端（DLAA / DLSS / 光线重建 RR）与热回退 | `create()`、`native::Provider`、C++ FFI `bridge.cpp`（通过 `engine_rhi_vulkan::vulkan_interop` 获取最小原生句柄；默认零 SDK 链接，`--features sdk` 启用） | `engine-render-core`、`engine-rhi-vulkan`（`sdk` 特性另加 `ash`、`cc`） |

---

## 6. 运行时编排、界面、场景与宿主应用层（5 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 工作区生产依赖 |
| --- | --- | --- | --- |
| [engine-runtime](modules/engine-runtime.md) | 引擎运行时总装：`WorldSystemGraph`、默认渲染管线装配、物理/动画/渲染线程编排 | `EngineRuntime`、`PreparedSurface`、`WorldSystemGraph`、`default_render_systems()`、`RenderThread`、`RotationMotor`、`AgentSets`、`BodyBindings`、`PhysicalPose`、`PosePublication`、`RigConsumers`、`SceneRegistry`、`CameraController` | `engine-*`（除 `engine-ui`、`engine-procgen`、`engine-rhi` 间接经 vulkan、`engine-shader-build`）与全部 7 个核心 `render-*` |
| [engine-ui](modules/engine-ui.md) | 基于 `gpui 0.2.2` 的非阻塞 Studio 调试界面与平台无关 Vulkan 视口桥 | `StudioView`、`launch_gpui_studio`、`ViewportSurface`（`Win32Viewport` / `HeadlessViewport`；3 面板：分区地图/检查器、控制、GPU Pass 与显存分析） | 仅 `engine-telemetry`（`bridge`） |
| [scene-afterlight](modules/scene-afterlight.md) | Afterlight · 潮汐港场景资产装配、昼夜天光、往返列车与派送员编排 | `register()`、`Library`、区块蓝图展开、`AfterlightTransit`、`AfterlightSky`、`Delivery`/`Performer` 行为 | `engine-assets`、`engine-core`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-runtime`、`engine-world` |
| [scene-kovir](modules/scene-kovir.md) | Kovir · 瓦尔德雷斯特峡湾演示场景（仿《巫师 4》演示）：4 层雪线地形、风动针叶林、北欧渔港集市与双骨架骑乘/村民动画 | `register()`、`KovirSky`、`GpuWorldSurfaceParams` 雪线、`HorseRide`（26 骨 `KelpieRider`）与 `MarketWalker`（64 名 13 骨北欧村民） | `engine-assets`、`engine-core`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-runtime`、`engine-world` |
| [citadel-studio](modules/citadel-studio.md) | 独立可执行宿主：交互视口、基准测试、离线烘焙、系统图、抓帧、闪烁审计与录像 | 10 种 CLI 运行模式、`packages` 组合根、`bake`、`benchmark`、`capture`、`video`、`graphs`、`stream_report` | `engine-assets`、`engine-core`、`engine-render-core`、`engine-runtime`、`engine-uaf`、`engine-ui`、`engine-world`、`render-ngx`、`scene-afterlight`、`scene-kovir` |

---

## 按问题快速追踪路径

| 观察到的现象 | 推荐阅读顺序 |
| --- | --- |
| 远处街区随镜头升高出现或替换 HLOD | [engine-world](modules/engine-world.md) → [engine-render-core](modules/engine-render-core.md) → [render-geometry](modules/render-geometry.md) |
| 角色停住抖动、脚滑、穿墙或转身肢体拖尾 | [engine-physics](modules/engine-physics.md) → [engine-mover](modules/engine-mover.md) → [engine-uaf](modules/engine-uaf.md) → [engine-runtime](modules/engine-runtime.md) → [render-material](modules/render-material.md) |
| 动画图事件时机、骨架 LOD 或 Motion Matching 选片异常 | [UAF 专题](uaf.md) → [engine-uaf](modules/engine-uaf.md) → [engine-runtime](modules/engine-runtime.md) |
| 新增着色器、自定义渲染 Pass 或扩展后端接口 | [engine-shader-build](modules/engine-shader-build.md) → [engine-rhi](modules/engine-rhi.md) → [engine-render-core](modules/engine-render-core.md) → [模块边界](module-boundaries.md) |
| 固定镜头灯光、阴影或反射闪烁 | [citadel-studio](modules/citadel-studio.md) → [render-shadow](modules/render-shadow.md) → [render-lighting](modules/render-lighting.md) → [render-denoise](modules/render-denoise.md) → [render-effects](modules/render-effects.md) |
| 单 Pass 不慢但整体帧率偏低或显存异常 | [engine-runtime](modules/engine-runtime.md) → [engine-render-core](modules/engine-render-core.md) → [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) → [engine-telemetry](modules/engine-telemetry.md) |

核对完整工作区 25 包关系与场景发现：

```powershell
cargo metadata --locked --no-deps --format-version 1
cargo run --release --locked -p citadel-studio -- --list-scenes
```
