# NewRustEngine

基于 **Rust 2024 + Vulkan 1.3 + Slang** 构建的现代模块化实时渲染与大世界模拟引擎（全工作区共 **34 个 Crate**）。

核心技术特性涵盖：
- **几何与虚拟纹理**：全统一三角形 + `4×4×4` SGGX 稀疏体素 Cluster DAG（`.ndag` v13，含小网格零竞态固定偏移共享 64 KiB `RootPage` 子分配与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理全量入簇，废除独立传统索引 HLOD 管线）、双遍无误剔除 Reverse-Z Hi-Z、8 叉 64-lane 双层融合 BVH、硬件 Mesh Shader 三分箱 + 24.8 定点软件微三角形光栅、**UE6 风格双路径无裂缝 Nanite 曲面细分**（Immediate Dice + 6 层递归 `PatchSplit` + 位移重心逆解）、64-bit `VisBuffer64`、16 B/px Slim GBuffer、8×8 Morton 7 分箱材质 VM、SVT 8 步时间淡入虚拟纹理（`.vtex` v5）与 3 层 **RVT 运行时地形虚拟纹理**（含 Cluster 植被踩踏采样）。
- **光照、阴影与重构**：全统一 **`.ndag` MegaGeometry** 硬件光线追踪（`VK_NV_cluster_acceleration_structure` rev 4 Per-Page CLAS 紧缩池 + 3 档 GPU-Driven CLOD Cluster-BLAS + 体素树粗三角保底常驻切面 + 蒙皮/风场统一 GPU `DeformedMegaPool` 每角色仅 1 个 TLAS 实例 + `VK_NV_partitioned_acceleration_structure` rev 1 **128 m 空间分区 PTLAS**，支持 `--ray-backend khr-tlas` KHR TLAS Refit 与 `--ray-backend khr` 全厂商 KHR BLAS+TLAS 类型化配置双级回退）、双后端主阴影（`RayQuery` 圆盘软阴影 / 5 级联滚动双切片 VSM + SMRT）、Bruneton/Hillaire 物理天空、MegaLights 随机多光源、**24 级联空间哈希 `WorldCache` + 三段式波前方向缓存 + `Gi12` 屏幕探针二次弹射漫反射 GI**、截断 GGX 相位空间 ReSTIR 混合反射、Snell 电介质透射、GCS 5-tap Catmull-Rom TAA 以及可选原生 **NVIDIA NGX DLAA / DLSS-SR / DLSS-RR**。
- **大世界、物理、运动学、动画与特效**：64 KiB 缓存行对齐空间 SoA + 32 B `EntityLocation` + 16 B 线性字节带 `Commands` + 32 KiB 隔离分页/对称稀疏并行 ECS（内置自适应 `WaveCost` 与原生 `AgentRoster`）、UE 风格三态 World Partition（`.wcell` v3）+ 零实体 `FastGeo` + 5 帧双向 GPU 预热 HLOD、三维 128 m LWC 同步双 `Qbvh` 无锁 `QueryWorld`（静/动原点解耦 + 高速刚体子步外推 + 移动平台刚体 `support_delta` + `SweepHit` 表面法线）+ 异步 `Rapier3D` 物理线程、**Mover 2.0**（可插拔转换与步内 `RemainingMs` 退还、`InstantMovementEffect`/`MovementModifier`/`SimBlackboard`、离地动量继承、`ChaosMover` 动态刚体反作用冲量、2.0 s 过去+模式推演未来轨迹预测与四阶段翻越）、**UE6 UAF**（模块波次、抽象骨架、Welford 共享方差姿态搜索与 `ContinuingPoseBiasCurve`、多列 `ChooserTable`、栈式 `EvaluationVm`、有界 `BlendStack(N=4)` 溢出 DeadBlend 折叠、命名运行时 `InjectionSite`、`OffsetRootBone`/`Steering`/`StrafeWarping`、对称双人 `InteractionAlignment`、8 迭代全身接触 IK 与 `UAFMass` 远景 16 相位桶切片共享）以及 **65K 粒子 Niagara GPU Compute 特效与双边 Catmull-Rom 刀光丝带**。
- **编译器级 RDG、工程化场景管理与解耦工具链**：100% 零 Vulkan 导入的 `engine-rdg` 四阶段多队列（`Graphics / AsyncCompute / Transfer`）编译器（含 3D 向量时钟因果证明与双轨 1D 瞬态显存别名装箱——含帧内可见性/VSM 队列与按需 32 MiB `.ndag` Bank，实测 `meadow` 仅占 `1011.74 MiB` VRAM）、Sync2 全局单屏障折叠 `RhiThread`、纯 CPU 零 Vulkan `CpuSceneContext`（`--bake-dags` / `--cook-cells`）、独立无头评测/录屏包 `engine-harness`（流式 O(1) 内存 H.264 MP4），以及可选 `ui` 特性的零闪烁 GPUI 桌面工作台 `citadel-studio`（支持场景工程文件夹 UI 打开/新建/保存与活体交换链热切换、本地与外部路径资产引用管理，以及独立浮动子窗口交互式 3D/2D 资产预览）。

