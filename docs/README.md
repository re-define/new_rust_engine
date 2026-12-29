# NewRustEngine 技术文档中心（Documentation Index）

工作区含 **36 个 Crate** 和 **182 个 Slang 源文件**，后者包括头文件与契约测试。源文件数与实际编译的着色器目标数分开统计。

- [工程与交付规范](../AGENTS.md) 汇总模块边界、扩展入口、回归定位方法、验证要求和交付清单。

---

## 一、全局顶层设计、数据布局、契约与审计文档

1. [**系统架构全景（`architecture.md`）**](architecture.md)
   - 六层无环依赖拓扑、五条主线程与共享 `WorkerPool`、后台 `IoPool` 的协作，以及从纯 CPU `engine-sim` 到四阶段 RDG 编译与 Vulkan 1.3 时间线提交的单帧生命周期。
2. [**核心数据结构、二进制归档与跨语言 GPU ABI（`data-structures-and-abi.md`）**](data-structures-and-abi.md)
   - 代次句柄、64 KiB 空间块、32 KiB ECS 组件页、`FastGeo`、三种磁盘格式和像素布局。列出 25 个核心、4 个 VFX 与 2 个 HUD 的共享结构。
3. [**跨模块接口契约与本地架构检查（`contracts-and-interfaces.md`）**](contracts-and-interfaces.md)
   - ECS 元数据/只读延迟 `HookQueue`/双向关系/多消费者 `MessageCursor`、物理-移动-UAF 零循环三层桥接契约、`RhiDevice`/`RenderEncoder`/`RhiFramePacket`、`BlackboardSlot` + `WorldExtractor`/`SnapshotExtensions`、纯 CPU `SceneHost` 协议、开放扩展注册表与 `module_boundaries.rs` 强制执行的本地依赖闭包规则。
4. [**全工作区深度重构与改进审计报告（`architecture-audit.md`）**](architecture-audit.md)
   - 已修正的接口、资源与调度缺陷及历史审计记录。
5. [逐模块审查与优化建议](module-review.md) 按包区分本轮修改与后续值得验证的假设。
6. [真机验证与性能对照](validation.md) 记录构建配置、正常吞吐、帧时间、显存和光影检查范围。
7. [推送前的本地检查](automation.md) 说明 Git 钩子的启用方法、工作区检查、GPU 画质门禁及失败定位。

### 维护手册

运行 `cargo test -p engine-runtime --test documentation`，完整工作区测试也会执行这组[文档检查](../crates/engine-runtime/tests/documentation.rs)。新增或移动包时，按 Cargo 包名维护手册文件名与一级标题，同步更新本页、[根目录概览](../README.md)、[架构表和分层图](architecture.md)、[逐模块审查](module-review.md)及[分层规则](../crates/engine-runtime/tests/module_boundaries/layers.rs)。

本地链接和图片相对于所在文档解析，逐级检查路径大小写。模块手册中的 `src/` 文件路径从对应包目录起算，`shaders/` 路径从仓库根目录起算。标为 `text` 的源码树以包目录或其子目录开头，用四个字符表示一级缩进，同级并列文件用 ` & ` 分隔。历史审计记录中的旧路径可以保留，实际链接仍须有效。检查不访问外部网址，也不校验页面锚点。

---

## 二、工作区模块手册

### Layer 0 — 基础原语、输入、HUD、任务调度与构建底座（7 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-core.md`](modules/engine-core.md) | 64 KiB 对齐 `WorldMemoryArena`（含位图防重释与安全载荷视图）、代际句柄、确定性哈希、定点帧步长 `StepPlan`、拓扑 `SystemGraph` 与 `TraversalMotion`/`MotionProgram` 桥接原语 |
| [`modules/engine-gpu-abi.md`](modules/engine-gpu-abi.md) | 零依赖跨 CPU/GPU 布局常量与 Cluster DAG 硬限制（`dag_limits`）单一真相源，消除跨包 `#[path]` 源码偷渡 |
| [`modules/engine-jobs.md`](modules/engine-jobs.md) | `core_affinity` 绑核计算池、无波次屏障原子计数器 DAG `ScopedJobGraph`、4 级优先级带抢占取消异步 `IoPool` |
| [`modules/engine-input.md`](modules/engine-input.md) | 视口输入协议、原生 Win32 窗口事件、手柄轴与双马达震动输出 |
| [`modules/engine-hud.md`](modules/engine-hud.md) | 按输出像素组织的文字、条形图、准星与自定义矩形，按需生成分块索引 |
| [`modules/engine-telemetry.md`](modules/engine-telemetry.md) | 资产目录、三缓冲快照、类型化 `UiCommand` 与 `TelemetrySections` |
| [`modules/engine-shader-build.md`](modules/engine-shader-build.md) | Slang 编译、依赖追踪、SPIR-V 补丁与核心、VFX、HUD 三组布局生成及断言 |

