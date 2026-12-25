# `NewRustEngine` 技术文档中心

> 面向引擎架构师、图形程序员、动画/物理仿真工程师与技术美术的系统级工程参考手册。全部核心文档基于当前 **Rust 2024 · Vulkan 1.3 · 6 层 26 Crate** 重构主干源码逐行校核。

[项目主页与快速上手](../README.md#构建与运行) · [**交互式可视化架构网页**](./architecture.html) · [引擎全景架构与帧流水线](./architecture.md) · [26 个模块总索引](./modules.md) · [模块依赖边界与 CI 守卫](./module-boundaries.md) · [基础设施与并发原语](./infrastructure.md) · [UE6 文档中心与 29 模块手册](./ue6-audit/README.md) · [光照与辐射输运文档集](./lighting/README.md) · [开发与验证](../CONTRIBUTING.md)

---

## 核心全景文档（推荐优先阅读）

| 文档 | 覆盖范围与核心价值 |
| :--- | :--- |
| [**交互式可视化架构网页**](./architecture.html) | 零外链纯离线单页应用：可点击探索 6 层 26 Crate 依赖连线与每个模块的职责/算法公式/CI 边界、五线程与单帧四阶段数据流、架构支柱及 RTX 5070 实机压测看板（直接用浏览器打开即可交互）。 |
| [**引擎全景架构**](./architecture.md) | 6 层 26 Crate 依赖 DAG、五线程 + 双隔离工作池帧重叠流水线（`UI \|\| GT \|\| RT \|\| RHI \|\| Physics + IoPool`）、端到端单帧全链路数据流、全子系统核心数学基础与 RTX 5070 真机实测基线。 |
| [**26 个模块总索引**](./modules.md) | 按 6 大架构层级完整索引全部 26 个 Workspace Crate，汇总每个模块的核心职责、代表性算法与 CI 边界红线，并直达对应独立深度技术手册。 |
| [**模块依赖边界与 CI 守卫**](./module-boundaries.md) | 逐条对照 [`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 的 6 条静态审计红线，给出全部 26 Crate 真实生产/测试/构建依赖表、禁止依赖矩阵与开放扩展接口映射。 |
| [**基础设施、并发、遥测与 UI**](./infrastructure.md) | 深度解析 `engine-core`、`engine-jobs`、`engine-telemetry`、`engine-shader-build`、`engine-ui` 五大底座模块的算法公式、无锁内存序证明、SPIR-V 字节码修补与非阻塞主线程交互协议。 |

---

## 按工程问题选择阅读路线

第一次接触代码库时，建议在 [Afterlight · Port Meridian](./modules/scene-afterlight.md) 或 [Stylized Diving Bell Meadow](./modules/scene-meadow.md) 中选定一个具体实体（例如街角的 7 部件 Pico 派送员或草甸探索者），沿着数据流跨模块追踪其生命周期：

| 想弄清的工程问题 | 推荐阅读路径 |
| :--- | :--- |
| **整体结构**：26 个 Crate 如何分层解耦，单帧五个线程怎么协同零阻塞运行？ | [引擎全景架构](./architecture.md) → [26 个模块总索引](./modules.md) → [模块边界与 CI 守卫](./module-boundaries.md) |
| **开放世界与 ECS**：为什么远景街区能以 HLOD 显示，而仅近处角色触发物理与动画模拟？ | [engine-world](./modules/engine-world.md) → [场景装配](./scenes.md) → [驻留、激活与表示](./streaming.md) → [组件与快照](./world-ecs.md) |
| **物理、移动与动画同步**：角色踩上移动平台后如何无抖动求解碰撞、驱动骨骼并在高速转身时零拖影？ | [时钟与步号](./engine-time.md) → [engine-physics](./modules/engine-physics.md) → [engine-mover](./modules/engine-mover.md) → [engine-uaf](./modules/engine-uaf.md) → [动画物理同步](./animation-physics-sync.md) |
| **虚拟几何与虚拟纹理**：网格如何烘焙成 `.ndag` v12 混合三角 + SGGX 体素簇与 `.vtex` v5 瓦片，并在 GPU 两趟 Hi-Z 光栅化与系统性 RVT 烘焙？ | [engine-assets](./modules/engine-assets.md) → [CLOD 与 Nanite 对照](./clod.md) → [系统性 RVT 手册](./rvt.md) → [render-geometry](./modules/render-geometry.md) → [render-material](./modules/render-material.md) → [NDAG 剔除与阴影遍历](./ndag-culling.md) |
| **RHI、着色器与 RDG**：Vulkan 1.3 三队列四时间线、Sync2 屏障折叠（-49.5%）与 1D 区间瞬态堆别名如何工作？ | [engine-rhi](./modules/engine-rhi.md) → [engine-rhi-vulkan](./modules/engine-rhi-vulkan.md) → [engine-shader-build](./modules/engine-shader-build.md) → [engine-render-core](./modules/engine-render-core.md) → [GPU 内存与瞬态别名](./gpu-memory.md) |
| **实时光追、阴影、全局光照与后处理**：MegaLights、24 级 `WorldCache`、`Gi12`、VSM、虚像视差反射滤波与 DLSS-RR 如何串联？ | [光照原理总览](./lighting/README.md) → [render-shadow](./modules/render-shadow.md) → [render-lighting](./modules/render-lighting.md) → [render-denoise](./modules/render-denoise.md) → [render-effects](./modules/render-effects.md) → [render-post](./modules/render-post.md) → [render-ngx](./modules/render-ngx.md) |
| **并发、IO、遥测与 Studio UI**：如何实现无锁三缓冲、防饥饿多车道 IO、Win32 零抢焦视口与 120 帧卡顿检测？ | [基础设施与并发原语](./infrastructure.md) → [系统依赖与执行图](./system-graphs.md) → [engine-ui](./modules/engine-ui.md) → [citadel-studio](./modules/citadel-studio.md) |
| **新增扩展能力**：新增实体标签、着色模型、移动模式、动画状态、渲染系统或 Studio 面板应该把代码放在哪里？ | [模块边界与扩展点](./module-boundaries.md) → [故障排查与操作指南](./operations.md) |

---

## 专题深度文档目录

### 仿真、世界与内存架构
- **世界存储与内存布局**：[世界 ECS 与快照](./world-ecs.md) · [内存布局与拷贝边界](./memory-layout.md) · [流式驻留与表示](./streaming.md) · [系统依赖与执行图](./system-graphs.md) · [ECS 架构评审](./ecs-review.md)
- **物理与角色运动**：[物理基础](./physics-basics.md) · [物理查询与异步模拟](./physics.md) · [Mover 角色控制](./mover.md) · [Chaos 与骨骼物理对照](./unreal-physics.md)
- **动画与 UAF 运行时**：[动画基础](./animation-basics.md) · [动画批量求值](./animation-runtime.md) · [UAF 图编译与运行时](./uaf.md) · [动画与物理因果同步](./animation-physics-sync.md) · [虚幻动画蓝图与 UAF 对照](./unreal-animation.md)

### 渲染、几何、光照与显存
- **几何、材质与渲染管线**：[渲染全景与光追场景](./rendering.md) · [**系统性运行时虚拟纹理（RVT）技术手册**](./rvt.md) · [**全 GPU Pass 算法、数学原理与性能手册**](./gpu-passes-algorithms.md) · [**风格化渲染管线与潜水钟草甸场景技术手册**](./stylized-meadow.md) · [CLOD 算法与 Nanite 对照](./clod.md) · [NDAG 遍历与阴影视图](./ndag-culling.md) · [几何、材质与贴图专题](./geometry-material-texture.md) · [GPU 内存分配与瞬态别名](./gpu-memory.md)
- **光照与辐射输运文档集（`docs/lighting/`）**：[导读](./lighting/README.md) · [光路与辐射传输](./lighting/transport.md) · [表面解析](./lighting/surface.md) · [物理天空与大气](./lighting/sky.md) · [主阴影与局部阴影](./lighting/shadows.md) · [直接光与 MegaLights](./lighting/direct.md) · [直接光解调滤波](./lighting/direct-filter.md) · [随机采样与复用](./lighting/sampling.md) · [世界空间辐射度缓存](./lighting/world-cache.md) · [屏幕探针与采集](./lighting/gather.md) · [探针体设计](./lighting/probes.md) · [方向性辐射度缓存](./lighting/radiance-cache.md) · [二次命中着色](./lighting/hit-lighting.md) · [镜面反射](./lighting/reflection.md) · [电介质透射](./lighting/transmission.md) · [时域重建与历史](./lighting/reconstruction.md) · [色调映射与输出](./lighting/output.md) · [帧流程](./lighting/frame.md) · [光照 Pass 清单](./lighting/passes.md) · [验证与排查](./lighting/validation.md) · [与 Lumen / MegaLights 对照](./lighting/comparison.md) · [虚幻源码对照索引](./lighting/sources.md)

### UE 5.10 / 6.0 源码全景审计与路线图
- **UE6 模块化文档中心（29 个核心模块独立手册）**：[UE6 文档中心](./ue6-audit/README.md) · [UE6 全景架构与帧流水线](./ue6-audit/architecture.md) · [UE6 29 个核心模块总索引](./ue6-audit/modules.md) · [UE6 模块边界与 .Build.cs 依赖](./ue6-audit/module-boundaries.md)
- **源码深度专题审计与路线图**：
  - [01 · Core / StateStream / FastGeo / Mass / PCG](./ue6-audit/01-core-world-streaming-crowd.md)
  - [02 · Chaos / Mover / UAF](./ue6-audit/02-physics-mover-uaf.md)
  - [03 · Nanite / Substrate / VT / VSM / RDG / VulkanRHI](./ue6-audit/03-geometry-material-shadow-rhi.md)
  - [04 · LumenPT / Lumen / MegaLights / 后处理](./ue6-audit/04-lighting-lumen-lumenpt-megalights-post.md)
  - [05 · 全 26 模块差距分析与改进路线图](./ue6-audit/05-engine-gap-analysis-and-roadmap.md)
  - [06 · 《巫师 4》演示还原可行性与场景蓝图](./ue6-audit/06-witcher4-demo-feasibility-and-scene-plan.md)

### 场景资产、实验测量与历史归档
- **场景与离线资产**：[场景装配指南](./scenes.md) · [制作与重建离线资产](../assets/README.md) · [操作与故障排查](./operations.md)
- **基准与实验测量**：[Afterlight 潮汐港实验记录](./afterlight.md) · [原始测量数据目录](./measurements/README.md) · [双 ECS 基准对比](./dual-ecs-benchmark.md) · [世界分区验收](./partition-validation.md)
- **历史演进归档**：[早期整帧工程评审](./engineering-review.md) · [Highpass 回归分析](./highpass.md) · [World 与快照演进](./highpass-p03.md) · [角色调度与分区演进](./highpass-p45.md) · [Traversal 动作训练场](./traversal.md) · [历史场景归档（Shared / Highpass / Greenreach）](./archive/scene-shared.md)（[Highpass](./archive/scene-highpass.md) · [Greenreach](./archive/scene-greenreach.md)）
