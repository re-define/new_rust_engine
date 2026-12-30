# NewRustEngine 技术文档中心（Documentation Index）

工作区含 **37 个 Crate** 和 **187 个 Slang 源文件**，后者包括头文件与契约测试。源文件数与实际编译的着色器目标数分开统计。

- [工程与交付规范](../AGENTS.md) 汇总模块边界、扩展入口、测试规范、回归定位、验证要求与交付清单。

---

## 一、顶层文档

1. [**系统架构全景（`architecture.md`）**](architecture.md)：六层无环依赖拓扑、五主线程 + 双池并发模型，以及从纯 CPU `engine-sim` 到四阶段 RDG 编译与 Vulkan 1.4/1.3 时间线提交的单帧数据流。
2. [**数据结构、二进制归档与 GPU ABI（`data-structures-and-abi.md`）**](data-structures-and-abi.md)：代次句柄、64 KiB 空间块、32 KiB ECS 组件页、`FastGeo`、三种磁盘格式、核心像素/间接缓冲及 31 个跨语言共享结构体字节规范。
3. [**跨模块接口契约与依赖边界（`contracts-and-interfaces.md`）**](contracts-and-interfaces.md)：ECS 钩子/关系/消息、物理-移动-UAF 解耦协议、RHI/RDG/`RenderSystem`/`BlackboardSlot`/`WorldExtractor` 契约、开放注册表与 `module_boundaries` 检查规则。
4. [**推送前的本地检查（`automation.md`）**](automation.md)：Git 钩子启用方法、工作区检查、GPU 画质门禁及失败定位。
5. [**真机验证与性能对照（`validation.md`）**](validation.md)：构建配置、吞吐、帧时间、显存和光影回归实测记录。
6. [**逐模块审查与后续验证（`module-review.md`）**](module-review.md)：按包汇总关键行为与后续验证条件。
7. [**架构审计摘要（`architecture-audit.md`）**](architecture-audit.md)：全工作区当前架构不变量、可重复验证入口与已知演进权衡。

### 维护手册

运行 `cargo test -p engine-runtime --test documentation` 可独立执行[文档检查](../crates/engine-runtime/tests/documentation.rs)。新增或调整包时，按 Cargo 包名维护手册文件名与一级标题，并同步更新本页、[根目录概览](../README.md)、[架构表和分层图](architecture.md)、[逐模块审查](module-review.md)及[分层规则](../crates/engine-runtime/tests/module_boundaries/layers.rs)。

本地链接和图片相对于所在文档解析并逐级检查大小写；模块手册中的 `src/` 路径从对应包目录起算，`shaders/` 从仓库根目录起算。标为 `text` 的源码树须以包目录或其子目录开头，使用四字符缩进，同级并列文件以 ` & ` 分隔。

---

## 二、工作区模块手册

### Layer 0 — 基础原语、输入、音频、HUD、任务调度与构建底座（8 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-core.md`](modules/engine-core.md) | 64 KiB 对齐 `WorldMemoryArena`（位图防重释与安全载荷视图）、代际句柄、确定性哈希、定点步长 `StepPlan`、拓扑 `SystemGraph` 与 `TraversalMotion`/`MotionProgram` 桥接原语 |
| [`modules/engine-gpu-abi.md`](modules/engine-gpu-abi.md) | 零依赖的跨 CPU/GPU 布局常量与 Cluster DAG 硬限制（`dag_limits`）单一真相源 |
| [`modules/engine-jobs.md`](modules/engine-jobs.md) | 绑核 Chase-Lev 工作窃取计算池 `WorkerPool`、原子计数器 DAG `ScopedJobGraph` 与 4 级优先级异步 `IoPool` |
| [`modules/engine-audio.md`](modules/engine-audio.md) | 游戏时间事件、场景音频清单、短音效缓存与 Kira 流式播放 |
| [`modules/engine-input.md`](modules/engine-input.md) | 视口输入协议、原生 Win32 键鼠事件采集、XInput 手柄轮询与双马达震动输出 |
| [`modules/engine-hud.md`](modules/engine-hud.md) | 输出像素坐标的文字、条形图、准星与矩形绘制列表，按需生成 16×16 分块索引 |
| [`modules/engine-telemetry.md`](modules/engine-telemetry.md) | 资产目录、三缓冲遥测快照、类型化 `UiCommand` 与按需订阅的 `TelemetrySections` |
| [`modules/engine-shader-build.md`](modules/engine-shader-build.md) | Slang 编译、传递依赖追踪、SPIR-V 补丁与核心/VFX/HUD 三组共享结构体布局生成和断言 |

