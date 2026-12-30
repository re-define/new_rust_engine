# NewRustEngine

基于 **Rust 2024、Vulkan 1.3 和 Slang** 的实时渲染与大世界模拟引擎。工作区按六层组织，共 **36 个 Crate**，其中新增的 `engine-input` 和 `engine-hud` 分别负责视口输入输出与画面内叠加。

## 核心能力
- **几何与虚拟纹理**：全统一三角形 + `4×4×4` SGGX 稀疏体素 Cluster DAG（`.ndag` v13，含小网格零竞态固定偏移共享 64 KiB `RootPage` 子分配与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理全量入簇，废除独立传统索引 HLOD 管线）、双遍无误剔除 Reverse-Z Hi-Z、8 叉 64-lane 双层融合 BVH、硬件 Mesh Shader 三分箱 + 24.8 定点软件微三角形光栅、**UE6 风格双路径无裂缝 Nanite 曲面细分**（Immediate Dice + 6 层递归 `PatchSplit` + 位移重心逆解）、64-bit `VisBuffer64`、16 B/px Slim GBuffer、8×8 Morton 7 分箱材质 VM、SVT 8 步时间淡入虚拟纹理（`.vtex` v5）与 3 层 **RVT 运行时地形虚拟纹理**（含 Cluster 植被踩踏采样）。
- **光照、阴影与重构**：全统一 **`.ndag` MegaGeometry** 硬件光线追踪（`VK_NV_cluster_acceleration_structure` rev 4 Per-Page CLAS 紧缩池 + 3 档 GPU-Driven CLOD Cluster-BLAS + 体素树粗三角保底常驻切面 + 蒙皮/风场统一 GPU `DeformedMegaPool` 每角色仅 1 个 TLAS 实例 + `VK_NV_partitioned_acceleration_structure` rev 1 **128 m 空间分区 PTLAS**，支持 `--ray-backend khr-tlas` KHR TLAS Refit 与 `--ray-backend khr` 全厂商 KHR BLAS+TLAS 类型化配置双级回退）、双后端主阴影（`RayQuery` 圆盘软阴影 / 5 级联滚动双切片 VSM + SMRT）、Bruneton/Hillaire 物理天空、MegaLights 随机多光源、**24 级联空间哈希 `WorldCache` + 三段式波前方向缓存 + `Gi12` 屏幕探针二次弹射漫反射 GI**、[屏幕空间优先、硬件光追补查的混合反射](docs/modules/render-effects.md)与可选 ReSTIR、Snell 电介质透射、GCS 5-tap Catmull-Rom TAA 以及可选原生 **NVIDIA NGX DLAA / DLSS-SR / DLSS-RR**。
- **大世界、物理、运动学、动画与特效**：64 KiB 缓存行对齐空间 SoA + 32 B `EntityLocation` + 16 B 线性字节带 `Commands` + 32 KiB 隔离分页/对称稀疏并行 ECS（内置自适应 `WaveCost` 与原生 `AgentRoster`）、UE 风格三态 World Partition（`.wcell` v3）+ 零实体 `FastGeo` + 5 帧双向 GPU 预热 HLOD、三维 128 m LWC 同步双 `Qbvh` 无锁 `QueryWorld`（静/动原点解耦 + 高速刚体子步外推 + 移动平台刚体 `support_delta` + `SweepHit` 表面法线）+ 异步 `Rapier3D` 物理线程、**Mover 2.0**（可插拔转换与步内 `RemainingMs` 退还、`InstantMovementEffect`/`MovementModifier`/`SimBlackboard`、离地动量继承、`ChaosMover` 动态刚体反作用冲量、2.0 s 过去+模式推演未来轨迹预测与四阶段翻越）、**UE6 UAF**（模块波次、抽象骨架、Welford 共享方差姿态搜索与 `ContinuingPoseBiasCurve`、多列 `ChooserTable`、栈式 `EvaluationVm`、有界 `BlendStack(N=4)` 溢出 DeadBlend 折叠、命名运行时 `InjectionSite`、`OffsetRootBone`/`Steering`/`StrafeWarping`、对称双人 `InteractionAlignment`、8 迭代全身接触 IK 与 `UAFMass` 远景 16 相位桶切片共享）以及 **65K 粒子 Niagara GPU Compute 特效与双边 Catmull-Rom 刀光丝带**。
- **编译器级 RDG、工程化场景管理与解耦工具链**：100% 零 Vulkan 导入的 `engine-rdg` 四阶段多队列（`Graphics / AsyncCompute / Transfer`）编译器（含 3D 向量时钟因果证明与双轨 1D 瞬态显存别名装箱——含帧内可见性/VSM 队列与按需 32 MiB `.ndag` Bank）、Sync2 全局单屏障折叠 `RhiThread`、纯 CPU 零 Vulkan `CpuSceneContext`（`--bake-dags` / `--cook-cells`）、独立无头评测/录屏包 `engine-harness`（流式 O(1) 内存 H.264 MP4），以及可选 `ui` 特性的零闪烁 GPUI 桌面工作台 `citadel-studio`（支持场景工程文件夹 UI 打开/新建/保存与活体交换链热切换、本地与外部路径资产引用管理，以及独立浮动子窗口交互式 3D/2D 资产预览）。

