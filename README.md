# New Rust Engine

基于 **Rust 2024** 与 **Vulkan 1.3** 构建的现代实时 3D 游戏引擎，工作区由 **23 个高内聚、低耦合的 Crate** 组成。默认应用入口为 [Citadel Studio](apps/citadel-studio/src/main.rs)，内置完整演示场景 **Afterlight · 潮汐港**（Blender 建模、离线烘焙虚拟几何与虚拟纹理、流送分区、角色物理移动、UE6 风格 UAF 动画运行时以及硬件/混合光追渲染全流程）。

![潮汐港街景，Vulkan 离屏实拍](captures/afterlight/market.png)

[文档入口](docs/README.md) · [引擎全景架构与帧生命周期](docs/architecture.md) · [全部 23 个模块手册](docs/modules.md) · [UAF 动画运行时](docs/uaf.md) · [光照原理](docs/lighting/README.md) · [模块边界与扩展](docs/module-boundaries.md) · [开发与验证](CONTRIBUTING.md)

| 夜间屋顶 | 汐见食堂 | 水上花园 |
| --- | --- | --- |
| ![龙形天线](captures/afterlight/longmen.png) | ![餐厅吧台](captures/afterlight/shio.png) | ![金鲤与亭子](captures/afterlight/garden.png) |

---

## 引擎全景架构总览

引擎严格分离 **世界模拟（World ECS）**、**渲染投影（Render ECS & GPU Scene）** 与 **硬件队列提交（RDG & Vulkan RHI）** 三大层级，并通过 **双工作池 + 专用物理/渲染/RHI/IO 线程** 实现跨帧流水线重叠：

```mermaid
flowchart LR
  subgraph Host["宿主应用与交互层"]
    CS["citadel-studio<br/>CLI/基准/抓帧/录像/离线烘焙"]
    UI["engine-ui<br/>gpui 非阻塞检查器 + 原生视口"]
    TEL["engine-telemetry<br/>无锁三缓冲快照 / GPU 计时与内存"]
  end

  subgraph Game["游戏线程 (Game Thread) + engine-game-worker"]
    SC["scene-afterlight<br/>区块蓝图 / 昼夜 / 列车 / 派送行为"]
    W["engine-world<br/>64KiB SoA 空间块 + 32KiB 分页原型 ECS + HLOD 流送"]
    PHQ["engine-physics<br/>QueryWorld 同步查询视图"]
    MV["engine-mover<br/>Mover 2.0 60Hz 胶囊扫掠与翻越"]
    UAF["engine-uaf<br/>UE6 UAF: 模块调度 / AbstractSkeleton / PoseSearch / StateTree / Chooser / VM"]
    RT["engine-runtime<br/>WorldSystemGraph & 双帧流水编排"]
  end

  subgraph AsyncSim["后台物理线程 (engine-physics-thread)"]
    RAP["RapierBackend<br/>LWC 浮动原点 / 刚体 / 关节驱动 / CCD"]
  end

  subgraph Render["渲染线程 (engine-render-thread) + engine-render-worker"]
    RC["engine-render-core<br/>ExtractionCache / StaticScene / GpuScene / SVT / NDAG 流送 / RDG"]
    RF["7 个独立渲染功能包<br/>geometry · material · shadow · lighting · denoise · effects · post"]
    NGX["render-ngx<br/>可选 DLAA / DLSS / RR 外部重建"]
  end

  subgraph RHI["RHI 线程 (engine-rhi-vulkan)"]
    VK["Vulkan 1.3 Bindless / Sync2 / Timeline Semaphore / Transfer·Compute·Graphics 多队列"]
  end

  CS --> RT
  UI <--> TEL <--> RT
  SC --> RT
  RT --> W
  RT --> PHQ
  RT --> MV
  RT --> UAF
  RT -- "sealed PhysicsInputBuffer" --> RAP
  RAP -. "Frame N-1 PhysicsOutputBuffer" .-> RT
  RT -- "不可变 RenderSnapshot" --> RC
  RC --> RF
  RF --> NGX
  RC -- "编译后 RhiFramePacket" --> VK
```

### 核心子系统能力矩阵

