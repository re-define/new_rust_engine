# New Rust Engine

基于 **Rust 2024** 与 **Vulkan 1.3** 构建的现代实时 3D 游戏引擎，工作区由 **25 个高内聚、低耦合的 Crate** 组成。默认宿主入口为 [Citadel Studio](apps/citadel-studio/src/main.rs)，内置完整演示场景 **Afterlight · 潮汐港**（离线烘焙虚拟几何与虚拟纹理、世界分区流送、同步/异步分离物理、Mover 2.0 角色移动、UE6 风格 UAF 动画运行时以及去中心化硬件/混合光追渲染全流程）。

![潮汐港街景，Vulkan 离屏实拍](captures/afterlight/market.png)

[文档入口](docs/README.md) · [引擎全景架构与帧生命周期](docs/architecture.md) · [全部 25 个模块手册](docs/modules.md) · [UE 5.10 / 6.0 源码全景审计与 25 模块改进方案](docs/ue6-audit/README.md) · [UAF 动画运行时](docs/uaf.md) · [光照原理](docs/lighting/README.md) · [模块边界与扩展](docs/module-boundaries.md) · [开发与验证](CONTRIBUTING.md)

| 夜间屋顶 | 汐见食堂 | 水上花园 |
| --- | --- | --- |
| ![龙形天线](captures/afterlight/longmen.png) | ![餐厅吧台](captures/afterlight/shio.png) | ![金鲤与亭子](captures/afterlight/garden.png) |

---

## 引擎全景架构总览

引擎严格分离 **世界模拟（World ECS）**、**去中心化渲染投影（Render ECS & GPU Scene）** 与 **后端无关 RHI / Vulkan 多队列提交（RDG & RHI）** 三大层级，通过 **双隔离工作池 + 专用物理 / 渲染 / RHI / IO 线程** 实现跨帧流水线重叠：

```mermaid
flowchart LR
  subgraph Host["宿主应用与交互层 (L4)"]
    CS["citadel-studio\nCLI / 基准 / 抓帧 / 录像 / 离线烘焙"]
    UI["engine-ui\ngpui 非阻塞检查器 + 平台无关 ViewportSurface"]
    TEL["engine-telemetry\n无锁三缓冲快照 / 开放 UiCommand 与 TelemetrySections"]
  end

  subgraph Game["游戏线程 (GT) + engine-game-worker (L1 & L4)"]
    SC["scene-afterlight\n区块蓝图 / 昼夜 / 列车 / 派送行为"]
    W["engine-world\n64 KiB SoA 空间块 + 32 KiB 分页原型 ECS + HLOD"]
    PHQ["engine-physics (QueryWorld)\n静/动分离 Qbvh + 懒平衡 + 全过滤对齐"]
    MV["engine-mover\nMover 2.0 60 Hz 胶囊扫掠 + 开放 ModeId"]
    UAF["engine-uaf\nUE6 UAF: Module / AbstractSkeleton / PoseSearch / JointPlan LOD / PoseCadence"]
    RT["engine-runtime\nWorldSystemGraph / PhysicalPose 根一致性 / PosePublication"]
  end

  subgraph AsyncSim["后台物理线程 (engine-physics-thread)"]
    RAP["RapierBackend\n1 帧异步求解 / LWC 128 m 浮动原点 / 输入输出缓冲回收"]
  end

  subgraph Render["渲染线程 (RT) + engine-render-worker (L2 & L3)"]
    RC["engine-render-core\nExtractionCache / GpuSceneCache / PipelineRegistry / FeatureStorage\nRayScene 共享风动模板 / 动态 1D 区间 RDG 瞬态堆"]
    RF["7 个去中心化渲染功能包 (各自带 build.rs + engine-shader-build)\ngeometry · material · shadow · lighting · denoise · effects · post"]
    NGX["render-ngx\n可选 DLAA / DLSS / RR 外部重建 (vulkan_interop)"]
  end

  subgraph RHI["RHI 抽象与提交层 (L2)"]
    RHIAPI["engine-rhi\n后端无关句柄 / 管线描述 / RenderEncoder / SwapchainConfig"]
    VK["engine-rhi-vulkan (engine-rhi-thread)\nVulkan 1.3 Bindless / Sync2 / VkPipelineCache 落盘\nraw-window-handle 跨平台表面 / Transfer · Compute · Graphics 多队列"]
  end

  CS --> RT
  UI <--> TEL <--> RT
  SC --> RT
  RT --> W
  RT --> PHQ
  RT --> MV
  RT --> UAF
  RT -- "回收复用 PhysicsInputBuffer" --> RAP
  RAP -. "帧 N-1 PhysicsOutputBuffer" .-> RT
  RT -- "不可变 RenderSnapshot" --> RC
  RC --> RF
  RF --> NGX
  RC --> RHIAPI
  RF --> RHIAPI
  RC -- "编译后 RhiFramePacket" --> VK
```

### 核心子系统与 25 个 Crate 能力矩阵