---

## 架构分层总览（6 Layers · 36 Crates）

| 层级 | 模块（Crates） | 说明 |
| :--- | :--- | :--- |
| **Layer 0 · 基础底座 (7)** | `engine-core` · `engine-gpu-abi` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` · `engine-input` · `engine-hud` | 内存与代次句柄、任务与 I/O、诊断数据、Slang 编译和 31 个布局检查、原生输入和 HUD 绘制列表 |
| **Layer 1 · 资产与模拟 (7)** | `engine-assets` · `engine-procgen` · `engine-world` · `engine-physics` · `engine-mover` · `engine-uaf` · `engine-vfx` | 资产注册表与 `.ndag`/`.vtex` 烘焙、纯数据多尺度 `HiGen` 生态散布、三态流式世界 + 统一 `StaticScene`/`FastGeo` + 并行 ECS、双轨物理、Mover 2.0、UE6 UAF 动画 VM、Niagara 特效编译 |
| **Layer 2 · RHI 与渲染核心 (5)** | `engine-rhi` · `engine-rhi-vulkan` · `engine-rdg` · `engine-render-api` · `engine-render-core` | 后端无关 RHI 契约（`RhiDevice`/`RhiBuffer`/`RhiImage`）、Vulkan 1.3 单 Bindless + 64-bit BDA + NV CLAS rev 4 + PTLAS rev 1 + `VulkanRhiDevice` 后端、四阶段多队列 RDG 编译器、**零 Vulkan/零 World 渲染契约包 `engine-render-api`**（`RenderSnapshot` / `BlackboardSlot` / `SnapshotExtensions` / `DynamicLightPacket` / RVT / 物理曝光）、**零 `engine-world`/零 `engine-vfx`** 的 1024m LWC 持久 `GPUScene`/全统一 `.ndag` MegaGeometry + PTLAS `RayScene` 与去中心化特性宿主 |
| **Layer 3 · 渲染特性包 (8)** | `render-geometry` · `render-material` · `render-shadow` · `render-lighting` · `render-denoise` · `render-effects` · `render-post` · `render-ngx` | 互不依赖的自治 `RenderSystem` 特性插件（全部 8 包零 `engine-world` 传递依赖；7 个核心包零 `engine-rhi-vulkan` / `ash` 依赖，`render-ngx` 承载原生 NGX C++17 互操作） |
| **Layer 4 · 仿真、运行时与工具 (6)** | `engine-sim` · `engine-baker` · `engine-harness` · `engine-ui` · `engine-runtime` · `engine-gpu-tests` | **纯 CPU 零 GPU 完整仿真与提取运行时 `engine-sim`**（`SimRuntime`/`ExtractionCache`/`SceneHost`/`WorldSystemGraph`/`WorldExtractor`）、纯 CPU 离线烘焙器、无头评测/录屏工具（零 UI/UAF/Assets/RenderCore 直连）、纯遥测驱动 GPUI 编辑器外壳、组合式四线程 GPU 总装运行时（`SimRuntime` + `RenderThread` + `StudioState` + 全生命周期 `EnginePlugin`），以及独立零生产依赖的 GPU 集成与物理光学契约测试包 `engine-gpu-tests` |
| **Layer 5 · 场景与应用 (3)** | `scene-afterlight` · `scene-meadow` · `citadel-studio` | 零 GPU 传递依赖的场景包（赛博朋克都市/武术竞技场、吉卜力四季草甸/3D 雪印/HiGen）与瘦身 10 模式宿主可执行程序 |

---

## 快速构建、运行与验证

### 视口、控制台与 HUD

默认窗口只显示 Vulkan 画面和底部命令行。点击命令行或按反引号键开始输入，回车执行，方向键上、下浏览历史。按 Esc 或点击视口将操作权交还画面。可以用 `--ui-tab assets` 启动时额外打开一个面板，用 `--hud` 在窗口、截图或录屏中开启内置叠加。

| 操作 | 命令 |
| --- | --- |
| 查看帮助、查询面板、关闭侧栏 | `help`、`ui list`、`ui hide` |
| 打开场景与资产、分区、控制、环境、GPU 或时间线 | `ui assets`、`ui chunks`、`ui controls`、`ui environment`、`ui gpu`、`ui timeline` |
| 开启或隐藏内置叠加，单独控制帧率、角色、流送和准星 | `hud on`、`hud off`、`hud stats on`、`hud ecs on`、`hud stream on`、`hud crosshair off` |
| 单次查询帧、实体和流送统计 | `stats`、`ecs.stats`、`stream.stats` |
| 切换巡游、暂停、单步、恢复正常光照、手柄试振 | `tour`、`pause`、`step`、`view lit`、`rumble` |

Windows 视口的鼠标、键盘和 XInput 手柄由 [engine-input](docs/modules/engine-input.md) 处理。GPUI 负责控制台、工具面板及窗口布局。场景可通过 `engine_sim::HudFrame` 添加自己的叠加内容，见 [HUD 接入](docs/modules/engine-hud.md)。

### 分区与场景操作

`cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell mesh` 分别测量全部激活和部分激活时的 ECS 查询。基准先对比逐实体判定与按页筛选返回的 ID 和顺序，再交替计时。整帧耗时还包括资源上传、物理和渲染，应独立使用下方双场景命令测量。

加载器会恢复场景文件已声明的 `placements`。导入和预览只操作资产或预览相机，不能添加场景实例或修改其位置。清单已有实例使用某项资产时，解除引用会返回明确错误。

### 环境前置要求
- **Rust** 使用 2024 版语言、Windows x64 MSVC 和 [rust-toolchain.toml](rust-toolchain.toml) 固定的工具链。GPUI 与平台包已同步到 0.3.0，默认 Rust 1.92 无法编译新版依赖。rustup 在此目录选择项目版本。
- **Vulkan** 需要 Vulkan 1.3 驱动、SDK 和可执行的 `slangc`。着色器以 SPIR-V 1.6 为目标，设备能力要求见 [Vulkan 后端手册](docs/modules/engine-rhi-vulkan.md)。
- **可选的 NVIDIA NGX** 在 Win64 MSVC 下启用 `--features dlss`，默认从 `target/ngx-sdk` 或显式指定的 `NGX_SDK_ROOT` 检测 SDK。运行库与设备条件见 [NGX 接入](docs/modules/render-ngx.md)。

### 常用命令（Windows 上的 PowerShell 7）

```powershell
# 1. 启动交互式 GPUI Studio 工作台（默认场景 afterlight，可切换 meadow / afterlight-combat / showcase，或从 Assets 面板打开任意场景工程文件夹）
cargo run --release -p citadel-studio
cargo run --release -p citadel-studio -- --scene showcase --ui-tab assets
cargo run --release -p citadel-studio -- --scene meadow --hud

