# NewRustEngine

基于 **Rust 2024** 与 **Vulkan 1.3** 从零构建的现代实时 3D 游戏引擎，工作区由 **6 个架构层级、26 个高内聚低耦合的 Crate** 与 **162 个 Slang 着色器源文件**构成。引擎以双 ECS 隔离（World ECS vs Render ECS）、去中心化渲染特性包、统一三角 + SGGX 体素 Cluster DAG（`.ndag` v12）、BC5/BC7 稀疏虚拟纹理（`.vtex` v5）、同步/异步分离物理、Mover 2.0 确定性角色控制、UE6 风格 UAF 动画框架以及四阶段自动同步/瞬态堆别名 RDG 为核心支柱，通过顶层应用 [Citadel Studio](apps/citadel-studio/src/main.rs) 统一承载交互式 `gpui` 编辑器、零回读压测、视觉回归审计、离线烘焙与原生 H.264 MP4 录制。

![Afterlight 潮汐港街景 — Vulkan 1.3 实时渲染实拍](captures/afterlight/market.png)

[文档总导航](docs/README.md) · [**交互式可视化架构网页**](docs/architecture.html) · [引擎全景架构与帧流水线](docs/architecture.md) · [全部 26 个模块总索引](docs/modules.md) · [模块依赖边界与 CI 守卫](docs/module-boundaries.md) · [基础设施与并发原语](docs/infrastructure.md) · [UE6 文档中心（29 模块）](docs/ue6-audit/README.md) · [光照原理文档集](docs/lighting/README.md) · [开发与贡献指南](CONTRIBUTING.md)

| Afterlight · 龙门天台 | Afterlight · 汐见食堂 |
| :---: | :---: |
| ![龙门天台](captures/afterlight/longmen.png) | ![汐见食堂](captures/afterlight/shio.png) |

---

## 旗舰基准与真机实测表现

以下数据采自当前重构主干在 **NVIDIA GeForce RTX 5070 · 1280×720**、开启完整 Vulkan 资源/BDA/屏障单调代次审计（`--validate-resources`）下的零回读基准实测：

| 旗舰演示场景 | 场景资产与实体规模 | 实测帧率 / 平均帧时 | RVT 物理缓存 | 资源与屏障故障 |
| :--- | :--- | :---: | :---: | :---: |
| **[Afterlight · Port Meridian](docs/modules/scene-afterlight.md)** | 84 模型 · 4.75M 唯一三角 · 180,001 实例（15.48 亿源三角）· 14,048 局部灯 · 128 m 分区 · 3 级 HLOD · 640 名 7 部件 Pico NPC | **99.5 FPS / 10.05 ms** | `0 体积 / +0 MiB`（零开销） | **`faults: 0`** |
| **[Stylized Diving Bell Meadow](docs/modules/scene-meadow.md)** | 全程序化风格化四季草甸 · 轻量 `64×64` NDAG 地形 & 14 组巨岩 UE6 Nanite Tessellation（2.70M 动态细分微三角/帧）· 统一球顶法线三级落叶 · 760 簇交互草地 · 系统性 RVT（`8192²` / `3.125 cm/texel`）土路/融地/3D 雪坑 · 4 套 Niagara 天气粒子 | **184.3 FPS / 5.43 ms** | `1 体积 / 256 槽` | **`faults: 0`** |

---

## 引擎全景架构与六层 26-Crate 拓扑

引擎严格遵循单向分层依赖与 CI 强制隔离（见 [`crates/engine-runtime/tests/module_boundaries.rs`](crates/engine-runtime/tests/module_boundaries.rs)）：

- **五线程 + 双隔离工作池帧流水线**：`UI 主线程 (gpui) || 游戏线程 (GT) || 渲染线程 (RT) || RHI 提交线程 (RHI) || 异步物理线程 (PhysicsThread) + 阻塞 IO 池 (IoPool)`，辅以物理隔离的 `engine-game-worker` 与 `engine-render-worker` 防止跨池窃取 Vulkan CommandPool，在 `MAX_FRAMES_IN_FLIGHT = 2` 深度下稳定实现 $\text{GT}(N+1) \parallel \text{RT}(N) \parallel \text{RHI}(N) \parallel \text{GPU}(N-1)$ 重叠执行。
- **去中心化渲染特性装配**：8 个 `render-*` 特性包彼此零互依赖，核心 7 包各自通过 `build.rs` + [`engine-shader-build`](crates/engine-shader-build/src/lib.rs) 追踪传递依赖增量编译专属 Slang 着色器；6 个特性包生产零 `engine-rhi-vulkan`/`ash` 依赖，所有管线由 [`engine-runtime`](crates/engine-runtime/src/render_systems.rs) 统一编排。

