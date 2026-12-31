# NewRustEngine 维护手册

工作区含 **40 个 Crate** 和 **187 个 Slang 源文件**。Slang 统计包含公共头与契约测试，编译目标另按各包构建脚本登记。

## 先选工作流程

1. **开发和发布**　从[创建游戏项目](game-projects.md)开始，查[玩法示例](modules/game-skyway.md)、[移动规则](modules/game-skyway.md#移动与体力)、[动作重建](game-projects.md#角色动作与重建)和[可执行入口](modules/player-skyway.md)。场景检查和导入使用 [Studio](modules/citadel-studio.md)。
2. **理解架构**　沿[单帧交接](architecture.md)追踪输入到画面，按[接口契约](contracts-and-interfaces.md)确认谁能写数据，按[数据布局](data-structures-and-abi.md)维护格式版本。
3. **修改模块**　在下面的目录查入口，用[模块审查表](module-review.md)选回归，用[文档规范](writing-guide.md)维护本批改动。
4. **验证和运维**　先查[游戏验收与缺口](game-validation.md)、[引擎实测](validation.md)和[架构风险](architecture-audit.md)。构建环境、检查、报告与缓存维护见[本地自动化](automation.md)。

## 按改动查入口

| 想做的改动 | 先看 | 接着核对 |
| --- | --- | --- |
| 首次运行、增加控制台命令或面板 | [启动说明](../README.md) · [工作台](modules/engine-ui.md) | [命令和遥测](modules/engine-telemetry.md) · [宿主](modules/citadel-studio.md) |
| 修改流送预算、区块卸载、远处实体休眠或高频迁移 | [世界与 ECS](modules/engine-world.md) · [任务池](modules/engine-jobs.md) | [仿真](modules/engine-sim.md) · [基准与边界](validation.md) |
| 新增场景行为、定时音效和叠加 | [场景作者入口](modules/engine-sim.md) · [音频](modules/engine-audio.md) | [输入](modules/engine-input.md) · [HUD](modules/engine-hud.md) |
| 修改运动或动画 | [角色移动](modules/engine-mover.md) · [骨架求值](modules/engine-uaf.md) | [物理查询](modules/engine-physics.md) · [共享时钟](modules/engine-core.md) |
| 改材质、着色器或渲染阶段 | [渲染接口](modules/engine-render-api.md) · [渲染内核](modules/engine-render-core.md) | [布局与 ABI](data-structures-and-abi.md) · [构建器](modules/engine-shader-build.md) · [渲染图](modules/engine-rdg.md) |
| 排查画质或性能回归 | [评测工具](modules/engine-harness.md) · [渲染回归对照](validation.md#渲染与着色器复验2026-12-31) | [真机夹具](modules/engine-gpu-tests.md) · [自动化](automation.md) |
| 拆包、重构或交接维护 | [架构与线程](architecture.md) · [跨包契约](contracts-and-interfaces.md) | [逐包审查](module-review.md) · [架构审计](architecture-audit.md) |

[工程约定](../AGENTS.md)说明基线、测试、提交与交付要求。在仓库根目录执行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts` 可复查索引、分层、源码引用、手册及可执行示例。流送、独立导出与整机检查见[验证套件](automation.md)。

## 六层模块目录

各手册的包路径直达对应 `Cargo.toml`。查当前依赖可用 `cargo tree --locked --offline -p engine-runtime --depth 1`，按需替换包名。需要区分运行、构建与开发依赖时，参见[边界契约](contracts-and-interfaces.md#5-本地依赖边界与源码检查)。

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
| [`modules/engine-world.md`](modules/engine-world.md) | 64 KiB `SpatialBlock` SoA + 32 KiB 分页/稀疏并行 ECS、三态 World Partition、`.wcell` v4、`StaticScene` + `FastGeo`、HLOD 预热与解码预算、 250 桶仿真 LOD |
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

### Layer 4 — 纯 CPU 仿真、运行时组装与工具链层（7 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-sim.md`](modules/engine-sim.md) | 纯 CPU 仿真与提取运行时：`SimRuntime`、`ExtractionCache`/`RenderWorld`、`SceneHost`/`SceneBuilder`/`CpuSceneContext`、`WorldSystemGraph`、`WorldExtractor` 与 `HiGenRuntime` |
| [`modules/engine-baker.md`](modules/engine-baker.md) | 纯 CPU 离线资产烘焙库（并行 `.ndag` v13 虚拟几何与 `.vtex` v5 BC5/BC7 虚拟纹理预编译及跨场景去重） |
| [`modules/engine-harness.md`](modules/engine-harness.md) | 无头基准遥测、`.ndag` 流式误差审计、固定路线画质与队列门禁、交互式甘特 `systems.html` 与 22 Mbps OpenH264 MP4 录制 |
| [`modules/engine-runtime.md`](modules/engine-runtime.md) | 四线程 GPU 总装运行时（`SimRuntime` + `RenderThread` + `StudioState`）、全生命周期 `EnginePlugin` 与边界/文档/卫生契约测试 |
| [`modules/engine-ui.md`](modules/engine-ui.md) | 纯遥测驱动的 GPUI 桌面工作台：默认视口 + 控制台、按命令订阅的 6 项面板、独立资产预览窗口与有序停机 |
| [`modules/engine-player.md`](modules/engine-player.md) | 读取游戏清单、解析资源闭包、导出 Windows x64 目录，驱动独立窗口、时钟、输入、音频和帧报告 |
| [`modules/engine-gpu-tests.md`](modules/engine-gpu-tests.md) | 开发依赖隔离的真机 GPU 回归套件，覆盖物理光学、日照阴影开关对照、几何/流送、HUD、显存与可选 NGX |

### Layer 5 — 场景包与宿主应用层（5 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/scene-afterlight.md`](modules/scene-afterlight.md) | 赛博朋克海滨都市（投影店招灯带、`NaniteAssembly` IDM 车流和[场景清单](../scenes/afterlight/scene.json)指定的 UAF 避障行人）与 12 秒四幕 Niagara 武术对决舞台 |
| [`modules/scene-meadow.md`](modules/scene-meadow.md) | 18 秒夏秋冬三季流转、外包球面法线传递落叶、草丛风浪踩踏恢复与 `3.125 cm/texel` RVT + Nanite 曲面细分 3D 雪地足迹 |
| [`modules/citadel-studio.md`](modules/citadel-studio.md) | 工作台与 11 模式 CLI 入口（交互 Studio、离线烘焙、`.wcell` 打包、基准/画质门禁、系统图导出、静帧、闪烁审计与离线录屏） |
| [`modules/game-skyway.md`](modules/game-skyway.md) | 第三人称平台跳跃的关卡、体力与移动规则、UAF、HUD 和跨区折返验收 |
| [`modules/player-skyway.md`](modules/player-skyway.md) | 将游戏逻辑静态链接到独立宿主的可执行入口 |
