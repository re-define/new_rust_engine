# 全部 23 个工作区模块手册索引

[项目首页](../README.md) · [引擎全景架构](architecture.md) · [模块边界与扩展](module-boundaries.md) · [UAF 动画运行时](uaf.md) · [运行与排查](operations.md) · [光照手册](lighting/README.md)

工作区清单 [Cargo.toml](../Cargo.toml) 中的 **23 个包** 均对应一篇独立且基于当前最新代码编写的详细手册，涵盖**模块作用、核心架构与数据结构、运行时执行流程、依赖边界以及验证命令**。

---

## 1. 基础、并发与遥测层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 向下依赖 |
| --- | --- | --- | --- |
| [engine-core](modules/engine-core.md) | 引擎最小公共内核：身份、块内存、时间、系统图、运动契约与追踪 | `EntityId`、`AssetHandle`、`WorldMemoryArena`(64KiB)、`EngineClock`(60Hz)、`SystemGraph<T>`、`TraversalMotion`、`MotionProgram`、`Trace` | 无（工作区根） |
| [engine-jobs](modules/engine-jobs.md) | 并发计算线程池、无锁三缓冲与优先级异步磁盘 IO | `WorkerPool`、`TripleBuffer`、`IoPool`、`IoLane`、`IoTicket<T>`（句柄缓存与滴答老化队列） | `engine-core` |
| [engine-telemetry](modules/engine-telemetry.md) | 跨线程性能、显存统计与 UI/GT 无锁通信桥 | `GpuFrame`、`RenderMemoryStats`、`MemoryPressure`；可选 `bridge` 特性提供 `UiBridge`/`EngineBridgeEnd`/`TelemetrySnapshot` | 默认零依赖；`bridge` 依赖 `engine-core`、`engine-jobs` |

---

## 2. 资产、程序化与世界分区层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 向下依赖 |
| --- | --- | --- | --- |
| [engine-assets](modules/engine-assets.md) | 开放资产注册表、材质图编译、纹理/SVT 与虚拟几何离线烘焙 | `AssetRegistry`(4096 修订日志)、`MaterialGraph`/`SurfaceProgram`、`.vtex` v5 BC5/BC7 烘焙、`.ndag` v12 混合三角+SGGX 体素 DAG、glTF 装载、12 骨植被风动 | `engine-core` |
| [engine-procgen](modules/engine-procgen.md) | 纯 Rust CPU 程序化植被、岩石地质、生态位分布与虚拟几何烘焙 | `FoliageRecipe`、`GeologyRecipe`、`evaluate_pcg_chunk`、`bake_cluster_lod_and_voxels`（共享确定性 `Rng`） | `engine-assets` |
| [engine-world](modules/engine-world.md) | 双索引世界存储（空间 SoA + 分页原型 ECS）、并行调度与世界分区流送 | `World`、64KiB 空间块(736 实体/块)、32KiB 组件原型页、`Schedule`(10 相位)、`StreamPlan`/`.wcell` v2 流送、`RepresentationIndex` HLOD | `engine-core`、`engine-jobs` |

---

## 3. 物理、角色移动与 UE6 UAF 动画层（3 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 向下依赖 |
| --- | --- | --- | --- |
| [engine-physics](modules/engine-physics.md) | 同步空间查询树与异步 Rapier 刚体求解器（LWC 浮动原点） | `QueryWorld`/`QueryView`(子步运动学插值)、`RapierBackend`(128m 量化原点/球形关节驱动/按需 CCD)、`PhysicsThread` | `engine-assets`、`engine-core` |
| [engine-mover](modules/engine-mover.md) | Mover 2.0 角色 60 Hz 确定性移动、障碍翻越与轨迹预测 | `MoverComponent`、`MoverSyncState`、`MovementMode`（走/落/滑铲/翻越）、`LayeredMove`(`DashMove`)、`StepGraph`、`TrajectoryPrediction` | `engine-core`、`engine-physics` |
| [engine-uaf](modules/engine-uaf.md) | UE6 风格 UAF 动画运行时、抽象骨架解耦、Pose Search、StateTree 与 Chooser | `UafModule`/`UafModuleInstance`、`AbstractSkeleton`/`AttributeSchema`/`BoneSpace`、`PoseSearch`(PCA KD-Tree/VP-Tree/Event-Tag)、`EvaluationGraph`/`StateTree`/`Chooser`/`ProxyTable`/`EvaluationVm`、`FullBodyRig` | `engine-assets`、`engine-core`、`engine-jobs`（测试期含 mover/physics） |