```mermaid
flowchart TB
    L5["Layer 5 · 场景包与顶层宿主 (3 Crates): scene-afterlight · scene-meadow · citadel-studio"]
    L4["Layer 4 · 总装编排与非阻塞 UI (2 Crates): engine-runtime · engine-ui (gpui 0.2.2)"]
    L3["Layer 3 · 去中心化渲染特性包 (8 Crates · 零互依赖): geometry · material · shadow · lighting · denoise · effects · post · ngx"]
    L2["Layer 2 · RHI 抽象、Vulkan 1.3 后端与渲染内核 (3 Crates): engine-rhi · engine-rhi-vulkan · engine-render-core"]
    L1["Layer 1 · 资产烘焙、程序化与世界仿真 (6 Crates): engine-assets · engine-procgen · engine-world · engine-physics · engine-mover · engine-uaf"]
    L0["Layer 0 · 核心原语、并发、遥测与着色器构建 (4 Crates): engine-core · engine-jobs · engine-telemetry · engine-shader-build"]

    L5 --> L4
    L4 --> L3
    L4 --> L2
    L4 --> L1
    L3 --> L2
    L2 --> L1
    L2 --> L0
    L1 --> L0
```

### 六层 26 个 Crate 能力速览

| 架构层级 | 包含 Crate（共 26 个） | 核心技术特性 |
| :--- | :--- | :--- |
| **Layer 0 · 基础设施**（4） | [engine-core](docs/modules/engine-core.md)、[engine-jobs](docs/modules/engine-jobs.md)、[engine-telemetry](docs/modules/engine-telemetry.md)、[engine-shader-build](docs/modules/engine-shader-build.md) | 64-bit 代次句柄、128-bit `EntityTags`（88 自定义位）、64 KiB `WorldMemoryArena`、60 Hz 双精度防漂移 `EngineClock`、`SystemGraph<T>` DAG、双隔离 `WorkerPool`、Wait-Free 单字节 `TripleBuffer`、老化防饥饿 `IoPool`、滞回 `MemoryPressure`、去中心化 Slang→SPIR-V 1.6 与 `PerPrimitiveEXT` 字节码注入。 |
| **Layer 1 · 资产与仿真**（6） | [engine-assets](docs/modules/engine-assets.md)、[engine-procgen](docs/modules/engine-procgen.md)、[engine-world](docs/modules/engine-world.md)、[engine-physics](docs/modules/engine-physics.md)、[engine-mover](docs/modules/engine-mover.md)、[engine-uaf](docs/modules/engine-uaf.md) | 统一三角 + SGGX 体素 `.ndag` v12 与 `FixupChunk`、BC5/BC7 `.vtex` v5、16 寄存器 SSA 材质字节码；3D 黄金角植被/Voronoi 岩体与多尺度 `HiGen`；64 KiB SoA 空间块 + 32 KiB 分页原型 ECS + `.wcell` v3 四态流送 + 零实体 `FastGeoPage` + 250 桶 LOD + `StateStream`；同步双分区 `Qbvh` `QueryWorld` + 异步 LWC 128 m 浮动原点 `RapierBackend`；Mover 2.0 确定性胶囊扫掠与四阶段翻越探测；UE6 UAF（抽象骨架、模块事件波次、PCA KD-Tree / VP-Tree Pose Search、字节码 VM、Hermite/Dead Blending、`SkewWarp`、全身接触 IK、骨骼 LOD）。 |
| **Layer 2 · RHI 与渲染内核**（3） | [engine-rhi](docs/modules/engine-rhi.md)、[engine-rhi-vulkan](docs/modules/engine-rhi-vulkan.md)、[engine-render-core](docs/modules/engine-render-core.md) | 零 `ash`/WSI 抽象契约与 4 级 `RayTracingTier`；Vulkan 1.3 三硬件队列 + 四条时间线信号量 DAG、Sync2 全局屏障折叠、跨厂商 KHR BLAS + NV CLAS 共享模板、100 ms 防拖放死锁交换链与单调代次 `ResourceValidation`；1024 m 量化 LWC `GpuSceneCache`、$8\times 8\times 8$ 分层空间哈希多视图剔除、`RayScene` + `FarFieldTlas`、四阶段自动别名 RDG 编译器、`.ndag` 流送、SVT/RVT、STBN/BRDF/LTC LUT 与 $\text{EV}_{100}$ 物理曝光。 |
| **Layer 3 · 渲染特性包**（8） | [render-geometry](docs/modules/render-geometry.md)、[render-material](docs/modules/render-material.md)、[render-shadow](docs/modules/render-shadow.md)、[render-lighting](docs/modules/render-lighting.md)、[render-denoise](docs/modules/render-denoise.md)、[render-effects](docs/modules/render-effects.md)、[render-post](docs/modules/render-post.md)、[render-ngx](docs/modules/render-ngx.md) | 两趟 Reverse-Z Hi-Z + 8-Way BVH + Mesh Shader / 24.8 定点微三角 / UE6 对标 Nanite Tessellation（560+120 零裂缝查表、Immediate Dice、6 级递归 PatchSplit + Nießner–Loop `displaceBounds` + 64 线程 PatchRasterize）/ 64 桶 SGGX 体素砖 VisBuffer64；7 桶 Per-Pixel Shading Binning + 解析/2 次迭代位移重心反解 + 16 B/px GBuffer；互斥硬件光追主阴影或 5 级绝对坐标滚动缓存 VSM + SMRT；大气 LUT + HZB GTAO + MegaLights + 24 级 `WorldCache` + `Gi12` / `IrradianceField`；三点热切换时空降噪（阴影 / À-Trous / 虚像视差反射）；混合光追反射/ReSTIR、Snell 电介质透射、无状态 PCG 粒子与 Niagara VFX；GCS Catmull-Rom TAA、64 桶自动曝光、6 级辉光、CAS + ACES 及可选 NVIDIA NGX（DLAA / DLSS-SR / DLSS-RR）。 |
| **Layer 4 · 编排与 UI**（2） | [engine-runtime](docs/modules/engine-runtime.md)、[engine-ui](docs/modules/engine-ui.md) | 25 节点声明式 `WorldSystemGraph` + `WaveCost` 自适应并行准入、四级滞回活动集、屏幕高度迟滞降频、`PosePublication` 休眠调色板复用、帧 $N-1$ 根一致性 `PhysicalPose`；非阻塞 `gpui 0.2.2` 主线程窗口、Win32 `WS_POPUP` 零抢焦视口宿主、5 大检视面板（Chunks / Controls / Look-Dev / GPU / Timeline）与开放 `StudioPanel` 插件口。 |
| **Layer 5 · 场景与宿主**（3） | [scene-afterlight](docs/modules/scene-afterlight.md)、[scene-meadow](docs/modules/scene-meadow.md)、[citadel-studio](docs/modules/citadel-studio.md) | 赛博港湾城市场景 `Afterlight` 与风格化四季交互草甸 `Meadow`；唯一顶层总装二进制 `citadel-studio`（交互 Studio、基准测试、静帧、三帧反转闪烁审计、OpenH264 MP4 录制、全系统图 HTML、离线 `.ndag`/`.vtex`/`.wcell` 烘焙）。 |