| 领域 | 对应模块 | 核心架构与关键特性 |
| --- | --- | --- |
| **核心、并发与遥测** | [engine-core](docs/modules/engine-core.md)、[engine-jobs](docs/modules/engine-jobs.md)、[engine-telemetry](docs/modules/engine-telemetry.md) | 64-bit 代次句柄（`EntityId`/`AssetId`）、128-bit 可扩展 `EntityTags`（`TagRegistry` 88 个自定义位）、64 KiB `WorldMemoryArena`、60 Hz 统一时钟（`EngineClock` + `alpha` 插值）、通用 `SystemGraph<T>`、隔离双 `WorkerPool`、优先级老化 `IoPool`、无锁 `TripleBuffer` 与开放类型擦除 `UiCommand` / `TelemetrySections`。 |
| **资产与程序化** | [engine-assets](docs/modules/engine-assets.md)、[engine-procgen](docs/modules/engine-procgen.md) | 类型擦除 `AssetRegistry`（4096 项修订日志）、开放 `ShadingModel`（`MaterialSchemaRegistry`）与 `MaterialGraph` 字节码编译器、`.ndag` v12 混合三角+SGGX 体素簇 DAG 与 8 路 BVH 分页烘焙、`.vtex` v5 BC5/BC7 稀疏虚拟纹理烘焙、12 骨植被风动蒙皮、纯 Rust CPU 程序化植被/地质生成。 |
| **世界分区与 ECS** | [engine-world](docs/modules/engine-world.md) | 64 KiB SoA 空间块（单块 736 实体）与 32 KiB 组件分页原型双索引解耦；实体跨区迁移不移动组件页；双精度 LWC 世界坐标；分域唤醒（`SimulationDomain`）；`.wcell` v2 三层异步流送与 `RepresentationIndex` HLOD 切面。 |
| **统一 60 Hz 物理、移动与 UAF 动画** | [engine-physics](docs/modules/engine-physics.md)、[engine-mover](docs/modules/engine-mover.md)、[engine-uaf](docs/modules/engine-uaf.md) | 同步 `QueryWorld`（静/动双 `Qbvh` 树、懒平衡与全碰撞过滤对齐）+ 1 帧异步 `RapierBackend`（128 m 量化浮动原点与 `PhysicsInputBuffer` 回收）；Mover 2.0 60 Hz 确定性扫掠与开放 `ModeId`；UE6 风格 UAF（`UafModule`、`AbstractSkeleton`、加速 Pose Search、层级 StateTree/Chooser/ProxyTable、开放 `AnimState` + `TraitRegistry`）；`RotationMotor`/Mover/UAF/`PhysicalPose` 统一 60 Hz + 显示 `alpha` 插值，结合逐角色 `JointPlan` 骨架 LOD、`PoseCadence` 屏幕高度迟滞降频、`PhysicalPose` 帧 N-1 根一致性与 `PosePublication` 休眠调色板复用（约 38.5/48 角色/帧）。 |
| **后端无关 RHI、着色器构建与渲染核心** | [engine-rhi](docs/modules/engine-rhi.md)、[engine-rhi-vulkan](docs/modules/engine-rhi-vulkan.md)、[engine-shader-build](docs/modules/engine-shader-build.md)、[engine-render-core](docs/modules/engine-render-core.md) | `engine-rhi` 零 Vulkan/WSI 依赖定义句柄、管线与 `RenderEncoder`；`engine-rhi-vulkan` 隐藏 `ash::vk`（仅保留 `vulkan_interop` 给 `render-ngx`）、通过 `raw-window-handle` 支持跨平台表面并落盘 `VkPipelineCache`；`engine-shader-build` 追踪 Slang `#include`/`import` 传递依赖支持各包独立编译；`engine-render-core` 提供 `PipelineRegistry` + `FeatureStorage` 去中心化装配、**动态 1D 区间 RDG 瞬态堆别名**（Afterlight 节省约 42 MiB 瞬态显存）及 **Mega Geometry 共享风动模板**（`RayScene` P95 从 27.66 ms 降至 8.06 ms、F12 降至 6.08 ms、RT 分配 -48.6%、RT 显存 -71.5 MiB）。 |
| **8 个独立可替换渲染功能包** | [render-geometry](docs/modules/render-geometry.md)、[render-material](docs/modules/render-material.md)、[render-shadow](docs/modules/render-shadow.md)、[render-lighting](docs/modules/render-lighting.md)、[render-denoise](docs/modules/render-denoise.md)、[render-effects](docs/modules/render-effects.md)、[render-post](docs/modules/render-post.md)、[render-ngx](docs/modules/render-ngx.md) | 彼此零依赖，核心 7 包各自通过 `build.rs` + `engine-shader-build` 编译专属 Slang 并拥有管线与惰性 GPU 资源：`render-geometry`（零 `engine-rhi-vulkan` 依赖）两阶段 Hi-Z + HW/SW/MeshShader 64-bit VisBuffer；`render-material` 开放 `MaterialPassRegistry` 分桶延迟着色；`render-shadow` 硬件光追主光阴影或惰性 `VsmShadowState`（光追启用时零分配省约 118 MiB）；`render-lighting` MegaLights + 世界表面缓存 + GI12/辐照度场；`render-denoise` 时域与 À-trous 降噪；`render-effects` 体积雾/混合光追反射与透射/粒子；`render-post` + 可选 `render-ngx`（DLAA/DLSS/RR）。 |
| **运行时、界面与场景宿主** | [engine-runtime](docs/modules/engine-runtime.md)、[engine-ui](docs/modules/engine-ui.md)、[scene-afterlight](docs/modules/scene-afterlight.md)、[citadel-studio](docs/modules/citadel-studio.md) | `WorldSystemGraph` 自适应并行波次与默认渲染管线总装、`PreparedSurface` 线程安全表面交接、非阻塞 `gpui` 检查器（仅依赖 `engine-telemetry`）、潮汐港演示场景与 10 种 CLI 模式。 |