# 2. 纯 CPU 无头预烘焙 .ndag v13 虚拟几何与 .vtex v5 稀疏虚拟纹理（零 Vulkan 依赖，也支持 --no-default-features 无 UI 编译）
cargo run --release -p citadel-studio --no-default-features -- --bake-dags
cargo run --release -p citadel-studio --no-default-features -- --scene meadow --cook-cells target/cooked_meadow

# 3. 性能基准评测 + 代际资源/别名/BC 块全量零故障验证（验收要求 faults: 0；可附加 --ray-backend khr-tlas 或 --ray-backend khr 验证回退路径）
cargo run --release -p citadel-studio -- --scene meadow --benchmark 120 --validate-resources
cargo run --release -p citadel-studio -- --scene afterlight --benchmark 120 --validate-resources

# 4. 导出收敛静帧、系统依赖图 (systems.html) 或录制 H.264 MP4 视频
cargo run --release -p citadel-studio -- --scene meadow --shots target/shots/meadow --at 0.06 --at 0.45 --at 0.76
cargo run --release -p citadel-studio -- --scene afterlight --system-graphs target/graphs
cargo run --release -p citadel-studio -- --scene afterlight-combat --record-video target/combat.mp4

# 5. 本地自动化。快速检查架构和文档，完整检查包含 GPUI 和 Vulkan 真机测试
.\scripts\check.ps1 -Suite Contracts
.\scripts\check.ps1 -Suite All
# NGX SDK 和兼容设备可用时加上 DLSS
.\scripts\check.ps1 -Suite All -Dlss