---

## 架构分层总览（6 Layers · 34 Crates）

| 层级 | 模块（Crates） | 说明 |
| :--- | :--- | :--- |
| **Layer 0 · 基础底座 (5)** | `engine-core` · `engine-gpu-abi` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` | 64 KiB Arena、代际句柄、零依赖跨语言 GPU ABI 常量底座、无波次屏障 DAG 任务池与异步 I/O 池、无锁 UI 遥测桥、Slang SPIR-V 与 25 个跨语言 GPU ABI 生成器 |
| **Layer 1 · 资产与模拟 (7)** | `engine-assets` · `engine-procgen` · `engine-world` · `engine-physics` · `engine-mover` · `engine-uaf` · `engine-vfx` | 资产注册表与 `.ndag`/`.vtex` 烘焙、纯数据多尺度 `HiGen` 生态散布、三态流式世界 + 统一 `StaticScene`/`FastGeo` + 并行 ECS、双轨物理、Mover 2.0、UE6 UAF 动画 VM、Niagara 特效编译 |
| **Layer 2 · RHI 与渲染核心 (5)** | `engine-rhi` · `engine-rhi-vulkan` · `engine-rdg` · `engine-render-api` · `engine-render-core` | 后端无关 RHI 契约（`RhiDevice`/`RhiBuffer`/`RhiImage`）、Vulkan 1.3 单 Bindless + 64-bit BDA + NV CLAS rev 4 + PTLAS rev 1 + `VulkanRhiDevice` 后端、四阶段多队列 RDG 编译器、**零 Vulkan/零 World 渲染契约包 `engine-render-api`**（`RenderSnapshot` / `BlackboardSlot` / `SnapshotExtensions` / `DynamicLightPacket` / RVT / 物理曝光）、**零 `engine-world`/零 `engine-vfx`** 的 1024m LWC 持久 `GPUScene`/全统一 `.ndag` MegaGeometry + PTLAS `RayScene` 与去中心化特性宿主 |
| **Layer 3 · 渲染特性包 (8)** | `render-geometry` · `render-material` · `render-shadow` · `render-lighting` · `render-denoise` · `render-effects` · `render-post` · `render-ngx` | 互不依赖的自治 `RenderSystem` 特性插件（全部 8 包零 `engine-world` 传递依赖；7 个核心包零 `engine-rhi-vulkan` / `ash` 依赖，`render-ngx` 承载原生 NGX C++17 互操作） |
| **Layer 4 · 仿真、运行时与工具 (6)** | `engine-sim` · `engine-baker` · `engine-harness` · `engine-ui` · `engine-runtime` · `engine-gpu-tests` | **纯 CPU 零 GPU 完整仿真与提取运行时 `engine-sim`**（`SimRuntime`/`ExtractionCache`/`SceneHost`/`WorldSystemGraph`/`WorldExtractor`）、纯 CPU 离线烘焙器、无头评测/录屏工具（零 UI/UAF/Assets/RenderCore 直连）、纯遥测驱动 GPUI 编辑器外壳、组合式四线程 GPU 总装运行时（`SimRuntime` + `RenderThread` + `StudioState` + 全生命周期 `EnginePlugin`），以及独立零生产依赖的 GPU 集成与物理光学契约测试包 `engine-gpu-tests` |
| **Layer 5 · 场景与应用 (3)** | `scene-afterlight` · `scene-meadow` · `citadel-studio` | 零 GPU 传递依赖的场景包（赛博朋克都市/武术竞技场、吉卜力四季草甸/3D 雪印/HiGen）与瘦身 10 模式宿主可执行程序 |

---

## 快速构建、运行与验证

### 环境前置要求
- **Rust Toolchain**：Rust `1.85+`（Workspace Edition `2024`）
- **Vulkan 1.3 SDK**：系统中已安装 Vulkan 1.3 驱动及 `slangc`（随 Vulkan SDK 提供，支持 SPIR-V 1.5、`VK_KHR_ray_query`、`VK_EXT_mesh_shader`）
- **可选 NVIDIA NGX SDK**：设置 `NGX_SDK_ROOT` 并启用 `--features dlss` 可激活原生 DLAA / DLSS-SR / DLSS-RR

### 常用命令（Windows PowerShell）

```powershell
# 1. 启动交互式 GPUI Studio 工作台（默认场景 afterlight，可切换 meadow / afterlight-combat / showcase，或从 Assets 面板打开任意场景工程文件夹）
cargo run --release -p citadel-studio
cargo run --release -p citadel-studio -- --scene showcase --ui-tab assets
cargo run --release -p citadel-studio -- --scene meadow