---

## 4. 图形 RHI 与渲染核心层（2 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 向下依赖 |
| --- | --- | --- | --- |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | Vulkan 1.3 硬件抽象、全局 Bindless、多队列 RHI 线程与 NV 簇光追 | `VulkanDevice`、`BindlessHeap`、`GpuBuffer`/`GpuImage`/`TransientMemoryHeap`、`MegaDevice`、`RhiThread`、`GpuProfiler`、`ResourceValidation` | `engine-core`、`engine-telemetry` |
| [engine-render-core](modules/engine-render-core.md) | 双 ECS 快照提取、静态场景/HLOD、GPU Scene、SVT/NDAG 流送与 RDG 编译器 | `ExtractionCache`、`StaticScene`、`GpuSceneCache`、`GeometryStreamingSystem`、`VirtualTextureSystem`、`RayScene`、`RenderSystemGraph`、`GpuSystemGraph`(RDG)、`Reconstruction` | `engine-assets`、`engine-core`、`engine-jobs`、`engine-rhi-vulkan`、`engine-telemetry`、`engine-world` |

---

## 5. 独立可替换渲染功能层（8 个包，彼此零依赖）

| 模块 | 核心作用 | 关键 Pass / 系统 | 向下依赖 |
| --- | --- | --- | --- |
| [render-geometry](modules/render-geometry.md) | 两阶段 Hi-Z 遮挡剔除与混合硬件/软光栅/MeshShader 64-bit VisBuffer | `VisibilityStage`（13 阶段：`Main` + `Recovery`、BVH8 遍历、桶排、HW/SW 光栅、双次 Hi-Z） | `engine-render-core`、`engine-rhi-vulkan` |
| [render-material](modules/render-material.md) | 基于 VisBuffer 的 7 类材质分桶延迟着色、运动向量与 SVT 反馈 | `MaterialStage`（`Clear` → `Count` → `Reserve` → `Scatter` → 7 路间接 `Shade`） | `engine-assets`、`engine-render-core` |
| [render-shadow](modules/render-shadow.md) | 主方向光硬件光追阴影与 256 页虚拟阴影图（VSM）+ 远景级联回退 | `RayShadows` 或 `Vsm`（15 阶段分页标记、分配、簇剔除、物理深度光栅与掩码解析） | `engine-render-core`、`engine-rhi-vulkan` |
| [render-lighting](modules/render-lighting.md) | 天空/云 LUT、GTAO、灯光网格、MegaLights 直接光、表面缓存与 GI12/辐照度场 | `SkyLut`、`Gtao`、`LightGrid`、`WorldLightGrid`、`WorldOccluders`、`DirectLighting`、`DirectFilter`、`LightingCache`、`Gi12`、`RadianceCache`/`IrradianceCache`、`IrradianceField` | `engine-render-core` |
| [render-denoise](modules/render-denoise.md) | 分信号时域累积滤波与 3×3 边缘保持 À-trous 漫反射合成 | `Temporal::Shadow`、`RelaxAtrousDenoiser`、`Temporal::Reflection` | `engine-render-core` |
| [render-effects](modules/render-effects.md) | 体积雾、混合光追反射/透射、大气合成与程序化粒子 | `Atmosphere`(160×90×64 Froxel)、`Reflections`、`Transmission`、`WorldScatter`、`ParticleStage` | `engine-render-core` |
| [render-post](modules/render-post.md) | 重建引导图、原生 TAA / 外部重建派发、自动曝光、Dual-Kawase 泛光与色调映射 | `ReconstructionGuides`、`PostStage`（`Reconstruct` → `Histogram`/`Adapt` → 6 级 `Bloom` → `Tonemap`） | `engine-render-core` |
| [render-ngx](modules/render-ngx.md) | 可选 NVIDIA NGX Vulkan 后端（DLAA / DLSS / 光线重建 RR）与热回退 | `create()`、`native::Provider`、C++ FFI `bridge.cpp`（默认构建零 SDK 链接，`--features sdk` 启用） | `engine-render-core`、`engine-rhi-vulkan` |