> 完整本引擎 26 模块文档索引见 [docs/modules.md](docs/modules.md)；对标的 Unreal Engine 5.10 / 6.0 源码全景与 29 模块独立手册见 [UE6 文档中心](docs/ue6-audit/README.md)（[全景架构](docs/ue6-audit/architecture.md) · [29 模块索引](docs/ue6-audit/modules.md) · [模块边界](docs/ue6-audit/module-boundaries.md) · [全 26 模块差距路线图](docs/ue6-audit/05-engine-gap-analysis-and-roadmap.md)）。

---

## 构建与运行

### 环境前置要求

- **Rust 2024 Edition 与 Cargo**：支持 `Cargo.toml` 中 `resolver = "3"`；Windows 交互式视口需 MSVC 工具链（`VulkanSwapchain` 通过 `raw-window-handle` 同时兼容 Win32 / Wayland / XCB / Xlib / AppKit 表面）。
- **Vulkan 1.3 GPU 与驱动**：需支持 `bufferDeviceAddress`、Descriptor Indexing（`UPDATE_AFTER_BIND`）、Synchronization2、Dynamic Rendering 与 Timeline Semaphores；可选支持 `VK_EXT_mesh_shader`、`VK_KHR_ray_query` 与 `VK_NV_cluster_acceleration_structure`（详见 [`crates/engine-rhi-vulkan/src/device.rs`](crates/engine-rhi-vulkan/src/device.rs)）。
- **Slang 编译器（`slangc`）**：支持 `spirv_1_6` 输出；置于 `PATH` 或通过环境变量 `$env:SLANGC` 指定绝对路径。