| 领域 | 对应模块 | 核心架构与关键特性 |
| --- | --- | --- |
| **核心与并发基座** | [engine-core](docs/modules/engine-core.md)、[engine-jobs](docs/modules/engine-jobs.md)、[engine-telemetry](docs/modules/engine-telemetry.md) | 64-bit 代次句柄（`EntityId`/`AssetId`）、64 KiB 对齐块分配器（`WorldMemoryArena`）、60 Hz 统一时钟（`EngineClock`）、通用依赖编译器（`SystemGraph`）、独立游戏/渲染 `WorkerPool`、优先级老化 `IoPool`、无锁 `TripleBuffer` 与 Chrome Trace 导出。 |
| **资产与程序化** | [engine-assets](docs/modules/engine-assets.md)、[engine-procgen](docs/modules/engine-procgen.md) | 类型擦除 `AssetRegistry`（4096 项修订日志）、`MaterialGraph` 字节码编译器、`.ndag` v12 混合三角+SGGX 体素簇 DAG 与 8 路 BVH 分页烘焙、`.vtex` v5 BC5/BC7 稀疏虚拟纹理烘焙、12 骨植被风动蒙皮、CPU 植被/岩石/生态位程序化生成。 |
| **世界分区与 ECS** | [engine-world](docs/modules/engine-world.md) | 空间 64 KiB SoA 块（单块 736 实体）与 32 KiB 组件分页原型双索引解耦；实体跨区迁移不移动组件页；双精度 LWC 世界坐标；分域唤醒（`SimulationDomain`）；`.wcell` v2 三层异步流送与 `RepresentationIndex` HLOD 切面。 |
| **物理、移动与 UE6 UAF 动画** | [engine-physics](docs/modules/engine-physics.md)、[engine-mover](docs/modules/engine-mover.md)、[engine-uaf](docs/modules/engine-uaf.md) | 同步 `QueryWorld` 子步运动学视图 + 异步 `RapierBackend` 128 m 量化浮动原点；Mover 2.0 确定性胶囊扫掠、障碍探测与分层移动；对齐 UE6 UAF 的多阶段模块事件调度（`UafModule`）、语义抽象骨架与多 LOD 属性架构（`AbstractSkeleton`/`AttributeSchema`/`MeshSpace`）、加速 Pose Search（PCA KD-Tree / VP-Tree / Event-Tag / InterruptMode / `PoseHistory` / `InteractionAlign`）、层级 `StateTree`、多列 `Chooser` 与层级 `ProxyTable`、以及无锁并行姿态 VM 与全身 IK。 |
| **双 ECS 渲染与虚拟几何/贴图** | [engine-render-core](docs/modules/engine-render-core.md)、[render-geometry](docs/modules/render-geometry.md)、[render-material](docs/modules/render-material.md) | 增量式 `ExtractionCache` 与静态块/HLOD 跨帧复用；`.ndag` 64 KiB 根页 + 128 KiB 流送页按需安装；两阶段 Hi-Z 遮挡剔除 + `VK_EXT_mesh_shader` 与计算软光栅混合可见性缓冲（64-bit VisBuffer）；7 类材质分桶延迟解析 + SVT 反馈流送。 |
| **阴影、光照、降噪、特效与后处理** | [render-shadow](docs/modules/render-shadow.md)、[render-lighting](docs/modules/render-lighting.md)、[render-denoise](docs/modules/render-denoise.md)、[render-effects](docs/modules/render-effects.md)、[render-post](docs/modules/render-post.md)、[render-ngx](docs/modules/render-ngx.md) | 硬件光追主光阴影（`VK_NV_cluster_acceleration_structure` + KHR RayQuery）与 256 页 VSM + 远景级联回退；MegaLights 局部直接光、世界表面哈希缓存、GI12 屏幕探针 / 硬件辐照度场；分信号时域与 À-trous 降噪；混合光追反射/透射、160×90×64 体积雾、程序化粒子；原生 TAA / 可选 NGX（DLAA/DLSS/RR）重建、自动曝光、6 级 Dual-Kawase 泛光与 CAS+ACES 色调映射。 |
| **RDG、Vulkan RHI 与运行时宿主** | [engine-rhi-vulkan](docs/modules/engine-rhi-vulkan.md)、[engine-runtime](docs/modules/engine-runtime.md)、[engine-ui](docs/modules/engine-ui.md)、[scene-afterlight](docs/modules/scene-afterlight.md)、[citadel-studio](docs/modules/citadel-studio.md) | 基于四块瞬态显存堆的 RDG 别名编译、死 Pass 裁剪、异步计算波次切分与 Split Barrier；全 Bindless + BDA + Sync2 + Timeline Semaphore 多队列提交；`WorldSystemGraph` 自适应作业编排与非阻塞 GPUI 调试视口。 |

---

## 在 Windows 上构建与运行

环境要求：
- **Rust（2024 edition）与 Cargo**、Windows MSVC 构建工具链
- 支持 **Vulkan 1.3** 的 GPU 与驱动，需支持 `bufferDeviceAddress`、描述符索引（`UPDATE_AFTER_BIND`）与时间线信号量（详见 [device.rs](crates/engine-rhi-vulkan/src/device.rs)）
- 可输出 SPIR-V 1.6 的 **Slang 编译器**（`slangc` 在 `PATH` 中，或设置 `$env:SLANGC` 为完整路径；`engine-render-core/build.rs` 会在构建时并行编译所有 Slang 着色器）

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

生成的 `systems.html`、`world.json` 与 `render.json` 完整呈现单帧从 World 系统波次、快照提取、逻辑渲染系统图、RDG 显存别名区间到 RHI 队列提交与时间戳的端到端因果链。详见 [系统图与扩展接口](docs/system-graphs.md)。

### 渲染后端切换与基准测试

```powershell
# 默认混合渲染（MegaLights + GI12 + 粒子 + PCG）
& $studio --scene afterlight --shadows auto --direct mega --gi gi12 --particles fireflies --pcg scatter
# 硬件光追主光与局部阴影（需支持 NV 簇加速结构 / 硬件射线查询）
& $studio --scene afterlight --rays hardware --shadows mega --local-shadows mega --light-samples 4
# 回退路径（VSM + Clustered + IBL）
& $studio --scene afterlight --shadows vsm --direct clustered --gi ibl --particles off --pcg off
# NDAG 遮挡剔除对照与 GPU Pass 计时导出
& $studio --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz all --gpu-profile target/passes.csv --gpu-overlap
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