### Layer 1 — 资产与模拟领域层（7 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-assets.md`](modules/engine-assets.md) | 类型隔离双层游标 `AssetRegistry`、16 寄存器 SSA 材质字节码、体积约束 5D QEM + 16 射线 SGGX 体素 `.ndag` v13、BC5/BC7 与覆盖率校准 `.vtex` v5 |
| [`modules/engine-procgen.md`](modules/engine-procgen.md) | 零资产依赖纯数据 Poisson 生态散布（无边缘死区）与多尺度分块 `HiGenScheduler` |
| [`modules/engine-world.md`](modules/engine-world.md) | 64 KiB `SpatialBlock` SoA + 32 KiB 隔离分页/稀疏并行 ECS、三态 World Partition、`.wcell` v3、统一 `StaticScene` + `FastGeo`、5 帧预热 HLOD 与 250 桶仿真 LOD |
| [`modules/engine-physics.md`](modules/engine-physics.md) | 静态/动态双 `Qbvh` 无锁同步 `QueryWorld`（含多子步平台包络）、128m LWC 异步 `RapierBackend`、按需 CCD 与球铰角电机/父锚点硬投影 |
| [`modules/engine-mover.md`](modules/engine-mover.md) | Mover 2.0 权威 `MoverSyncState`、可插拔转换与步内 `RemainingMs` 退还、`InstantMovementEffect`/`MovementModifier`/`SimBlackboard`、离地动量继承、`ChaosMover` 反作用冲量、4 次迭代跨阶扫掠与 2.0 s 模式推演轨迹 |
| [`modules/engine-uaf.md`](modules/engine-uaf.md) | UE6 UAF 模块波次、抽象骨架、Welford 姿态搜索 + `ContinuingPoseBiasCurve`、多列 `ChooserTable`、栈式 `EvaluationVm`、有界 `BlendStack(N=4)`、命名 `InjectionSite`、`OffsetRootBone`/`Steering`/`StrafeWarping` 与 8 迭代全身 IK |
| [`modules/engine-vfx.md`](modules/engine-vfx.md) | Niagara 风格模块化粒子资产、解耦 `VfxDataChannel`、三路发射累加器、零滞后双轨三次 Catmull-Rom 刀光丝带与相机相对 `VfxFramePacket` 编译 |

### Layer 2 — 渲染硬件接口与图编译层（5 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-rhi.md`](modules/engine-rhi.md) | 100% 零后端依赖的 `RhiDevice`/`RhiBuffer`/`RhiImage`、64-bit 透明句柄、128B 栈内联 `PushConstants`、`RenderEncoder`/`ImmediateEncoder`、`RhiFramePacket` 因果校验与无头 `MockRhiDevice` |
| [`modules/engine-rhi-vulkan.md`](modules/engine-rhi-vulkan.md) | Vulkan 1.3 Dynamic Rendering、生产端 `VulkanRhiDevice`、3 队列 + 4 Timeline `RhiThread`、单全局 Bindless Set 0 + 64-bit BDA、Sync2 全局单屏障折叠、`ResourceValidation`、NV CLAS rev 4 全原语与 PTLAS rev 1 空间分区 |
| [`modules/engine-rdg.md`](modules/engine-rdg.md) | 零 Vulkan 导入的四阶段多队列图编译器：子资源覆盖死 Pass 剔除、EDF 单调多波次 Fork/Join + 3D 向量时钟证明、双轨 1D 瞬态别名装箱与 `MergeRenderPasses` |
| [`modules/engine-render-api.md`](modules/engine-render-api.md) | 零 Vulkan/零 World 渲染公共契约：`RenderSnapshot`/`RenderColumns`/`FrameColumn`、渲染开关配置、物理曝光、大气/SVT/RVT、`BlackboardSlot`、`SnapshotExtensions`/`DynamicLightPacket` 与重建接口 |
| [`modules/engine-render-core.md`](modules/engine-render-core.md) | 零 `engine-world`/零 `engine-vfx` 去中心化 `RenderSystemGraph`、全 9 信号 `BlackboardSlot` 写审计、1024m LWC 持久 `GPUScene`、全统一 `.ndag` MegaGeometry + PTLAS `RayScene`、共享 `RootPage` `.ndag` 流式、SVT/RVT 与 560+120 细分表 |