---

## 6. 运行时编排、界面、场景与宿主应用层（4 个包）

| 模块 | 核心作用 | 关键架构与核心类型 | 向下依赖 |
| --- | --- | --- | --- |
| [engine-runtime](modules/engine-runtime.md) | 引擎运行时总装：WorldSystemGraph、默认渲染管线装配、物理/动画/渲染线程编排 | `EngineRuntime`、`WorldSystemGraph`、`default_render_systems()`、`RenderThread`、`AgentSets`、`BodyBindings`、`PhysicalPose`、`SceneRegistry`、`CameraController` | `engine-*`（除 `engine-ui`、`engine-procgen`）与全部 7 个核心 `render-*` |
| [engine-ui](modules/engine-ui.md) | 基于 `gpui 0.2.2` 的非阻塞 Studio 调试界面与 Win32 浮动 Vulkan 视口 | `StudioView`、`launch_gpui_studio`、`ViewportSurface`（3 面板：分区地图/检查器、控制、GPU Pass 与显存分析） | 仅 `engine-telemetry`（`bridge`） |
| [scene-afterlight](modules/scene-afterlight.md) | Afterlight · 潮汐港场景资产装配、昼夜天光、往返列车与派送员编排 | `register()`、`Library`、区块蓝图展开、`AfterlightTransit`、`AfterlightSky`、`Delivery`/`Performer` 行为 | `engine-assets`、`engine-core`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-runtime`、`engine-world` |
| [citadel-studio](modules/citadel-studio.md) | 独立可执行宿主：交互视口、基准测试、离线烘焙、系统图、抓帧、闪烁审计与录像 | 10 种 CLI 运行模式、`packages` 组合根、`bake`、`benchmark`、`capture`、`video`、`graphs`、`stream_report` | `engine-runtime`、`engine-ui`、`render-ngx`、`scene-afterlight` 等 |

---

## 按问题快速追踪路径

| 观察到的现象 | 推荐阅读顺序 |
| --- | --- |
| 远处街区随镜头升高出现或替换 HLOD | [engine-world](modules/engine-world.md) → [engine-render-core](modules/engine-render-core.md) → [render-geometry](modules/render-geometry.md) |
| 角色停住抖动、脚滑或穿墙 | [engine-physics](modules/engine-physics.md) → [engine-mover](modules/engine-mover.md) → [engine-uaf](modules/engine-uaf.md) → [render-material](modules/render-material.md) |
| 动画图事件时机、骨架解耦或 Motion Matching 选片异常 | [UAF 专题](uaf.md) → [engine-uaf](modules/engine-uaf.md) → [engine-runtime](modules/engine-runtime.md) |
| 固定镜头灯光、阴影或反射闪烁 | [citadel-studio](modules/citadel-studio.md) → [render-shadow](modules/render-shadow.md) → [render-lighting](modules/render-lighting.md) → [render-denoise](modules/render-denoise.md) → [render-effects](modules/render-effects.md) |
| 单 Pass 不慢但整体帧率偏低 | [engine-runtime](modules/engine-runtime.md) → [engine-render-core](modules/engine-render-core.md) → [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) → [engine-telemetry](modules/engine-telemetry.md) |

核对完整工作区包关系与场景发现：

```powershell
cargo metadata --locked --no-deps --format-version 1
cargo run --release --locked -p citadel-studio -- --list-scenes
```