# 2. 纯 CPU 无头预烘焙 .ndag v13 虚拟几何与 .vtex v5 稀疏虚拟纹理（零 Vulkan 依赖，也支持 --no-default-features 无 UI 编译）
cargo run --release -p citadel-studio --no-default-features -- --bake-dags
cargo run --release -p citadel-studio --no-default-features -- --scene meadow --cook-cells target/cooked_meadow

# 3. 性能基准评测 + 代际资源/别名/BC 块全量零故障验证（验收要求 faults: 0；可附加 --ray-backend khr-tlas 或 --ray-backend khr 验证回退路径）
cargo run --release -p citadel-studio -- --scene meadow --benchmark 120 --validate-resources
cargo run --release -p citadel-studio -- --scene afterlight --benchmark 120 --validate-resources

# 4. 导出收敛静帧、系统依赖图 (systems.html) 或录制 H.264 MP4 视频
cargo run --release -p citadel-studio -- --scene meadow --shots captures/meadow --at 0.06 --at 0.45 --at 0.76
cargo run --release -p citadel-studio -- --scene afterlight --system-graphs target/graphs
cargo run --release -p citadel-studio -- --scene afterlight-combat --record-video target/combat.mp4

# 5. 全工作区静态检查与单元/边界/GPU 集成契约测试
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p engine-runtime --test module_boundaries
cargo test --workspace --lib
cargo test -p engine-gpu-tests --no-run
```

---

## 真机基准（NVIDIA GeForce RTX 5070 · 1280×720 · Release）

- **`meadow`（60 帧，零回读）**：**`192.2 FPS`**（`GT 0.13 ms | RT 1.07 ms`、`DirtyPatches 13/f`、`peak traditional 0`；`--validate-resources` 在 PTLAS / `--ray-backend khr-tlas` / `--ray-backend khr` 三路径均实测 `live: 0, faults: 0`）。
- **`afterlight`（60 帧，51,934 活跃实例 + 640 NPC + 238 车流）**：**`68.6 FPS`**（`GT 3.91 ms | RT 13.40 ms`、`peak traditional 6` 仅水体、`Ray TLAS dyn peak 8,498 / 65,536` `dropped 0`；`--validate-resources` `395,135` refs，`live: 0, faults: 0`）。
- **`afterlight-combat`（40 帧，Niagara 技能特效舞台）**：**`125.6 FPS`**（`GT 1.35 ms | RT 4.25 ms`、`peak traditional 3`；`--validate-resources` `247,411` refs，`live: 0, faults: 0`）。

---

## 文档与 Agent 工程规范导航

- [**`AGENTS.md`**](AGENTS.md)：AI Agent 架构重构十一条铁律（100% 新接口迁移核查、冗余代码与零行为变更专项清理、文件与函数粒度拆分、着色器按功能与用途分层分类、拒绝过度防御、严控环境变量、高信噪比测试简化、同步更新相关文档、远端推送与构建缓存清理）。
- [**`docs/README.md`**](docs/README.md)：技术文档总目录（索引全部 34 个模块的详细手册）。
- [**`docs/architecture.md`**](docs/architecture.md)：六层 34-Crate 系统架构、跨线程并发流水线与单帧端到端数据流。
- [**`docs/data-structures-and-abi.md`**](docs/data-structures-and-abi.md)：内存池布局、二进制归档格式与 25 个跨语言 GPU C-ABI 精确字节字典。
- [**`docs/contracts-and-interfaces.md`**](docs/contracts-and-interfaces.md)：跨模块接口契约、开放注册表与传递零 GPU CI 模块边界铁律。
- [**`docs/architecture-audit.md`**](docs/architecture-audit.md)：全工作区架构、数据结构与接口契约深度重构审计报告及 P0–P3 + Phase A–G 闭环记录。