### Layer 3 — 去中心化渲染特性层（8 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/render-geometry.md`](modules/render-geometry.md) | 双遍无误剔除 Reverse-Z Hi-Z、8 叉 64-lane 融合 BVH、硬件三分箱 Mesh Shader + 24.8 定点软光栅、双路径 Nanite 曲面细分与 64 桶 SGGX 体素 3D DDA |
| [`modules/render-material.md`](modules/render-material.md) | `RvtBakeStage` 俯视烘焙、8×8 Morton Z 序 7 分箱、解析重心微分 + 2 次迭代位移重心逆解、16 寄存器 SSA 材质 VM 与 16 B/px Slim GBuffer |
| [`modules/render-shadow.md`](modules/render-shadow.md) | 互斥双后端主阴影：硬件 `RayQuery` 圆盘抖动阴影（可省去 80 MiB VSM 主资源及额外页账本）与 15 阶段 5 级联双切片滚动 VSM + 溢出自愈 + SMRT 接触硬化软阴影 |
| [`modules/render-lighting.md`](modules/render-lighting.md) | Hillaire 物理大气 LUT、半分辨率 HZB GTAO、两级 Froxel 光源网格、MegaLights 随机多光源、24 级联空间哈希 `WorldCache`、波前方向缓存与 `Gi12` 屏幕探针二次弹射 |
| [`modules/render-denoise.md`](modules/render-denoise.md) | 半影方差扩张太阳阴影时间滤波、植被透射特化漫反射 3×3 À-Trous 滤波、以及镜面虚像点（Virtual-Point）视差重投影反射时间滤波 |
| [`modules/render-effects.md`](modules/render-effects.md) | 屏幕空间优先、硬件补查的混合反射与可选 ReSTIR、原地 Snell + Beer-Lambert 电介质折射透射、吉卜力 7 塔花椰菜积云天穹、无状态发光粒子与 65K Niagara GPU 粒子/刀光 |
| [`modules/render-post.md`](modules/render-post.md) | 重构引导、自动曝光、Bloom、TAA、色调映射、调试视图与最终 `HudComposite` 合成 |
| [`modules/render-ngx.md`](modules/render-ngx.md) | NVIDIA NGX C++17 原生 FFI 桥接器（DLAA / DLSS-SR / DLSS-RR Preset E），支持启动前 Vulkan 扩展注入与无 SDK 环境无缝回退原生 TAA |

### Layer 4 — 纯 CPU 仿真、运行时组装与工具链层（6 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/engine-sim.md`](modules/engine-sim.md) | 纯 CPU 零 GPU 完整仿真与提取运行时：`SimRuntime`（物理/Mover/UAF/流送/提取）、`ExtractionCache`/`RenderWorld`、`SceneHost`/`SceneBuilder`/`CpuSceneContext`、`WorldSystemGraph`、`WorldExtractor` 与 `HiGenRuntime` |
| [`modules/engine-baker.md`](modules/engine-baker.md) | 纯 CPU 零 GPU 依赖离线资产烘焙库（并行 `.ndag` v13 虚拟几何与 `.vtex` v5 BC5/BC7 虚拟纹理预编译） |
| [`modules/engine-harness.md`](modules/engine-harness.md) | 无头基准遥测表、`.ndag` 流式像素误差审计、交互式甘特 `systems.html` 生成器与 22 Mbps OpenH264 MP4 录制器（零 UI/UAF/Assets/RenderCore 依赖）。固定路线画质判定与队列检查 |
| [`modules/engine-runtime.md`](modules/engine-runtime.md) | 组合式四线程 GPU 总装根（`SimRuntime` + `RenderThread` + `StudioState`）、全生命周期 `EnginePlugin`（`build_render` + `build`）、依赖边界与文档一致性测试 |
| [`modules/engine-ui.md`](modules/engine-ui.md) | 默认视口与控制台，按命令打开资产、分区、控制、环境、GPU 和时间线面板。GPUI 0.3 异步开窗、独立资产预览和有序停机 |
| [`modules/engine-gpu-tests.md`](modules/engine-gpu-tests.md) | 开发依赖隔离的真机回归，覆盖光学、几何、流送、HUD、内存和可选 NGX。真实日照阴影的关闭及恢复对照 |

### Layer 5 — 场景包与宿主应用层（3 Crates）
| 模块手册 | 核心职责与关键算法摘要 |
| :--- | :--- |
| [`modules/scene-afterlight.md`](modules/scene-afterlight.md) | 赛博朋克海滨都市（店招灯带投影、320 辆 Zero-Flatten `NaniteAssembly` IDM 无死锁车流 + 260 名社会力避障 UAF 行人）与 12 秒四幕 Niagara 武术对决舞台 |
| [`modules/scene-meadow.md`](modules/scene-meadow.md) | 吉卜力风格 18 秒夏秋冬三季流转、外包球面法线传递三级落叶、草丛风浪踩踏恢复与 `3.125 cm/texel` RVT + Nanite 曲面细分 3D 雪地足迹 |
| [`modules/citadel-studio.md`](modules/citadel-studio.md) | 唯一下游可执行程序与 10 模式 CLI 入口（交互 Studio、离线烘焙、`.wcell` 打包、零回读基准、系统图导出、收敛静帧、闪烁审计与离线录屏） |