### Layer 1 — 资产与模拟领域层（7 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-assets.md`](modules/engine-assets.md) | 类型隔离双层游标 `AssetRegistry`、16 寄存器 SSA 材质字节码、5D QEM + 16 射线 SGGX 体素 `.ndag` v13 与覆盖率校准 `.vtex` v5 |
| [`modules/engine-procgen.md`](modules/engine-procgen.md) | 纯数据 Poisson 生态散布（无边缘死区）、`TerrainSurface` 契约与多尺度分块 `HiGenScheduler` |
| [`modules/engine-world.md`](modules/engine-world.md) | 64 KiB `SpatialBlock` SoA + 32 KiB 分页/稀疏并行 ECS、三态 World Partition、`.wcell` v3、`StaticScene` + `FastGeo`、5 帧预热 HLOD 与 250 桶仿真 LOD |
| [`modules/engine-physics.md`](modules/engine-physics.md) | 静/动分离双 `Qbvh` 无锁同步 `QueryWorld`（含多子步平台包络）、128 m LWC 异步 `RapierBackend`、按需 CCD 与球铰角电机投影 |
| [`modules/engine-mover.md`](modules/engine-mover.md) | Mover 2.0 权威 `MoverSyncState`、可插拔模式转换与步内 `RemainingMs` 退还、`MovementModifier`/`SimBlackboard`、动量继承、反作用冲量与 2.0 s 轨迹预测 |
| [`modules/engine-uaf.md`](modules/engine-uaf.md) | UE6 UAF 模块波次、抽象骨架、Welford 姿态搜索、多列 `ChooserTable`、栈式 `EvaluationVm`、有界 `BlendStack(N=4)`、命名 `InjectionSite` 与 8 迭代全身接触 IK |
| [`modules/engine-vfx.md`](modules/engine-vfx.md) | Niagara 风格模块化粒子资产、`VfxDataChannel`、三路发射累加器、双轨三次 Catmull-Rom 刀光丝带与相机相对 `VfxFramePacket` 编译 |

### Layer 2 — 渲染硬件接口与图编译层（5 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-rhi.md`](modules/engine-rhi.md) | 后端无关的 `RhiDevice`/`RhiBuffer`/`RhiImage`、64-bit 句柄、128 B 栈内联 `PushConstants`、`RenderEncoder`/`ImmediateEncoder`、`RhiFramePacket` 因果校验与无头审计 |
| [`modules/engine-rhi-vulkan.md`](modules/engine-rhi-vulkan.md) | Vulkan 1.4/1.3 协商、`maintenance5` 内联着色器、`VulkanRhiDevice`、3 队列 + 4 Timeline `RhiThread`、校准时间戳、Sync2 单屏障折叠与原生 `ash::nv` CLAS/PTLAS |
| [`modules/engine-rdg.md`](modules/engine-rdg.md) | 后端无关的四阶段多队列图编译器：子资源级死 Pass 剔除、EDF 多波次 Fork/Join + 3D 向量时钟证明、双轨 1D 瞬态别名装箱与 `MergeRenderPasses` |
| [`modules/engine-render-api.md`](modules/engine-render-api.md) | 渲染公共契约：`RenderSnapshot`/`FrameColumn`、渲染开关、物理曝光、大气/SVT/RVT、`BlackboardSlot`、`SnapshotExtensions`/`DynamicLightPacket` 与重建接口 |
| [`modules/engine-render-core.md`](modules/engine-render-core.md) | `RenderSystemGraph` 与全信号 `BlackboardSlot` 写审计、1024 m LWC 持久 `GPUScene`、`.ndag` MegaGeometry + PTLAS/KHR `RayScene`、共享 `RootPage` 流式与 SVT/RVT |