# 单独复测固定画质路线
.\target\release\citadel-studio.exe --scene afterlight --quality-gate target/tmp/afterlight
.\target\release\citadel-studio.exe --scene meadow --quality-gate target/tmp/meadow
```

**推送前在本地验收。** 新克隆先核对已有 Git 钩子，再执行 `git config --local core.hooksPath .githooks`。之后推送会自动运行完整检查，失败时中止传输。检查范围、NGX 条件和证据目录见[本地自动化手册](docs/automation.md)。

---

## 真机基准

Windows、Ryzen 7 9700X、RTX 5070、1280×720，Release 版使用场景默认参数，关闭资源检查和抓帧。原版为 `f954fb7`。短路线交替运行 5 轮，报告中位数。

| 场景 | 原版 FPS | 交付版 FPS | 交付版游戏线程 | 交付版渲染线程 |
| --- | ---: | ---: | ---: | ---: |
| Afterlight 40 帧 | 61.1 | 104.3 | 3.08 ms | 7.66 ms |
| Meadow 60 帧 | 187.9 | 190.9 | 0.11 ms | 1.01 ms |

城市的主要收益来自批量注册静态网格。修正光追容量后，Afterlight 的 240 帧和 900 帧路线均可跑完。纯 KHR 路径仍有明显的显存和吞吐开销。各版本的画面差异、换季录像指标、ECS 基准和资源检查见[交付验证与着色器对照](docs/validation.md)。

---

## 文档与 Agent 工程规范导航

- [**工程与交付规范**](AGENTS.md) 说明新增功能的扩展入口、接口迁移范围、分层约束、测试规范、按风险执行的验证与交付步骤。
- [模块审查与优化建议](docs/module-review.md) 汇总各包的问题、已落地的修改和下一步验证条件。
- [**`docs/README.md`**](docs/README.md)：技术文档总目录（索引全部 36 个模块的详细手册）。
- [**`docs/architecture.md`**](docs/architecture.md)：六层 36-Crate 系统架构、跨线程并发流水线与单帧端到端数据流。
- [**`docs/data-structures-and-abi.md`**](docs/data-structures-and-abi.md)：内存池布局、二进制归档格式与 25 个核心、4 个特效与 2 个 HUD GPU C-ABI 精确字节字典。
- [**`docs/contracts-and-interfaces.md`**](docs/contracts-and-interfaces.md) 说明跨模块接口、开放注册表与模块依赖边界。
- [**`docs/architecture-audit.md`**](docs/architecture-audit.md)：全工作区架构、数据结构与接口契约深度重构审计报告及 P0–P3 + Phase A–G 闭环记录。