### 编译与启动交互式 Studio

```powershell
# 编译 Release 二进制（锁定依赖版本）
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'

# 查看工作区内置场景包
& $studio --list-scenes

# 启动 Afterlight（赛博港湾）交互式 GPUI Studio（默认 1280x720）
& $studio --scene scenes/afterlight

# 启动 Meadow（风格化四季草甸）交互式 GPUI Studio
& $studio --scene scenes/meadow
```

若希望提前离线并行烘焙跨场景去重的 `.ndag` v12 虚拟几何与 `.vtex` v5 稀疏虚拟纹理缓存，可执行：

```powershell
& $studio --bake-dags
```

### 交互式 Studio 快捷键

| 操作功能 | 键鼠输入 |
| :--- | :--- |
| 转动视角 / 平移视角 | 鼠标左键或右键拖动 / 鼠标中键拖动 |
| 水平飞行 / 垂直升降 | `W A S D`（或方向键）/ `E` 或 `Space` 上升、`Q` 或 `Ctrl` 下降 |
| 调整飞行速度 | 滚轮调节基础速度；按住 `Shift` 临时 $3\times$ 加速 |
| 切换巡游相机与自由飞行 | `F` 或 `Tab` |
| 暂停 / 恢复模拟（自由镜头仍可平滑漫游） | `P` |
| 单步推进一个 60 Hz 固定模拟步并保持暂停 | `N` |

---

## 基准测试、诊断分析与离线管线命令

### 1. 零回读基准压测与资源生命周期审计

```powershell
# Afterlight 240 帧基准 + 全量 Vulkan 资源/BDA/Sync2 生命周期审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources

# Meadow 60 帧基准 + 全量资源生命周期审计
cargo run --release -p citadel-studio -- --scene scenes/meadow --benchmark 60 --validate-resources

# 叠加逐帧 GPU 硬件时间戳、14 类 VRAM 显存报表、视锥流送审计与 Chrome Trace 导出
& $studio --scene scenes/afterlight --benchmark 240 --gpu-profile target/gpu.csv --gpu-overlap --gpu-memory-report target/mem.csv --stream-report target/stream.csv --trace target/trace.json --validate-resources
```

### 2. 渲染后端与质量模式热切换

```powershell
# 硬件光追主阴影与局部光阴影（4 样本 RIS）
& $studio --scene scenes/afterlight --rays hardware --shadows mega --local-shadows mega --light-samples 4

# 5 级 VSM + Clustered 直接光 + 6 级世界辐照度场（IrradianceField）
& $studio --scene scenes/afterlight --shadows vsm --direct clustered --gi irradiance

# 可选 NVIDIA DLSS / DLAA / 光线重建（按 docs/modules/render-ngx.md 安装 SDK 后）
cargo build --release --locked -p citadel-studio --features dlss
.\target\release\citadel-studio.exe --scene scenes/afterlight --aa dlss --dlss-quality quality --denoise rr
```

### 3. 全系统图导出、视觉闪烁审计、原生 MP4 录制与二进制分块打包

```powershell
# 冻结第 12 帧，导出 CPU World + Render + RDG 瞬态别名 + RHI 多队列交互网页
& $studio --scene scenes/afterlight --system-graphs target/graphs/afterlight --graph-frame 12

# 导出内置审计机位静帧 PNG 与 16 帧像素级三帧反转闪烁审计（含热力图与可见性 CSV）
& $studio --scene scenes/afterlight --shots target/shots/afterlight
& $studio --scene scenes/afterlight --flicker-audit target/audit/afterlight

# 零外部依赖 OpenH264 编码标准 MP4 视频并输出关键帧 PNG
& $studio --scene scenes/meadow --record-video target/meadow_tour.mp4 --keyframes-dir target/meadow_kf --fps 30 --seconds 18

# 离线导出二进制世界分区包（static.rpack + cell_*.wcell + scene.json）
& $studio --scene scenes/afterlight --cook-cells target/cooked_afterlight
```

---

## 工作区质量验证与 CI 守卫

```powershell
# 代码格式检查
cargo fmt --all -- --check

# 全工作区全目标编译与严格 Clippy 检查
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings

# 运行全部 26 个 Crate 的单元测试与集成测试
cargo test --workspace --locked

# 专项运行工作区生产依赖边界 CI 守卫测试
cargo test --locked -p engine-runtime --test module_boundaries
```