---

## 构建与运行

环境要求：
- **Rust（2024 edition）与 Cargo**；Windows 交互视口使用 MSVC 工具链（`VulkanSwapchain` 已通过 `raw-window-handle` 支持 Win32 / Wayland / XCB / Xlib / AppKit 表面）
- 支持 **Vulkan 1.3** 的 GPU 与驱动，需支持 `bufferDeviceAddress`、描述符索引（`UPDATE_AFTER_BIND`）与时间线信号量（详见 [device.rs](crates/engine-rhi-vulkan/src/device.rs)）
- 可输出 SPIR-V 1.6 的 **Slang 编译器**（`slangc` 在 `PATH` 中，或设置 `$env:SLANGC` 为完整路径；`engine-render-core` 与 7 个 `render-*` 包各自在本地 `build.rs` 中调用 [engine-shader-build](crates/engine-shader-build/src/lib.rs) 追踪传递依赖并增量并行编译所属着色器）

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --list-scenes
& $studio --scene afterlight
```

默认打开 **Afterlight** 场景（内部渲染分辨率 1280×720，48 名派送机器人，跟随巡游相机，按 `F` 切换自由镜头）。若希望提前离线烘焙几何、HLOD、光追拓扑和虚拟纹理缓存，可先运行：

```powershell
& $studio --scene afterlight --bake-dags
```

| 交互操作 | 输入按键 |
| --- | --- |
| 转动视角 / 平移视角 | 鼠标左键或右键拖动 / 中键拖动 |
| 水平移动 / 垂直升降 | `W A S D` / `E` 或 `Space` 上升、`Q` 或 `Ctrl` 下降 |
| 调整飞行速度 | 滚轮调速，`Shift` 临时加速 |
| 切换巡游与自由相机 | `F` 或 `Tab` |
| 暂停 / 恢复模拟（自由镜头仍可操作） | `P` |
| 单步推进一个 60 Hz 固定模拟步并保持暂停 | `N` |

---

## 系统图、光照模式与诊断命令

### 导出同一帧的 World + Render + RDG + RHI 依赖图

```powershell
& $studio --scene afterlight --system-graphs target/graphs --graph-frame 12
Invoke-Item .\target\graphs\systems.html
```

生成的 `systems.html`、`world.json` 与 `render.json` 完整呈现单帧从 World 系统波次、快照提取、逻辑渲染系统图、动态 1D 区间 RDG 显存别名布局到 RHI 队列提交与时间戳的端到端因果链。详见 [系统图与扩展接口](docs/system-graphs.md)。

### 渲染后端切换、显存报表与基准测试

```powershell
# 默认混合渲染（MegaLights + GI12 + 粒子 + PCG）
& $studio --scene afterlight --shadows auto --direct mega --gi gi12 --particles fireflies --pcg scatter
# 硬件光追主光与局部阴影（需支持 NV 簇加速结构 / 硬件射线查询）
& $studio --scene afterlight --rays hardware --shadows mega --local-shadows mega --light-samples 4
# 回退路径（VSM + Clustered + IBL）
& $studio --scene afterlight --shadows vsm --direct clustered --gi ibl --particles off --pcg off
# NDAG 遮挡剔除对照、GPU Pass 重叠计时与逐帧显存报告
& $studio --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz all --gpu-profile target/passes.csv --gpu-overlap --gpu-memory-report target/memory.csv
& $studio --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz none
```

默认使用原生 TAA；如需启用可选的 **NVIDIA DLSS / DLAA / 光线重建（RR）**，按 [render-ngx 指南](docs/modules/render-ngx.md) 准备 SDK 后执行：

```powershell
cargo build --release --locked -p citadel-studio --features dlss
.\target\release\citadel-studio.exe --scene afterlight --aa dlss --denoise rr
```

### 静帧、闪烁审计、录像与离线分区打包

```powershell
# 固定机位静帧与三帧时域闪烁审计
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --shots target/stills
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --flicker-audit target/flicker
# 录制 H.264 MP4 与同步流送覆盖报告
& $studio --scene afterlight --record-video target/tour.mp4 --stream-report target/tour.csv --seconds 2 --fps 30
# 离线烘焙二进制世界分区（.wcell + static.rpack）
& $studio --scene afterlight --cook-cells target/cooked_afterlight
```

---

## 工作区测试与验证

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
cargo test --locked -p engine-runtime --test module_boundaries
```