### Layer 3 — 去中心化渲染特性层（8 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/render-geometry.md`](modules/render-geometry.md) | 双遍 Reverse-Z Hi-Z 剔除、8 叉 64-lane 融合 BVH、硬件三分箱 Mesh Shader + 24.8 定点软光栅、双路径 Nanite 曲面细分与 64 桶 SGGX 体素 3D DDA |
| [`modules/render-material.md`](modules/render-material.md) | `RvtBakeStage` 俯视烘焙、8×8 Morton Z 序 7 分箱、解析重心微分 + 2 次迭代位移重心逆解、16 寄存器 SSA 材质 VM 与 16 B/px Slim GBuffer |
| [`modules/render-shadow.md`](modules/render-shadow.md) | 互斥双后端主阴影：硬件 `RayQuery` 圆盘抖动阴影与 15 阶段 5 级联双切片滚动 VSM + 溢出自愈 + SMRT 接触硬化软阴影 |
| [`modules/render-lighting.md`](modules/render-lighting.md) | Hillaire 物理大气 LUT、半分辨率 HZB GTAO、两级 Froxel 光源网格、MegaLights 随机多光源、24 级联 `WorldCache`、波前方向缓存与 `Gi12` 屏幕探针二次弹射 |
| [`modules/render-denoise.md`](modules/render-denoise.md) | 半影方差扩张太阳阴影时间滤波、植被透射特化漫反射 3×3 À-Trous 滤波与镜面虚像点视差重投影反射时间滤波 |
| [`modules/render-effects.md`](modules/render-effects.md) | 屏幕优先硬件补查混合反射与可选 ReSTIR、Snell + Beer-Lambert 电介质透射、7 塔积云天穹、无状态发光粒子与 65K Niagara GPU 粒子/刀光 |
| [`modules/render-post.md`](modules/render-post.md) | 重构引导、64 桶自动曝光、六层 Bloom、GCS TAA、ACES 色调映射、调试视图与最终 `HudComposite` 合成 |
| [`modules/render-ngx.md`](modules/render-ngx.md) | NVIDIA NGX C++17 原生 FFI 桥接（DLAA / DLSS-SR / DLSS-RR Preset E），支持启动前 Vulkan 扩展注入与无 SDK 自动回退原生 TAA |

### Layer 4 — 纯 CPU 仿真、运行时组装与工具链层（6 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-sim.md`](modules/engine-sim.md) | 纯 CPU 仿真与提取运行时：`SimRuntime`、`ExtractionCache`/`RenderWorld`、`SceneHost`/`SceneBuilder`/`CpuSceneContext`、`WorldSystemGraph`、`WorldExtractor` 与 `HiGenRuntime` |
| [`modules/engine-baker.md`](modules/engine-baker.md) | 纯 CPU 离线资产烘焙库（并行 `.ndag` v13 虚拟几何与 `.vtex` v5 BC5/BC7 虚拟纹理预编译及跨场景去重） |
| [`modules/engine-harness.md`](modules/engine-harness.md) | 无头基准遥测、`.ndag` 流式误差审计、固定路线画质与队列门禁、交互式甘特 `systems.html` 与 22 Mbps OpenH264 MP4 录制 |
| [`modules/engine-runtime.md`](modules/engine-runtime.md) | 四线程 GPU 总装运行时（`SimRuntime` + `RenderThread` + `StudioState`）、全生命周期 `EnginePlugin` 与边界/文档/卫生契约测试 |
| [`modules/engine-ui.md`](modules/engine-ui.md) | 纯遥测驱动的 GPUI 桌面工作台：默认视口 + 控制台、按命令订阅的 6 项面板、独立资产预览窗口与有序停机 |
| [`modules/engine-gpu-tests.md`](modules/engine-gpu-tests.md) | 开发依赖隔离的真机 GPU 回归套件，覆盖物理光学、日照阴影开关对照、几何/流送、HUD、显存与可选 NGX |

### Layer 5 — 场景包与宿主应用层（3 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/scene-afterlight.md`](modules/scene-afterlight.md) | 赛博朋克海滨都市（投影店招灯带、320 辆 `NaniteAssembly` IDM 车流 + 260 名 UAF 避障行人）与 12 秒四幕 Niagara 武术对决舞台 |
| [`modules/scene-meadow.md`](modules/scene-meadow.md) | 18 秒夏秋冬三季流转、外包球面法线传递落叶、草丛风浪踩踏恢复与 `3.125 cm/texel` RVT + Nanite 曲面细分 3D 雪地足迹 |
| [`modules/citadel-studio.md`](modules/citadel-studio.md) | 唯一下游可执行程序与 11 模式 CLI 入口（交互 Studio、离线烘焙、`.wcell` 打包、基准/画质门禁、系统图导出、静帧、闪烁审计与离线录屏） |
