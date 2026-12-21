# 05. New Rust Engine 全 26 个 Crate 逐模块对标审视与改进路线图

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01](01-core-world-streaming-crowd.md) · [02](02-physics-mover-uaf.md) · [03](03-geometry-material-shadow-rhi.md) · [04](04-lighting-lumen-lumenpt-megalights-post.md) · [06 巫师4可行性](06-witcher4-demo-feasibility-and-scene-plan.md)

本文基于 **New Rust Engine（`NRE`）** 当前真实工作区源码（[Cargo.toml](../../Cargo.toml) 与 [NRE 26 模块总索引](../modules.md) 全部 **26 个 Crate / Layer 0–5**、162 个共享 `shaders/*.slang` 源码与 8 包去中心化编译的 **143 个 SPIR-V 1.6 目标**，已同步至 `c9d8a3c` / `7e081b1` / `68121c3` / `9bbc7a1` 模块化重构与里程碑落地后的真实代码库），逐模块直接对标本专题 [29 份 UE 5.10 / 6.0 逐模块源码手册](modules.md) 及前四篇架构审计基线（`[UE5.10]` 与 `[UE6]`），给出 **已落地里程碑与现状优势、与 UE6 的精准差距、精确到目标文件/数据结构/公式/接口的改造方案** 以及 **P0 / P1 / P2 优先级评级与分阶段演进路线图**。

> **审计方法论与实机核验基线（NVIDIA RTX 5070 · 1280×720 · `--validate-resources`）**：
> 1. 所有“已落地”项均已对照 26 份重构后的 [NRE 逐模块技术手册](../modules.md) 与真机实测结果严格核验：**`scene-afterlight` 92.2 FPS / 10.84 ms（Sync2 `386 -> 195`，-49.5%，`faults: 0`）**、**`scene-kovir` 126.5 FPS / 7.90 ms（Sync2 `345 -> 181`，-47.5%，`faults: 0`）**，RDG 双管线瞬态堆别名节省 **`42.09 MiB`** VRAM，全工作区 6 条静态依赖红线由 `cargo test -p engine-runtime --test module_boundaries` 在 CI 中硬性守卫；
> 2. 评分标尺采用 **10 分制工程成熟度**（以 UE 5.10 / 6.0 生产级能力为 `10.0` 满分，综合考量**算法完备度、硬件跨厂商通用性、大规模可扩展性与画质/物理上限**）；
> 3. 优先级定义：**`P0` 核心短板**（阻塞微几何置换、自然水云氛围、布料物理或百人/千人人群逼真度）、**`P1` 显著提质提效**（大幅拉升画面逼真度、GPU 吞吐或开发迭代效率）、**`P2` 前瞻演进**（对齐 UE 6.0 次世代硬件与极高预算特性）；已完成阶段明确标注为 **`已完成`** 或 **`P0/P1 已落地`**。

---

## 0. 全 26 个 Crate 综合对标与优先级汇总矩阵表

| 层级 | Crate（NRE 手册） | 成熟度 | 核心 UE 5.10 / 6.0 对标手册 | 现状核心优势与已落地里程碑（源码核实） | 剩余首要改进项 | 当前评级 |
| :--- | :--- | :---: | :--- | :--- | :--- | :---: |
| **L0** | [`engine-core`](../modules/engine-core.md) | 8.1 | [`Core`](./modules/core-concurrency-memory.md) / [`AutoRTFM`](./modules/autortfm.md) / [`CoreUObject`](./modules/coreuobject-reflection.md) | 64-bit 代次句柄、FNV-1a & `const fn splitmix64`、88 槽开放 `TagRegistry`、64 KiB `WorldMemoryArena`、60 Hz 双精度 `EngineClock`、`SystemGraph<T>`、零耦合 `motion` 契约 | 统一 `WorldTilePos`（Tile + FP32 Offset）GPU/物理共享 LWC 原语、线程局部 `FrameBumpArena` | **P1** |
| **L0** | [`engine-jobs`](../modules/engine-jobs.md) | 7.8 | [`Core` 并发与 IO](./modules/core-concurrency-memory.md) | 隔离双 `WorkerPool`、零分配稀疏遍历、`AtomicU8` Wait-Free `TripleBuffer`、256 槽老化防饥饿 + 16 槽句柄缓存 `IoPool` | 无锁顺序管道 `TaskPipe`（对标 `UE::Tasks::FPipe`）、分级优先级窃取、DirectStorage / `io_uring` 异步块读 | **P1** |
| **L0** | [`engine-telemetry`](../modules/engine-telemetry.md) | 8.7 | [`Core` 追踪](./modules/core-concurrency-memory.md) / [`RenderCore`](./modules/rendercore-rdg.md) | 默认零依赖、14 类 `MemoryClass` 无溢出 `u128` 双仪表滞回、**✅ 已落地 `FrameTimelineHistory`（120 帧 `P99` + `>2x avg` 卡顿检测 + RDG/Sync2 指标）**、8 档 `DebugViewMode` 与 13 类开放 `UiCommand` | 实时 CPU/GPU 火焰图流、分堆 RDG 瞬态热图与 PSO 缓存命中遥测节、多帧回归基线比对契约 | **P2** |
| **L0** | [`engine-shader-build`](../modules/engine-shader-build.md) | 7.8 | [`RHI`](./modules/rhi-core.md) / [`RDG`](./modules/rendercore-rdg.md) / [`MegaLights`](./modules/megalights.md) | 零第三方依赖、8 包去中心化并行编译 **143 个 SPIR-V 1.6 目标**、`engine_layout.slang` 单一真源、传递 `#include`/`import` DFS 监听、`PerPrimitiveEXT` 字节码注入 | SPIR-V `SpecializationConstant` 元数据反射与排列缩减、跨构建内容哈希 `.shader-cache/`、PushConstant 反射校验 | **P1** |
| **L1** | [`engine-assets`](../modules/engine-assets.md) | 7.8 | [`Nanite`](./modules/nanite.md) / [`Substrate`](./modules/substrate.md) / [`VT`](./modules/virtual-texturing.md) | `.ndag` v12（QEM+5D Schur 消元+16 射线 SGGX 体素+BVH8+`FixupChunk`）、`.vtex` v5（BC5/BC7 Mode 6+Alpha 校准）、12 骨风动与 `NaniteAssemblyAsset`、16 寄存器 `SurfaceProgram` | `.ndag` v13 位移法线锥与 16 骨紧致簇边界、Substrate 多层 `SlabGraph`（MFP/Fuzz/DualLobe）、异步热重载与 `HairGroom`/`Cloth` 资产 | **P0** |
| **L1** | [`engine-procgen`](../modules/engine-procgen.md) | 8.5 | [`PCG`](./modules/pcg.md) / [`FastGeo`](./modules/fastgeo-streaming.md) / [`Nanite`](./modules/nanite.md) | 3D 针叶树 `GeneratedFoliageAssembly`（5×–12× 压缩）+ Voronoi 岩体 + 共享 `pbr.rs`、**✅ P0–P1 核心已落地**：$O(1)$ 跨层泊松排斥 + 连续 `steepness_falloff` + 多尺度 `HiGenScheduler`（直出 `0x2000_0000+` `FastGeo` 标签） | 接入运行时场景包（如 `scene-kovir` 林下地被）、GPU Compute PCG 散点与可视化图节点编排 | **P2（P0–P1 已落地）** |
| **L1** | [`engine-world`](../modules/engine-world.md) | 9.5 | [`WorldPartition`](./modules/world-partition-hlod.md) / [`FastGeo`](./modules/fastgeo-streaming.md) / [`MassEntity`](./modules/mass-entity-lod.md) / [`StateStream`](./modules/statestream.md) | **✅ P0–P2 + UE 5.10 全面对齐落地**：64 KiB 空间 SoA + 32 KiB 幂次分页 ECS、**UE 三态驻留（`Unloaded/Loaded/Activated`）+ 统一 128 m 网格 + 4 m/10° 量化哈希早退 + $r_d \cdot r_\theta$ 优先级 + $O(1)$ 零 I/O 激活切换**、模拟激活彻底解耦归属物理/动画/移动各自模块、**`FastGeoStaticCluster` + `Auto` FP32/FP64 压缩 + `FastGeoCellTransformer`**、HLOD 128 m 远景无死区简化与全场景双向 5 帧 GPU 预热闭环、250 桶 `LodBucketScheduler`、`WorldPersistenceStore`、`LHGrid`、`DataLayerManager` 与 CoW `StateStream` | 结合超大开放世界接入流式地形瓦片与离线大世界烘焙管线 | **已完成 P0–P2** |
| **L1** | [`engine-physics`](../modules/engine-physics.md) | 6.8 | [`Chaos`](./modules/chaos-physics.md) / [`ChaosCloth/Flesh`](./modules/chaos-cloth-flesh.md) / [`PhysicsControl`](./modules/controlrig-mldeformer-physicscontrol.md) | 静/动分离双 `Qbvh`（64 编辑懒平衡）、100% 过滤对等、128 m/256 m 迟滞 LWC 浮动原点、1 帧异步 `PhysicsThread`、8/5 m/s 迟滞 CCD、拆分 `contacts.rs`/`joints.rs` | `ChaosCloth` XPBD 织物+气动子解算器、`PhysicsControlDrive`（$\omega_n, \zeta$）主动布娃娃 PD、`Partial Island Sleep` 与 `CharacterGroundLink` | **P0** |
| **L1** | [`engine-mover`](../modules/engine-mover.md) | 7.8 | [`Mover 2.0`](./modules/mover.md) / [`Chaos`](./modules/chaos-physics.md) | 60 Hz 确定性可回滚 `MoverSyncState`、开放 32-bit FNV-1a `ModeId`、`LayeredMove`、边沿锁存与零步根位移守恒、6 步二分厚度 Vault/Mantle 与防穿隧 Sweep-and-Slide | `LayeredMove::priority` + 完整 4 种 `EMoveMixMode`、双墙折缝投影 + 残余时间片 $\Delta t_{\text{rem}}$ 循环、可选 `ChaosMover` 物理线程内联回滚 | **P1** |
| **L1** | [`engine-uaf`](../modules/engine-uaf.md) | 8.5 | [`UAF`](./modules/uaf-runtime.md) / [`PoseSearch`](./modules/pose-search.md) / [`Chooser/Warping`](./modules/chooser-statetree-warping.md) / [`ControlRig/MLDeformer`](./modules/controlrig-mldeformer-physicscontrol.md) | 深度模块化且零 `too_many_arguments`；128-bit `AbstractSkeleton` + 5 种平移重定向 + `MeshSpace` 混合、三缓冲 `UafModule`、PCA KD-Tree/VP-Tree `PoseSearch`、读写分离 `EvaluationVm`、StateTree/Chooser、`FullBodyRig` 全身 IK 与 `JointPlan`/`PoseCadence` | 精确五次多项式惯性化 + 阻尼外推 `DeadBlending`、多窗口/动目标 `AlignWarp`、资产化 `RigStack`（四足/武器/LookAt）与 Phase C GPU `MLDeformer` | **P1** |
| **L2** | [`engine-rhi`](../modules/engine-rhi.md) | 8.6 | [`RHI Core`](./modules/rhi-core.md) / [`VulkanRHI`](./modules/vulkan-rhi.md) | 零 `ash`/WSI、8 类透明 64-bit 句柄、**✅ P0 已落地**：4 级全序 `RayTracingTier` 解耦、`RayTracingCapabilities`（RT Pipeline/SER/OMM）、4 B 小端 `SpecializationValue`、`draw_indexed_indirect_count` 与 `ExternalDispatch` | `VK_EXT_shader_object` / Bindless Heap 跨后端抽象、RT Pipeline SBT / `DispatchRaysIndirect` 命令契约与 VRS 附件描述 | **P1（P0 已落地）** |
| **L2** | [`engine-rhi-vulkan`](../modules/engine-rhi-vulkan.md) | 8.7 | [`VulkanRHI`](./modules/vulkan-rhi.md) / [`RHI Core`](./modules/rhi-core.md) / [`LumenPT`](./modules/lumen-pt.md) | 38 文件高内聚拆分（`mega/`、`rhi_thread/`、`commands/`、`convert/barriers.rs`）、**✅ P0/P1 已落地**：跨厂商 `KhrBlas`/`RayTopLevel` 彻底解耦 NV CLAS、Sync2 全局屏障折叠（**-47.5% ~ -49.5%**）、精确 EXT/NV SER 探测、4 条时间线（含独立 `fork_timeline`）、`ResourceValidation`（`faults: 0`） | `VK_EXT_descriptor_buffer`/`heap`（256 B Push）、`VK_EXT_shader_object` + LRU PSO 驱逐、完整 RT Pipeline SBT + SER 派发、独立 Interrupt 线程 | **P1（P0 已落地）** |
| **L2** | [`engine-render-core`](../modules/engine-render-core.md) | 9.0 | [`RenderCore/RDG`](./modules/rendercore-rdg.md) / [`GPUScene/Culling`](./modules/gpuscene-sceneculling.md) / [`VT`](./modules/virtual-texturing.md) | 高内聚拆分（`ray_scene/`、`virtual_texture/`、`rdg/lower/`、`gpu_scene/`）、**✅ P0/P1 已落地**：`SpatialHashSceneIndex` 8×8×8 空间哈希多视图粗剔除、RDG 两趟 Fork/Join + 双管线 `TransientInterval` 别名（省 **`42.09 MiB`**）+ `MergeRenderPasses`、`KhrBlasPool` + `FarFieldTlas`（180–220 m）、`RuntimeVirtualTexture`（RVT）框架 | 全主/VSM 视图 GPU-driven 实例粗剔除接管、RVT GPU 计算光栅页烘焙 + 实时 BC 压缩反馈、更多 Pass 卸载至 `AsyncCompute` | **P1（P0 已落地）** |
| **L3** | [`render-geometry`](../modules/render-geometry.md) | 8.2 | [`Nanite`](./modules/nanite.md) / [`SceneCulling`](./modules/gpuscene-sceneculling.md) | 零 Vulkan/`ash`、20 SPIR-V、两趟 Reverse-Z Hi-Z、32-lane 莫顿波前裁剪、8-Way BVH 双层融合遍历、HW Mesh Shader + 24.8 定点 SW 软光栅 + 64 桶 SGGX 体素砖 DDA、`vis64_buf` 与非展平 `AssemblyPart` | GPU 自适应细分与置换（`TessellationTable` + `cluster_split` 6 级递归 + Nießner-Loop 位移锥 + `cluster_dice_rast`）、16 骨紧致蒙皮簇边界与自适应 BFS | **P0** |
| **L3** | [`render-material`](../modules/render-material.md) | 7.2 | [`Substrate`](./modules/substrate.md) / [`VT`](./modules/virtual-texturing.md) | 零 Vulkan/`ash`、11 SPIR-V、$8\times 8$ 莫顿 7 桶 Per-Pixel Binning（`0.5 B/px` + 2D 折叠派发）、解析重心与屏幕偏导、16 指令 SSA 字节码 VM、6 层三平面地形与 SVT 8× 各向异性 | 突破 1024 材质上限（64-bit `surface_buf` 16-bit ID）、Substrate 多闭合能量守恒 + Burley MFP SSS + Sheen LTC Fuzz、8×8 Tile 复杂度分类 | **P1** |
| **L3** | [`render-shadow`](../modules/render-shadow.md) | 7.4 | [`VSM`](./modules/virtual-shadow-maps.md) / [`SceneCulling`](./modules/gpuscene-sceneculling.md) | 20 SPIR-V、互斥双后端：`RayShadows` 零 VSM 分配（省 ~118 MiB）或 5 级 320 虚拟页 VSM Clipmap（256 物理槽免拷贝滚动、64-bit 静态内容签名、6×3 SMRT + 12-tap PCF + 接触阴影） | 扩展物理池（256→1024–4096 页）+ 静态页跨帧持久化 + 局部点/聚光 VSM、Wave-Uniform 单页 PCSS 快路径、剥离 `vsm_state.rs` 对 `engine-rhi-vulkan` 依赖 | **P1** |
| **L3** | [`render-lighting`](../modules/render-lighting.md) | 8.5 | [`Lumen`](./modules/lumen.md) / [`LumenPT`](./modules/lumen-pt.md) / [`MegaLights`](./modules/megalights.md) / [`SkyAtmosphere`](./modules/atmosphere-volumetrics-hair-water.md) | 零生产 Vulkan、66 SPIR-V；UE6 级 `WorldCache`（24 级/退碎片/父继承/3 反弹）、128b+64b Bloom `MegaLights` + 分层 RIS + Hammersley 早退、双模式 GI（`Gi12`+`RadianceCache` / `IrradianceField`）、Hillaire 大气 | 32-bit 位掩码 `ShortRangeAO/GI`、ScreenProbe 结构化重要性细分、6 级 `RadianceCache` 雅可比 + `TranslucencyGIVolume`、MegaLights 4-Rooks/三级级联/SSS 反向射线，Phase C `[UE6]` `LumenPT` | **P1** |
| **L3** | [`render-denoise`](../modules/render-denoise.md) | 7.3 | [`Lumen`](./modules/lumen.md) / [`MegaLights`](./modules/megalights.md) | 零 Vulkan、3 SPIR-V、三点热切换分信号滤波；**已具备反射 3×3 粗糙度波瓣预重构 + 虚像视差重投影 `mirrorHistory` + 3D 终点验证**、4 邻域方差阴影滤波与 RR 互斥直通 | 漫反射单步 `stride=2` 升级为多趟方差引导 À-trous（`1/2/4` 含残差早退）、阴影双线性/HitT 自适应重投影与 DPV FP16 双像素向量化 | **P1** |
| **L3** | [`render-effects`](../modules/render-effects.md) | 6.5 | [`大气/体积/毛发/水体`](./modules/atmosphere-volumetrics-hair-water.md) / [`Lumen`](./modules/lumen.md) | 零 Vulkan、14 SPIR-V、`160×90×64` Froxel 体积雾（RT/VSM 神光+LightGrid）、SSR+RT+截断 GGX 锥 ReSTIR 反射、精确 Snell/Fresnel/TIR 透射、$13^3$ PCG 顺序无关粒子 | 3D 双 HG + 多散射 `VolumetricCloud`（含云影图）、Halton 时域重投影体积雾、物理 `SingleLayerWater`（深度吸收/折射/焦散），Phase C `HairStrands` Marschner 与状态化粒子 | **P0** |
| **L3** | [`render-post`](../modules/render-post.md) | 7.6 | [`TSR / 曝光 / ACES 2.0`](./modules/postprocess-tsr-aces2.md) | 零 Vulkan/`render-ngx`、8 SPIR-V；GCS 3×3 相位高斯 + 5-tap Catmull-Rom + `fp16` 对比度记忆 TAA、64-bin 24-EV 自动曝光、6 级 Karis/Dual-Kawase Bloom、Post-TAA CAS + `ReconstructionGuides` | 原生跨厂商 `TSR` 子集（50%–75% 超分 + 速度膨胀 + 历史复活 + 薄几何检测）、32 层双边局部曝光、`32³` 3D LUT **ACES 2.0**（Hellwig2022 + Michaelis-Menten）与真 HDR10/scRGB 输出 | **P1** |
| **L3** | [`render-ngx`](../modules/render-ngx.md) | 8.5 | [`TSR/重建`](./modules/postprocess-tsr-aces2.md) / [`RHI`](./modules/rhi-core.md) | 默认零 SDK/`ash`、可选 `sdk` + `#[cfg(has_ngx)]` C++17 C-ABI、32 相位 Halton、DLAA/DLSS-SR/DLSS-RR（Preset E）与三级零黑屏原生回退 | Linux Vulkan NGX、动态分辨率缩放（DRS）闭环 `RenderSubrectDimensions`，以及同级零耦合 `render-fsr` / `render-xess` 插件 | **P2** |
| **L4** | [`engine-runtime`](../modules/engine-runtime.md) | 8.2 | [`MassCrowd/ZoneGraph`](./modules/mass-crowd-zonegraph.md) / [`StateStream`](./modules/statestream.md) / [`UAF`](./modules/uaf-runtime.md) | 精简移除遗留 `RotationMotor`/`RespawnPolicy`；5 线程 + 双隔离工作池、25 节点 `WorldSystemGraph` + `WaveCost`、250 桶 MassLOD 四级 `AgentSets`、屏幕高度滞回降频 + `RigConsumers` + `PosePublication` 休眠复用、6 条 CI 边界守卫 | `MassCrowd` CPA 预测避让 + `ZoneGraph` 贝塞尔车道 + `SmartObjects`、开发期 Shader/资产热重载闭环与布料/音频事件接线 | **P0** |
| **L4** | [`engine-ui`](../modules/engine-ui.md) | 8.4 | [`Core`](./modules/core-concurrency-memory.md) / [`RDG`](./modules/rendercore-rdg.md) | `gpui =0.2.2` 主线程零阻塞、CI 仅允许依赖 `engine-telemetry`、Win32 `WS_POPUP` 无抢焦视口、**✅ P1 已落地**：5 大内置面板（Chunks / Controls / Look-Dev / GPU 12 帧按需 / 120 帧 Timeline 波形+RDG/Sync2）+ 开放 `StudioPanel` | 3D 视口实体变换 Gizmo 与拾取编辑、Linux（Wayland/X11）与 macOS（AppKit Metal）原生视口嵌入 | **P2（P1 已落地）** |
| **L5** | [`scene-afterlight`](../modules/scene-afterlight.md) | 8.1 | [`WorldPartition`](./modules/world-partition-hlod.md) / [`MassCrowd`](./modules/mass-crowd-zonegraph.md) / [`MegaLights`](./modules/megalights.md) | 17 GLB / 84 模型 / 4.75M 唯一三角 / 175,481 实例（14.43 亿源三角）/ 13,992 局部灯 / 2,390 分区 / 3 级 HLOD / 48× 7 部件 Pico NPC；**实测 92.2 FPS / 10.84 ms，Sync2 -49.5%，`faults: 0`** | 接入 `CrowdSteering` + `ZoneGraph` 支撑 `--npcs 300` 城市高峰压测，持续作为硬表面与万灯黄金回归基线 | **P2** |
| **L5** | [`scene-kovir`](../modules/scene-kovir.md) | 8.0 | [`Nanite`](./modules/nanite.md) / [`PCG`](./modules/pcg.md) / [`大气/水体`](./modules/atmosphere-volumetrics-hair-water.md) / [`UAF`](./modules/uaf-runtime.md) | **✅ 新增第 26 个 Crate**（*Valdrest Fjord* Blender 5.3.1 演示场景）：11 GLB / 76 模型 / 2,210 实例 / 1,393 株 12 骨风动+SGGX 体素植被 / 4 层三平面山地与 18–36 m 积雪 / 65 名双骨架 UAF 角色（26 骨 `KelpieRider` + 64 名 13 骨村民）；**实测 126.5 FPS / 7.90 ms，Sync2 -47.5%，`faults: 0`** | 接入 GPU 置换雪地/岩崖、RVT 地表混合、`HiGenScheduler` 林下地被、3D 体积云 + `SingleLayerWater` 峡湾、英雄披风布料/毛发与 300+ 有机集市人群 | **P1** |
| **L5** | [`citadel-studio`](../modules/citadel-studio.md) | 8.6 | [`RDG`](./modules/rendercore-rdg.md) / [`TSR`](./modules/postprocess-tsr-aces2.md) / [`VulkanRHI`](./modules/vulkan-rhi.md) | 唯一组合根，拆分 `benchmark/{stats,report}.rs` 与 `cli/tests.rs`；10 种 CLI 模式（Studio / 零回读 P95 基准 / 恒定内存三帧闪烁审计 / 原生 OpenH264+MP4 / `systems.html` / 跨场景并行 `.ndag`/`.vtex` 烘焙 / `--validate-resources`） | `--compare-baseline` 感知图像回归门禁（FLIP / SSIM）、`--watch-shaders` 热重载监听与多光追/超分后端对比矩阵 | **P2** |

---

## 1. Layer 0 · 基础、并发、遥测与着色器构建层（4 个 Crate）

### 1.1 `engine-core`

- **本引擎手册**：[`../modules/engine-core.md`](../modules/engine-core.md)
- **UE 5.10 / 6.0 对标手册**：[`Core` 并发与内存](./modules/core-concurrency-memory.md) · [`AutoRTFM`](./modules/autortfm.md) · [`CoreUObject` 反射](./modules/coreuobject-reflection.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-core/src/](../../crates/engine-core/src/)（`lib.rs`、`handles.rs`、`tags.rs`、`arena.rs`、`time.rs`、`system_graph.rs`、`motion.rs`、`motion/program.rs`、`trace.rs`、`trace/export.rs`）。
- **已达成里程碑**：
  1. **稳定句柄与确定性哈希**：64-bit 代次句柄 `EntityId { index: u32, generation: u32 }`、零开销 `AssetHandle<T>`、48 B `Transform`，以及全局统一的 `const fn fnv1a_64` 与重构沉淀至根模块的 `const fn splitmix64`（供 `engine-world`、`engine-procgen`、`engine-assets` 复用，消除重复散列实现）；
  2. **128-bit 开放语义标签**：`EntityTags(u128)` 配合全局线程安全 `TagRegistry`，保留低 40 位引擎高频标志并开放高 88 位动态注册；
  3. **64 KiB 块池与 60 Hz 防漂移时基**：`WorldMemoryArena` 提供 64 B 缓存行对齐的连续块池与 `BlockHeader.version` 增量版本号；`EngineClock` 以 `f64` 小数步长累积器驱动严格 60 Hz `StepPlan` 与显示插值系数 `alpha`，统一暂停/单步/离线/切镜 `history_epoch`；
  4. **通用 DAG 编译器与领域倒置**：`SystemGraph<T>` 自动推导 RAW/WAR/WAW 冒险边并提取最小环诊断；`motion.rs` / `motion/program.rs` 承载双精度 `DVec3` 下的 `TraversalMotion` 与 `MotionProgram` 契约，使 `engine-mover` 与 `engine-uaf` 零互相依赖；`trace/export.rs` 提供线程弱引用有界 Chrome Trace 流式导出。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §1.2、§1.4 与 [`core-concurrency-memory.md`](./modules/core-concurrency-memory.md)）
1. **缺少标准化 GPU 大世界分块坐标原语（`FLargeWorldRenderPosition`）**：`engine-core` 当前仅有局部 `f32` `Transform` 与各模块各自使用的 `glam::DVec3`，缺乏统一的 `Tile + Offset` 拆解类型与精度界契约。在 UE 5.10 中，`FLargeWorldRenderPosition` 将 `FP64` 世界坐标统一拆分为整数块坐标 $\mathbf{T} \in \mathbb{Z}^3$（$S_{\text{tile}} = 2^{21}\text{ cm} \approx 20.97\text{ km}$）与严格落在 $[-S_{\text{tile}}/2, +S_{\text{tile}}/2)$ 内的 `FP32` 局部偏移，避免 `engine-physics`（128 m 量化）、`engine-render-core`（1024 m 量化）、`world_cache.slang`（4 m 格）与 `engine-world`（48/128 m 块）各自维护独立重基准公式。
2. **缺少通用每帧/每线程线性临时内存分配器（对标 `FMallocBinned3` + `FMemStack`）**：`WorldMemoryArena` 专服务固定 64 KiB 空间块，缺少类似 UE `FMemStack` 的零锁帧内 bump-allocator 供物理/动画/渲染提取热路径共享。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-core/src/lwc.rs`、`crates/engine-core/src/frame_arena.rs`，扩展 `crates/engine-core/src/lib.rs`。
- **LWC 统一坐标桥接（`WorldTilePos`）**：定义 `#[repr(C)] pub struct WorldTilePos { pub tile: [i32; 3], pub offset: [f32; 3] }`，取引擎米制块宽 $S = 2^{12}\text{ m} = 4096\text{ m}$，令相对坐标计算始终满足亚毫米级 ULP 精度：

$$\mathbf{T} = \left\lfloor \frac{\mathbf{p}_{64}}{S} + \frac{1}{2} \right\rfloor, \qquad \mathbf{o}_{32} = \operatorname{f32}\!\left(\mathbf{p}_{64} - \mathbf{T}\cdot S\right) \in \left[-\frac{S}{2}, +\frac{S}{2}\right)$$

$$\Delta \mathbf{p}_{32}(\mathbf{p}_A, \mathbf{p}_B) = \operatorname{f32}\!\left((\mathbf{T}_A - \mathbf{T}_B)\cdot S\right) + (\mathbf{o}_A - \mathbf{o}_B)$$

在 $|\mathbf{o}| \le 2048\text{ m}$ 时，`FP32` 23-bit 尾数保证最坏精度优于 $2048 \times 2^{-23} \approx 0.24\text{ mm}$，可供 `engine-world`、`engine-physics`、`engine-render-core` 与 `engine_layout.slang` 共享同一数学不变量。
- **帧内分块线性分配器（`FrameBumpArena`）**：基于 64 KiB 页链提供线程局部 `alloc_slice<T: Copy>` 与帧末 $O(1)$ `reset()`，消除 ECS 命令收集、快照提取与光追实例表拼装的稳态堆分配。

#### 优先级评级
- **`P1`（显著提质提效）**：`engine-core` 当前结构极其稳固，引入统一 LWC 原语与帧临时 Arena 可为数公里级开放世界消除跨模块坐标重基准维护债。

---

### 1.2 `engine-jobs`

- **本引擎手册**：[`../modules/engine-jobs.md`](../modules/engine-jobs.md)
- **UE 5.10 / 6.0 对标手册**：[`Core` 并发与 IO](./modules/core-concurrency-memory.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-jobs/src/](../../crates/engine-jobs/src/)（`pool.rs`、`triple_buffer.rs`、`io.rs`、`io/worker.rs`、`io/tests.rs`）。
- **已达成里程碑**：
  1. 隔离双 `WorkerPool`（`engine-game-worker` 与 `engine-render-worker`）封装命名 `rayon::ThreadPool`，提供稳定 `TaskContext::worker_index` 及零分配二分稀疏遍历 `for_each_selected_mut`；
  2. 单字节 `AtomicU8 (AcqRel)` 无锁三槽 `TripleBuffer` 服务 GT→UI 快照发布；
  3. 带多业务配额车道（`IoLane`）、`score = priority + age * 1024`（至多 64 轮老化防饿死）、256 槽有界背压、单次原子结算 `Permit`、`Drop` 自动取消及每线程 16 槽代次感知文件句柄缓存的异步 `IoPool`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §1.1 与 [`core-concurrency-memory.md`](./modules/core-concurrency-memory.md)）
1. **缺少基于任务图的异步延续与无锁串行管道（`UE::Tasks::FTask` / `FPipe`）**：当前 `WorkerPool` 仅支持帧内同步屏障式并行（fork-join `parallel_for`），尚不支持跨阶段异步任务依赖链或单原子指针链式串行管道（`FPipe` 无需粗粒度 `Mutex` 即可序列化后台 `FastGeo` / 资产流送提交）。
2. **缺少优先级感知与核心亲和调度（对标 `LowLevelTasks` + `FWaitingQueue`）**：`rayon` 尚未区分 `Critical`（帧关键路径录制）与 `Background`（离线烘焙/流送解码），无法彻底防止后台解码突发抢占关键帧渲染录制。
3. **磁盘 IO 仍基于同步阻塞 `File::seek + read_exact` 线程池**：`io/worker.rs` 在 NVMe SSD 高并发小块 `.ndag`/`.vtex`（64–128 KiB）流送时系统调用与上下文切换开销高于 Windows Overlapped IO / DirectStorage 或 Linux `io_uring` 批量异步提交。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-jobs/src/pipe.rs`、`crates/engine-jobs/src/async_task.rs`，升级 `crates/engine-jobs/src/io/worker.rs`。
- **轻量无锁 `TaskPipe`（对标 `UE::Tasks::FPipe`）**：维护 `last_tail: AtomicPtr<PipeNode>`，提交时原子 `swap` 获取前驱 `prev`；若前驱已完成则立即推入 `WorkerPool`，否则挂载至前驱 `next` 由前驱完成时链式唤醒，专用于无锁序列化 `FastGeo` 与后台资产注册。
- **分级优先级入口与异步块读后端**：为 `WorkerPool` 增设 `Priority::{Critical, Normal, Background}` 队列；在 `io/worker.rs` 抽象 `BlockReader` trait，Windows 优先接入 `ReadFileEx` / IOCP（及可选 DirectStorage），Linux 支持 `io_uring`，保留现有 16 槽句柄缓存作为可移植回退。

#### 优先级评级
- **`P1`（显著提质提效）**：直接决定高速穿梭流送与千级 NPC 场景下的 P99 帧时间稳定性。

---

### 1.3 `engine-telemetry`

- **本引擎手册**：[`../modules/engine-telemetry.md`](../modules/engine-telemetry.md)
- **UE 5.10 / 6.0 对标手册**：[`Core` 追踪与内存](./modules/core-concurrency-memory.md) · [`RenderCore` / RDG](./modules/rendercore-rdg.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-telemetry/src/](../../crates/engine-telemetry/src/)（`lib.rs`、`gpu.rs`、`memory.rs`、`bridge.rs`）。
- **已达成里程碑**：
  1. 双形态构建：默认零依赖提供队列无关 `GpuFrame`（13 类 Pass、`Isolated`/`Overlap` 双模式）与 14 类 `MemoryClass` 无溢出 `u128` 交叉乘法双仪表滞回状态机（`90%/85%` `High`、`97%/92%` `Critical`）；
  2. **`✅ 已落地 120 帧滚动时间线与卡顿检测器`**：`bridge.rs` 新增 `FrameTimelineHistory`（固定容量 120 帧 GT/RT/RHI/GPU/Physics/Total 采样、`f32::total_cmp` 精确 `P99` 分位数、含 $4.0\text{ ms}$ 基线下限与 $20.0\text{ ms}$ 绝对门槛的 $> 2\times\text{avg}$ 卡顿检测器），以及 RDG 瞬态显存别名复用率 $\eta_{\text{saved}}$ 与 Sync2 屏障折叠统计；
  3. **开放类型擦除 UI 桥接**：`UiBridge`（双无界 MPSC + `TripleBuffer`）、8 档 `DebugViewMode`、13 类内置开放 `UiCommand` 与 `TelemetrySections`（`HashMap<TypeId, Arc<dyn Any + Send + Sync>>`），把 `engine-ui` 与底层运行时彻底隔离。

#### 对标 UE 5.10 / 6.0 的具体差距
1. **缺少实时跨线程火焰图流与细粒度 RDG 瞬态堆热图节**：当前 `FrameTimelineHistory` 已给出分阶段柱状波形与卡顿告警，但离线火焰图仍依赖 `engine-core::trace::Trace` 事后导出 Chrome JSON；尚未通过 `TelemetrySections` 暴露按物理堆细分的 RDG 瞬态别名热图与 `PipelinePool` 缓存命中/冷编译耗时遥测节。
2. **缺少标准化的多帧性能回归基线比对契约**：便于 CI 门禁与 Studio 面板直接消费历史金标准指标差值。

#### 具体改进方案
- **目标文件**：扩展 `crates/engine-telemetry/src/gpu.rs` 与 `crates/engine-telemetry/src/memory.rs`，新增 `RdgHeapHeatmapSection`、`PipelineCompileSection` 与卡顿帧自动挂载的 `HitchSnapshotSection`（包含卡顿当帧 `GpuFrame` + Top-8 CPU Span，挂载于 `TelemetrySections` 不破坏顶层 ABI）。

#### 优先级评级
- **`P2`（前瞻演进）**：核心 120 帧时间轴与卡顿检测契约已落地，其余火焰图/热图扩展随 Phase C 效率工具链演进补齐即可。

---

### 1.4 `engine-shader-build`

- **本引擎手册**：[`../modules/engine-shader-build.md`](../modules/engine-shader-build.md)
- **UE 5.10 / 6.0 对标手册**：[`RHI Core`](./modules/rhi-core.md) · [`RenderCore` / RDG](./modules/rendercore-rdg.md) · [`MegaLights` 特化常量](./modules/megalights.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-shader-build/src/lib.rs](../../crates/engine-shader-build/src/lib.rs)（零第三方依赖，仅作为 8 个渲染包的 `[build-dependencies]`，零运行时链接）。
- **已达成里程碑**：去中心化驱动全工作区 **8 个渲染包 · 143 个 SPIR-V 1.6 目标**（共享 162 个 `shaders/*.slang`）；通过 `#[path]` 直接复用 `layout.rs` 与 `dag_bvh/limits.rs` 生成单一真源 `engine_layout.slang`；DFS 递归追踪 `#include`/`import` 输出精确 `cargo:rerun-if-changed`（Windows 剥离 `\\?\`）；`clamp(NUM_JOBS, 1, 6)` 跨步并发调用 `slangc`；双趟 $O(M)$ SPIR-V 二进制流自动注入 `MeshShadingEXT` 与 `PerPrimitiveEXT`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §3.4 与 [`megalights.md`](./modules/megalights.md)）
1. **缺少特化常量（`SpecializationConstant`）代码生成与排列缩减机制**：虽然下游 `engine-rhi` 与 `engine-rhi-vulkan` 已落地 `SpecializationEntry` / `PackedSpecialization`，但构建期 `engine-shader-build` 尚未提供自动反射/声明辅助将 [render-lighting/build.rs](../../crates/render-lighting/build.rs) 中的 66 个布尔变体目标（如 `USE_RAY_QUERY`、`AUDIT`、`IRRADIANCE`）收敛为少量带 `OpSpecConstant` 的 SPIR-V 模块（对齐 UE 6.0 `SHADER_SPECIALIZATION_BOOL/INT`）。
2. **缺少跨构建目录的内容哈希磁盘缓存（`.shader-cache/`）**：`cargo clean` 或分支切换仍会触发全量 143 个 `slangc` 进程重编。
3. **缺少构建期 SPIR-V PushConstant 字节反射校验**：目前依赖 Rust 端手写 `const _: () = assert!(size_of::<Push>() == ...)`，尚未自动解析编译产出 SPIR-V 的 `OpMemberDecorate Offset` 与 PushConstant 块大小。

#### 具体改进方案
- **目标文件**：`crates/engine-shader-build/src/lib.rs`。
- **内容哈希缓存**：以 `(传递依赖源码 SHA-256 + engine_layout.slang + slangc --version + compile_flags)` 为键缓存 `.spv` 至 `.shader-cache/`，命中直接复制，干净全量构建降至亚秒级。
- **SPIR-V 特化常量与 PushConstant 反射**：为 `ShaderTarget` 增加 `.expect_push_bytes(N)` 与 `OpSpecConstant` ID/类型常量表代码生成，无缝对接已落地的 `engine-rhi::SpecializationEntry`。

#### 优先级评级
- **`P1`（显著提质提效）**：随着细分置换、Substrate、3D 体积云、TSR/ACES 2.0 与 `LumenPT` 落地，着色器目标将超 220+，缓存与特化常量缩减直接决定研发迭代效率与 PSO 内存占用。

---

## 2. Layer 1 · 资产烘焙、程序化内容与世界仿真层（6 个 Crate）

### 2.1 `engine-assets`

- **本引擎手册**：[`../modules/engine-assets.md`](../modules/engine-assets.md)
- **UE 5.10 / 6.0 对标手册**：[`Nanite`](./modules/nanite.md) · [`Substrate`](./modules/substrate.md) · [`Virtual Texturing`](./modules/virtual-texturing.md) · [`CoreUObject`](./modules/coreuobject-reflection.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-assets/src/](../../crates/engine-assets/src/)（`registry.rs`、`types.rs`、`material.rs`、`material_graph.rs`、`appearance.rs`、`coverage.rs`、`assembly.rs`、`foliage.rs`、`sggx.rs`、`dag_bvh/*`、`dag_paging/*`、`bcn/*`、`gltf_loader.rs`、`cache.rs`）。
- **已达成里程碑**：
  1. **`.ndag` v12 统一三角 + SGGX 体素 Cluster DAG 烘焙极其完备**：≤128v/128t Meshlet 切分、QEM + 5 维法线/UV 属性 Schur 消元 + 体积守恒简化、4D $R$-序列 16 光线追踪 SGGX `4×4×4` 微体素砖 + 16 步 Jacobi 分解、30-bit Morton + Kernighan-Lin 均衡分组 + 8-Way SAH BVH、64 KiB 驻留根页 + 128 KiB 流送页 + 水密无环 `FixupChunk` 与 LZ4 独立压缩；
  2. **`.vtex` v5 虚拟纹理烘焙**：Khronos 纯 Rust BC5 / BC7 Mode 6 最小二乘块压缩、奇偶尺寸面积守恒 Mip 链与法线方差保留、解码态 BC7 Alpha Cutout 二分覆盖率校准、`136×136`（128+4 px 边界）独立瓦片档案与同目录原子发布 `cache::publish`；
  3. **开放材质与模块化植被**：4096 槽修订日志 `AssetRegistry`、开放 `ShadingModel(u16)`、16 寄存器 `SurfaceProgram` 字节码、26 方向 `CoverageProxy`、128 B 场景无关 `GpuWorldSurfaceParams`、12 骨风动植被蒙皮与 `NaniteAssemblyAsset`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §1.5、§2 与 [`nanite.md`](./modules/nanite.md) / [`substrate.md`](./modules/substrate.md)）
1. **缺少置换法线锥位移极值与细分烘焙元数据**：`dag_bvh` 尚未为每个 Cluster 烘焙归一化位移方向锥 $(\mathbf{c}, \gamma)$（`cone_center`、`cone_cos`）与保守位移极值 $[d_{\min}, d_{\max}]$，下游无法执行 Nießner & Loop (2021) 紧致位移包围盒裁剪与 GPU 自适应细分置换。
2. **蒙皮骨骼影响与 `GpuSkinVertex` 容量偏窄**：`GpuSkinVertex` 为 8 B（4 骨 u8 + 4×unorm8），而 UE 5.10 Nanite 节点/簇分别支持 `NANITE_MAX_HIERARCHY_BONE_INFLUENCES = 16` 与 `NANITE_MAX_CLUSTER_BONE_INFLUENCES = 16`（5-bit 计数 + 27-bit dword 偏移打包），导致动态英雄角色/坐骑簇级包围盒过于保守。
3. **材质图算子集受限且未支持 Substrate 多层 Slab 组合树**：[material_graph.rs](../../crates/engine-assets/src/material_graph.rs) 当前仅支持 7 种基础算子与 16 寄存器上限，尚缺 `Vertical(Top, Bottom)` / `Horizontal(Mix)` 多 Slab 描述、次表面 MFP 参数、Fuzz/Sheen 绒毛与 Glint 元数据。
4. **缺少异步文件监听热重载与专用 `HairGroomAsset` / `ClothAsset` 定义**。

#### 具体改进方案
- **目标文件**：`crates/engine-assets/src/dag_bvh/surface.rs`、`crates/engine-assets/src/dag_paging/codec.rs`（升版 `.ndag` v13）、`crates/engine-assets/src/material_graph.rs`、`crates/engine-assets/src/types.rs`，新增 `crates/engine-assets/src/groom.rs` 与 `crates/engine-assets/src/cloth.rs`。
- **`.ndag` v13 位移法线锥与 16 骨紧致边界**：在 `GpuMeshlet` 扩展 16-bit 八面体 `cone_center`、unorm16 `cone_cos` 与 f16 `[disp_min, disp_max]`：

$$d_{\min} = \min_{(u,v)\in \mathcal{C}} H(u,v) \cdot s_d + b_d, \qquad d_{\max} = \max_{(u,v)\in \mathcal{C}} H(u,v) \cdot s_d + b_d$$

  同时为 `GpuBvhNode` 增加可选最多 16 骨索引表偏移，替代全骨架粗包络。
- **材质模型扩展（`SlabGraph`）**：在 `OpticalLayers` 补充 `mfp_cm: [f32; 3]`（平均自由程 $\sigma_t = 1/\max(\text{MFP}, 10^{-6})$）、`fuzz_amount`、`fuzz_roughness`、`fuzz_color` 与 `dual_lobe_haze: [f32; 2]`；扩展 `MaterialGraph::Node` 支持 `Pow`/`Smoothstep`/`Remap`/`Dot`/`SampleTex(slot)`（寄存器上界 ≤24）。

#### 优先级评级
- **`P0`（核心短板）**：`.ndag` v13 位移锥元数据与 `ClothAsset`/扩展材质定义是解锁 GPU 真实置换地形岩石、次表面皮肤与角色布料的上游契约底座。

---

### 2.2 `engine-procgen`

- **本引擎手册**：[`../modules/engine-procgen.md`](../modules/engine-procgen.md)
- **UE 5.10 / 6.0 对标手册**：[`PCG`](./modules/pcg.md) · [`FastGeoStreaming`](./modules/fastgeo-streaming.md) · [`Nanite`](./modules/nanite.md)

#### 现状与已有优势（✅ P0–P1 核心已落地）
- **源码定位**：[crates/engine-procgen/src/](../../crates/engine-procgen/src/)（`rng.rs`、`pbr.rs`、`foliage.rs`、`geology.rs`、`biome.rs`、`higen.rs`、`baker.rs`）。
- **已达成里程碑**：
  1. **高精度 3D 植被与地质岩体**：确定性 64-bit Knuth LCG；弯曲凹槽树干 + 黄金角（$2.3999631\text{ rad}$）轮生主枝 + 3 翼 V 形 3D 针叶簇（零卡片）+ 12 骨风动与 $5\times\text{–}12\times$ 压缩 `GeneratedFoliageAssembly`；细分二十面体 + 3D Voronoi 平滑截切 + `ridged_fbm3` + 共享 `pbr.rs` 周期高度图中心差分法线与拉普拉斯曲率 PBR + 16-bit 置换贴图；直连 `.ndag` v12 烘焙；
  2. **`✅ 已落地 O(1) 跨层泊松排斥与连续陡坡密度场`**（`biome.rs`）：以 `PoissonHashGrid` 彻底替代旧 $O(N^2)$ 扫描，支持高层乔木跨层排斥林下灌木/岩块，并以三次 Hermite 平滑步 `steepness_falloff` 消除海拔/坡度交界锯齿；
  3. **`✅ 已落地多尺度运行时 HiGenScheduler 与 FastGeo 直通标签`**（`higen.rs`）：支持多层级网格分辨率、相机前向对齐得分 $\text{score} = d(1 - w_{\text{dir}}\cdot\text{align})$、每层单帧单元限额 + 全局毫秒预算、迟滞半径清理，并经 `engine_core::splitmix64` 输出与 `.wcell` / `DataLayer` 正交的 `0x2000_0000..=0x3FFF_FFFF` `FastGeoPage::page_tag`。

#### 对标 UE 5.10 / 6.0 的剩余差距（对照 [`pcg.md`](./modules/pcg.md)）
1. **尚未在真实运行时场景包中挂载联调**：`engine-procgen` 当前在工作区中作为独立库验证通过，尚未在 `scene-kovir` 中接入运行时 `HiGenScheduler` 动态生成林下碎石/灌木/雪丛 `FastGeoPage` 覆盖层。
2. **缺少 GPU Compute PCG 端实时散点与可视化 PCG 节点图编译器**：在超大开放世界高密度草皮（百万级地被）场景下，GPU Compute 端直接写入间接实例缓冲能进一步释放 CPU 预算。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-procgen/src/graph.rs`（轻量声明式算子管线 `SurfaceSampler -> DensityFilter -> Difference -> SelfPruning -> FastGeoSink`），并在 `scenes/kovir/` 中接入 `HiGenScheduler` 产出林下灌木/碎石 `FastGeoPage` 验证动态流送与清理闭环；Phase C 评估 GPU Compute 散点通道对接 `engine-render-core::StaticScene`。

#### 优先级评级与落地状态
- **`P2（P0–P1 核心已落地）**：**$O(1)$ 跨层泊松、连续密度场与多尺度 `HiGenScheduler` + `FastGeo` 标签契约均已闭环**，后续重点为在 `scene-kovir` 运行时联调与远期 GPU Compute PCG 扩展。

---

### 2.3 `engine-world`

- **本引擎手册**：[`../modules/engine-world.md`](../modules/engine-world.md)
- **UE 5.10 / 6.0 对标手册**：[`WorldPartition & HLOD`](./modules/world-partition-hlod.md) · [`FastGeoStreaming`](./modules/fastgeo-streaming.md) · [`MassEntity & MassLOD`](./modules/mass-entity-lod.md) · [`StateStream`](./modules/statestream.md)

#### 现状与已有优势（✅ P0–P2 全量落地）
- **源码定位**：[crates/engine-world/src/](../../crates/engine-world/src/)（`block_soa.rs`、`world/*`、`ecs/*`、`streaming/*`、`lh_grid.rs`、`spatial_hash.rs`、`fast_geo.rs`、`data_layers.rs`、`persistence.rs`、`representation.rs`、`scene_graph.rs`、`lod_buckets.rs`、`state_stream.rs`）。
- **已达成里程碑**（当前引擎对标 UE 5.10 世界存储与流送体系成熟度最高的模块！）：
  1. **双域分页原型 ECS + 零迁移稀疏集**：64 KiB 缓存行对齐空间 SoA 块（736 实体/块）+ 32 KiB 幂次分页原型表 + 零迁移 `SparseSet<T>`；4 级短路 `ChangeTick` + 4096 槽原子溢出移除日志（$O(1)$ `has_removed_since`）；10 阶段 DAG 并发 `Schedule`（每页 5 域 `RowMask` + `AtomicU64 contention_mask` + `ChunkFragment`）；
  2. **UE 5.10 三态 World Partition + 统一 128 m 网格 + `FastGeoStaticCluster` + HLOD 双向 5 帧 GPU 预热闭环**：`Unloaded/Loaded/Activated` 三态迟滞状态机、4 m/10° 量化位姿哈希早退、速度+视线 $r_d \cdot r_\theta$ 优先级、超大单元 `LHGrid` 1/4 外伸晋升、$O(1)$ 零 I/O `Loaded <-> Activated` 切换、彻底解耦由 `engine-physics`/`engine-uaf`/`engine-mover` 各自自治的模块激活策略、`FastGeoCellTransformer` 静态同质合批与 UE `Auto` FP32/FP64 压缩（$\varepsilon_p=5\times10^{-4}\text{ m}$）、HLOD 无死区 `HC03` 远景与全实机场景双向 GT↔RT 5 帧 GPU 驻留预热闸门（含 `PrewarmRequest` 像素/VT Mip 预取与中断自动重置）；
  3. **全套空间索引、数据层、250 桶 MassLOD 与 CoW StateStream**：支持自动地标提升与 3D 垂直分层的 `LooseHierarchicalGrid`、2D/3D `SpatialHashGrid`（含 K 近邻）、`DataLayerManager` 三态叠加层、拓扑深度 `SceneGraph`、线性 $O(N)$ 250 桶硬上限 + 10% 向内迟滞 + $\pm 10\%$ 交错变帧率 `LodBucketScheduler`，以及基于 `Pow2ChunkedStorage`（`clz` $O(1)$ 无搬迁定位）与 `Arc<TickSnapshot<S>>` 的 CoW `StateStream`。

#### 后续演进空间
- `engine-world` 全部规划的 P0–P2 基础设施均已完工并通过完备单测与 `module_boundaries.rs` 零执行器红线守卫；后续只需在更大规模开放世界（数公里级）中配合 `engine-assets` / `citadel-studio` 补齐流式地形瓦片与离线大世界分区烘焙流水线即可。

#### 优先级评级与落地状态
- **`已完成 P0–P2`（成熟度 9.2）**：维持零执行器依赖红线，进入长期稳定演进期。

---

### 2.4 `engine-physics`

- **本引擎手册**：[`../modules/engine-physics.md`](../modules/engine-physics.md)
- **UE 5.10 / 6.0 对标手册**：[`Chaos 物理`](./modules/chaos-physics.md) · [`ChaosCloth & ChaosFlesh`](./modules/chaos-cloth-flesh.md) · [`PhysicsControl`](./modules/controlrig-mldeformer-physicscontrol.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-physics/src/](../../crates/engine-physics/src/)（`backend.rs`、`geometry.rs`、`query.rs`、`rapier_backend.rs`、`rapier_backend/{contacts,joints,tests}.rs`、`thread.rs`）。
- **已达成里程碑**：
  1. **静/动双树同步空间查询（`QueryWorld` / `QueryView`）**：静态环境与动态/运动学代理彻底隔离为两棵独立 `Qbvh<u32>`，动态树采用 `REBALANCE_EDIT_THRESHOLD = 64` 惰性重平衡 + 多子步运动学 Swept AABB，游戏线程与工作线程零锁并发查询；
  2. **100% 查询-求解过滤对等**：`ResolvedFilter` 与拆分后的 `OwnerFilterHooks` 严格对称排除自身与同主兄弟骨骼自碰撞，同时保留跨角色物理交互；
  3. **1 帧异步 LWC 刚体与关节求解**：`PhysicsThread` 经 `bounded(1)` 通道零分配回收缓冲；`RapierBackend` 采用 128 m 量化 / 256 m 迟滞 LWC 浮动原点、按 `EntityId` 确定性输出、反弹前趋近速度与 `StepImpulses` 提取、球形关节 `w >= 0` 最短弧 + `2·asin(q.xyz)` 精确角电机与运动学父锚点硬投影，以及 `8 / 5 m/s` 迟滞按需 CCD。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §1–§2、§4.9 与 [`chaos-cloth-flesh.md`](./modules/chaos-cloth-flesh.md)）
1. **完全缺失布料（`ChaosCloth`）与软体/肌肉（`ChaosFlesh`）子解算器**：`engine-physics` 当前仅覆盖刚体与球形关节，无法模拟斗篷、披风、裙摆、绳索、旗帜的 XPBD 拉伸/二面角弯曲/长程锚绳（Tether）/空气动力学阻力与升力，也无法模拟四面体超弹性肌肉软组织。这是《巫师 4》级动作 RPG 角色表现力的头号物理缺口。
2. **缺少基于固有频率/阻尼比参数化的主动布娃娃 PD 控制器（对标 [`controlrig-mldeformer-physicscontrol.md`](./modules/controlrig-mldeformer-physicscontrol.md) `PhysicsControl`）**：当前 `JointDrive` 仍直接暴露底层 `stiffness`/`damping`，缺少按有效转动惯量 $I_{\text{eff}}$ 与 $(\omega_n, \zeta)$ 自动换算的角弹簧语义与骨骼组级世界/父空间混合驱动。
3. **缺少 `Partial Island Sleep` 与角色-动态刚体质量耦合约束（对照 [`chaos-physics.md`](./modules/chaos-physics.md)）**：`rapier3d 0.22` 采用整岛休眠判定且缺少 Chaos 的 `CharacterGroundConstraint` 与 Shock Propagation，角色胶囊体目前仅以纯运动学方式存在，无法自然承受/反馈船体、推车或动态堆叠刚体的质量反作用力。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-physics/src/cloth.rs`（XPBD 布料子解算器）、`crates/engine-physics/src/control.rs`（`PhysicsControlDrive`），扩展 `crates/engine-physics/src/backend.rs` 与 `rapier_backend.rs`。
- **内置 XPBD 织物子解算器（`ClothSolver`）**：在 `PhysicsThread` 内于刚体子步后执行 4–8 步 XPBD 迭代（距离约束、二面角弯曲、Tether 防过伸、骨骼胶囊/凸包碰撞投影）与基于相对风速 $\mathbf{v}_{\text{rel}} = \mathbf{v}_{\text{tri}} - \mathbf{v}_{\text{wind}}$ 的气动阻力/升力：

$$\Delta \lambda_i = \frac{-C_i(\mathbf{x}) - \tilde{\alpha}_i \lambda_i}{\nabla C_i \mathbf{M}^{-1} \nabla C_i^\top + \tilde{\alpha}_i}, \qquad \tilde{\alpha}_i = \frac{\alpha_i}{\Delta t^2}$$

$$\mathbf{F}_{\text{aero}} = -\frac{1}{2} \rho_{\text{air}} A \left[ C_D \|\mathbf{v}_{\text{rel}}\| (\mathbf{v}_{\text{rel}} \cdot \hat{\mathbf{n}}) \hat{\mathbf{n}} + C_L \|\mathbf{v}_{\text{rel}}\| (\mathbf{v}_{\text{rel}} \times \hat{\mathbf{n}}) \times \hat{\mathbf{v}}_{\text{rel}} \right]$$

  输出顶点位置+法线增量缓冲经 `PhysicsOutputBuffer` 交付至 `engine-render-core`。
- **固有频率/阻尼比 PD 驱动（`PhysicsControlDrive`）**：

$$\omega_n = 2\pi f, \qquad k_p = I_{\text{eff}}\,\omega_n^2, \qquad k_d = 2\zeta\,I_{\text{eff}}\,\omega_n$$

- **角色-平台质量耦合与局部休眠**：在 `PhysicsBodySpawn` 中引入 `CharacterGroundLink`（允许角色向动态支撑平台施加反作用力冲量），并对超出活跃半径的刚体按速度/角速度双阈值分岛冻结；Phase C 评估 `ChaosFlesh` 四面体超弹性软体。

#### 优先级评级
- **`P0`（核心短板）**：布料物理（披风/旗帜/马鞍挂饰）与主动布娃娃 PD 控制是拉近次世代角色动态表现力差距的刚性需求。

---

### 2.5 `engine-mover`

- **本引擎手册**：[`../modules/engine-mover.md`](../modules/engine-mover.md)
- **UE 5.10 / 6.0 对标手册**：[`Mover 2.0`](./modules/mover.md) · [`Chaos 物理`](./modules/chaos-physics.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-mover/src/](../../crates/engine-mover/src/)（`mover.rs`、`modes.rs`、`layered.rs`、`traversal.rs`、`mover/{playback,simulation}.rs`）。
- **已达成里程碑**：纯数据可回滚 `MoverSyncState` + `MoverCheckpoint`；开放 32-bit FNV-1a `ModeId`（`Walking`/`Falling`/`Sliding`/`Traversal` + `>= 1024` 热注册）；`LayeredMove` + 三态 `MixMode`；边沿锁存与零步根位移守恒（30/60/144 FPS 偏差 $< 10^{-5}\text{ m}$）；3 轮胶囊 Sweep-and-Slide（1 mm 皮肤回退 + 掠切防漏）；$\cos\theta \ge 0.65$ 坡度与台阶吸附；6 步二分厚度四阶段翻越/攀爬探测与全路径预检；零依赖 `engine-uaf` 与 `engine-world`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §3.3–§3.6 与 [`mover.md`](./modules/mover.md)）
1. **缺少 `LayeredMove` 优先级裁决与完整 4 种 `EMoveMixMode` 语义**：[layered.rs](../../crates/engine-mover/src/layered.rs) 尚未区分 `OverrideVelocity`、`OverrideVelocityWithMaintainHorizontalMomentum` 与 `OverrideAll`，且缺少确定性 `priority` 排序（冲刺、受击击退与技能突进并发时缺乏严格裁决序）。
2. **扫掠滑动未实现双墙折缝解算与模式切换残余时间片结转**：遇到锐角双墙夹缝（Two-Wall Crease）易震荡减速；单帧内翻越/滑铲中途结束时，未将残余子步时间 $\Delta t_{\text{rem}}$ 结转给新模式继续推进。
3. **缺少物理线程内联求解（`ChaosMover` 模式）**：角色在移动船体/电梯或受动态刚体推挤时存在 1 帧异步物理反馈滞后。

#### 具体改进方案
- **目标文件**：`crates/engine-mover/src/layered.rs`、`crates/engine-mover/src/mover.rs`、`crates/engine-mover/src/mover/simulation.rs`。
- **双墙折缝精确投影与残余时间片循环**：当连续两次碰撞法线满足 $|\hat{\mathbf{n}}_1 \cdot \hat{\mathbf{n}}_2| < 0.99$ 时，直接沿两平面交线投影剩余位移：

$$\hat{\mathbf{c}} = \operatorname{normalize}(\hat{\mathbf{n}}_1 \times \hat{\mathbf{n}}_2), \qquad \mathbf{d}_{\text{slide}} = (\mathbf{d}_{\text{rem}} \cdot \hat{\mathbf{c}})\,\hat{\mathbf{c}}$$

  并维持残余时间片切分循环（`while rem_dt > 1e-4 && iter < 4`）保证模式切换帧无缝过渡。
- **补全 `LayeredMove::priority: u16` 与 4 态 `MixMode`**，按 `(priority desc, id asc)` 确定性归约；Phase C 为主角/坐骑提供可选 `PhysicsCoupledHost` 在 `PhysicsThread` 子步内联求解。

#### 优先级评级
- **`P1`（显著提质提效）**：现有基础极其稳健，补齐折缝、残余时间片与优先级归约后即可完备支撑复杂骑乘与战斗击退交互。

---

### 2.6 `engine-uaf`

- **本引擎手册**：[`../modules/engine-uaf.md`](../modules/engine-uaf.md)
- **UE 5.10 / 6.0 对标手册**：[`UAF Runtime`](./modules/uaf-runtime.md) · [`PoseSearch`](./modules/pose-search.md) · [`Chooser / StateTree / Warping`](./modules/chooser-statetree-warping.md) · [`ControlRig / MLDeformer`](./modules/controlrig-mldeformer-physicscontrol.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-uaf/src/](../../crates/engine-uaf/src/)（经 `68121c3` 深度模块化拆分为 `abstract_skeleton/*`、`module/*`、`motion_bank/*`、`program/{compiler/*,machine/*,tests/*}`、`graph/*`、`traits/*`、`warping.rs`、`traversal.rs`、`history.rs`、`full_body_ik.rs`，达成**零 `too_many_arguments` Clippy 告警**与生产零依赖 `engine-mover`/`engine-physics` CI 红线）。
- **已达成里程碑**：
  1. 完整对齐 UE6 的 `UafModule` 优先级 Kahn 线性化（`ExecuteBindings_GT`/`ExecuteBindings_WT`/用户事件）、三缓冲 `ModuleVariableContainer` 与跨 Actor 拓扑波次 `schedule_module_waves`；
  2. 128-bit FNV-1a `AbstractSkeleton` 语义集合 + 5 种平移重定向 + `MeshSpace` 旋转混合 + 祖先闭包 `JointPlan` 骨骼 LOD；
  3. 多通道方差归一化 `PoseSearch`（Parseval 剪枝 `PcaKdTreeIndex` & 三角不等式 `VpTreeIndex`）、层次 `StateTree` + 多列 `Chooser` + `ProxyTable` + Update/Evaluate 读写分离字节码 `EvaluationVm`；
  4. 4 种过渡模式（`Live`/`Freeze`/`Inertial`/`DeadBlend`）、`SkewWarp`、8 轮骨盆脊柱+两骨解析 `FullBodyRig` 全身接触 IK + LWC 脚部锚点锁定，以及黄金比例错峰 `PoseCadence`（已在 `scene-kovir` 稳定验证 26 骨骑手 + 64 名 13 骨村民双骨架并跑）。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §4.2–§4.8 与 [`pose-search.md`](./modules/pose-search.md) / [`controlrig-mldeformer-physicscontrol.md`](./modules/controlrig-mldeformer-physicscontrol.md)）
1. **惯性化与死混合可升级至 UE 5.10 精确解析防过冲形式**：当前采用三次 Hermite 惯性混合与基础指数 `DeadBlend`，尚未升级为**带过零截断保护的五次多项式惯性化**（$x(t_1)=x'(t_1)=x''(t_1)=0$ 永不反向过冲）以及带旋转角速度半衰期外推的精确 `DeadBlending`。
2. **`MotionWarpingTrait` 仅支持单窗口且未追踪移动锚点**：循环命中首个窗口即 `break`，尚缺移动目标追踪（如奔跑坐骑/敌人）及多点 `AlignWarp` / `PlannedAlignmentWarp`。
3. **缺少资产化通用过程绑定图（`ControlRig` / `RigVM`）**：硬编码 `FullBodyRig` 难以通用编排四足战马四肢地形贴合 + 颈脊柱弯曲、双持武器手部约束、目光 `LookAt` 或披风/挂件次级弹簧骨。
4. **缺少 GPU 神经网络蒙皮形变推理（`MLDeformer`）与多人协作 `InteractionIsland` / MAD 抗异常值通道归一化**。

#### 具体改进方案
- **目标文件**：`crates/engine-uaf/src/program/transition.rs`、`crates/engine-uaf/src/warping.rs`、`crates/engine-uaf/src/motion_bank/pose_search/`，新增 `crates/engine-uaf/src/rig_vm.rs` 与 Phase C 的 `crates/engine-uaf/src/ml_deformer.rs`。
- **精确五次多项式惯性化与阻尼外推 `DeadBlending`**：对标量偏差 $x_0$ 与初速 $v_0$，求防过冲有效时长 $t_1 = \min\!\big(T,\; \max(-5 x_0 / v_0, \epsilon)\big)$（当 $x_0 v_0 < 0$）及初加速度 $a_0 = \max\!\big((-8 v_0 t_1 - 20 x_0) / t_1^2,\; 0\big)$：

$$A = -\frac{a_0 t_1^2 + 6 v_0 t_1 + 12 x_0}{2 t_1^5}, \qquad B = \frac{3 a_0 t_1^2 + 16 v_0 t_1 + 30 x_0}{2 t_1^4}, \qquad C = -\frac{3 a_0 t_1^2 + 12 v_0 t_1 + 20 x_0}{2 t_1^3}$$

$$x(t) = A t^5 + B t^4 + C t^3 + \frac{a_0}{2} t^2 + v_0 t + x_0, \qquad \mathbf{x}_{\text{ext}}(t) = \mathbf{x}_0 + \mathbf{v}_0 \frac{1 - e^{-\lambda t}}{\lambda}\ \left(\lambda = \frac{\ln 2}{\tau}\right)$$

- **轻量资产化 `RigStack`（对标 `ControlRig`）**：在 `FullBodyRig` 上抽象 JSON 可编排 `RigOp` 序列（`AimConstraint` / `TwoBoneIk` / `FabrikChain` / `SpringBone` / `CopyTransform` / `TwistDistrib`），直接服务 `scene-kovir` 的 26 骨 `KelpieRider` 四足坡地贴合与英雄角色 LookAt；Phase C 落地 GPU `NeuralMorphModel`（2 层 MLP + 稀疏 PCA Morph 基）。

#### 优先级评级
- **`P1`（显著提质提效）**：五次多项式惯性化、多目标 Warping 与 `RigStack` 性价比极高；`MLDeformer` 归入 Phase C 英雄角色精修。

---

## 3. Layer 2 · RHI 抽象、Vulkan 1.3 后端与渲染内核层（3 个 Crate）

### 3.1 `engine-rhi`

- **本引擎手册**：[`../modules/engine-rhi.md`](../modules/engine-rhi.md)
- **UE 5.10 / 6.0 对标手册**：[`RHI Core`](./modules/rhi-core.md) · [`VulkanRHI`](./modules/vulkan-rhi.md)

#### 现状与已有优势（✅ 核心 P0 能力契约已落地）
- **源码定位**：[crates/engine-rhi/src/](../../crates/engine-rhi/src/)（`handles.rs`、`types.rs`、`pipeline.rs`、`commands.rs`、`encoder.rs`、`surface.rs`），严格保持**零 workspace 内部依赖、零 `ash`、零 `gpu-allocator`、零 WSI**。
- **已达成里程碑**：
  1. 8 类 `#[repr(transparent)]` 64-bit 句柄双射与有界并半格位掩码代数（覆盖 BDA、AS Build/Storage、Sync2 Stage/Access 15/19 bits、Mesh/Task 阶段）；
  2. **`✅ 已落地跨厂商光追分层解耦`**：4 级全序 `RayTracingTier`（`None(0) < StandardKhr(1) < ClusterAccelerated(2) < PathTracingSer(3)`）、独立 `RayTracingCapabilities` 现代扩展位（`ray_query`、`acceleration_structure`、`cluster_acceleration`、`ray_tracing_pipeline`、`invocation_reorder`、`opacity_micromap`、`max_ray_recursion_depth`）以及 `DeviceCapabilities` 扩展位（`draw_indirect_count`、`descriptor_buffer`、`shader_object`、`max_push_constants_size`）；
  3. **`✅ 已落地 SPIR-V 特化常量与可变间接绘制`**：`SpecializationValue` / `SpecializationEntry` 4 字节小端等宽编码（兼容 `VkBool32`），以及 `RenderEncoder::draw_indexed_indirect_count`（带自动回退 `draw_indexed_indirect` 默认实现）；
  4. Reverse-Z Dynamic Rendering、`BarrierPlan`（含 `MAX_SPLIT_BARRIER_EVENTS = 32`）与带强制 `fallback_pipeline` 的 `ExternalDispatch` 逃生舱。

#### 对标 UE 5.10 / 6.0 的剩余差距（对照 [`rhi-core.md`](./modules/rhi-core.md)）
1. **缺少 `VK_EXT_shader_object` / Bindless Descriptor Heap 跨后端资源绑定抽象**：当前 `DeviceCapabilities` 已探测 `descriptor_buffer` 与 `shader_object`，但 `RenderEncoder` / `PipelineDesc` 尚未定义后端无关的独立着色阶段绑定（`ShaderObject`）与 256 B Push Data / Bindless Heap 契约。
2. **缺少光追管线 SBT（Shader Binding Table）与 `DispatchRaysIndirect` 命令抽象**（UE 6.0 `LumenPT` 与全材质 Hit Lighting 必需）以及 Variable Rate Shading（VRS）附件描述。

#### 具体改进方案
- **目标文件**：`crates/engine-rhi/src/pipeline.rs`、`crates/engine-rhi/src/commands.rs`、`crates/engine-rhi/src/encoder.rs`。
- 新增 `RayTracingPipelineDesc` / `ShaderBindingTableDesc` 与 `CommandBuffer::dispatch_rays_indirect` 契约，并预留 `ShaderObjectHandle` 与 `BindlessHeapCaps` 描述符对接 Phase C 现代 RHI 演进。

#### 优先级评级与落地状态
- **`P1（P0 已落地）**：**跨厂商光追分级、特化常量编码与可变间接绘制均已合入主干并通过全量单测**，剩余 RT Pipeline SBT 与 ShaderObject 抽象随 Phase C `LumenPT` 推进。

---

### 3.2 `engine-rhi-vulkan`

- **本引擎手册**：[`../modules/engine-rhi-vulkan.md`](../modules/engine-rhi-vulkan.md)
- **UE 5.10 / 6.0 对标手册**：[`VulkanRHI`](./modules/vulkan-rhi.md) · [`RHI Core`](./modules/rhi-core.md) · [`LumenPT`](./modules/lumen-pt.md)

#### 现状与已有优势（✅ 核心 P0/P1 已全面落地）
- **源码定位**：[crates/engine-rhi-vulkan/src/](../../crates/engine-rhi-vulkan/src/) 经模块化重构为 **38 个高内聚文件**（`device.rs`、`ray_tracing.rs`、`mega/{abi,build,shared,tlas,tests}.rs`、`rhi_thread/{submit,record,uploads,present,tests}.rs`、`commands/{pools,encoders,packet,tests}.rs`、`convert/barriers.rs`、`memory/inventory.rs`、`resources/images.rs`、`pipelines.rs`、`swapchain.rs`、`validation/{frame,images,tests}.rs`、`profiler.rs`、`vulkan_interop.rs`）。
- **已达成里程碑**：
  1. **`✅ P0 落地：全厂商标准 KHR 光追彻底解耦 NV CLAS`**：[ray_tracing.rs](../../crates/engine-rhi-vulkan/src/ray_tracing.rs) 实现零厂商绑定的 `KhrRayTracingProbe`、`KhrRayTracingDevice`、`KhrBlas`（静态 `PREFER_FAST_TRACE` + 动态 `ALLOW_UPDATE` 原地 Refit）与通用 64 B `RayTopLevel`，覆盖 AMD RDNA2+/Intel Arc/RTX 全系；可选 NV `MegaDevice`（`VK_NV_cluster_acceleration_structure` rev 4 `SharedClusterTemplate`）作为高阶加速层独立共存；
  2. **`✅ P1 落地：Sync2 全局内存屏障折叠（`r.Vulkan.UseMemoryBarrierOpt`）`**：[convert/barriers.rs](../../crates/engine-rhi-vulkan/src/convert/barriers.rs) 在保障所有布局迁移 `VkImageMemoryBarrier2` 逐条保留的前提下，将全部 `MemoryBarrierDesc`、无 QFOT `BufferBarrierDesc` 与同布局图像屏障位或归并为单条全局 `VkMemoryBarrier2`。**RTX 5070 真机实测：`scene-afterlight` `386 -> 195`（降幅 49.5%，92.2 FPS，`faults: 0`）、`scene-kovir` `345 -> 181`（降幅 47.5%，126.5 FPS，`faults: 0`）**；
  3. **`✅ P1 落地：三硬件队列 + 四条时间线信号量（含独立 `fork_timeline`）`**：引入专属 `fork_timeline` 承载 `Graphics -> AsyncCompute` 帧内 Fork 信号，保证 `graphics_timeline` 严格每帧 +1，简化延迟销毁、Bindless 槽位回收与因果校验；
  4. **`✅ P1 落地：精准 EXT/NV SER 特性探测与特化常量管线`**：原语结构体精确探测 `VK_EXT/NV_ray_tracing_invocation_reorder`（`sType = 1_000_581_000 / 1_000_490_000`）、`VK_EXT_opacity_micromap`、`VK_EXT_descriptor_buffer`、`VK_EXT_shader_object`；落地 `PackedSpecialization` 与 `cmd_draw_indexed_indirect_count`；
  5. **零 UAF 保障与防死锁呈现**：`W × 2` 无锁 `WorkerCommandPools`、Wait-Free `AtomicU64` 视口合并 + 100 ms 防拖拽死锁交换链、单调代次 `ResourceValidation` 全链路审计与 VRAM 块级对账。

#### 对标 UE 5.10 / 6.0 的剩余差距（对照 `03` §5.2、`04` §2.1 与 [`vulkan-rhi.md`](./modules/vulkan-rhi.md)）
1. **Bindless 仍基于旧式 `UPDATE_AFTER_BIND` 固定槽位集（`4096 Sampled / 1024 Storage / 64 Samplers` + `128 B` Push）**：尚未迁移至 `VK_EXT_descriptor_buffer` / `VK_EXT_descriptor_heap` + `256 B` Push Data，大开放世界海量虚拟纹理与复杂材质扩展空间受限。
2. **尚未实现完整 `VK_KHR_ray_tracing_pipeline` SBT 构建与 SER（`HitObject`）派发管线**：目前仅完成了扩展特征探测，尚未落地 RayGen/CHS/AHS/Miss 管线与 `vkCmdTraceRaysIndirectKHR`。
3. **缺少 `VK_EXT_shader_object`、有界 LRU PSO 驱逐与独立 Interrupt 回收线程**：长会话动态流送场景下无界 PSO 缓存会缓慢增长；提交与时间线轮询回收仍在单条 `RhiThread` 内串行。

#### 具体改进方案
- **目标文件**：扩展 `crates/engine-rhi-vulkan/src/ray_tracing.rs`、`crates/engine-rhi-vulkan/src/resources.rs`、`crates/engine-rhi-vulkan/src/pipelines.rs`、`crates/engine-rhi-vulkan/src/rhi_thread/submit.rs`。
- 在 Phase C 按探测能力阶梯启用：`VK_KHR_ray_tracing_pipeline` SBT + SER 派发（支撑 `LumenPT`）→ `VK_EXT_descriptor_buffer`（将 Push Data 扩至 256 B 并消除描述符池碎片）→ `VK_EXT_shader_object` 与 LRU PSO 驱逐 → 独立 Interrupt Thread 解耦回读/销毁。

#### 优先级评级与落地状态
- **`P1（核心 P0/P1 已落地）**：**全厂商 KHR 光追解耦、Sync2 全局屏障折叠（-47.5% ~ -49.5%）、四时间线 DAG 与精准 SER 探测已全部合入并获零故障实机验证**；剩余项聚焦于 Phase C 次世代 RHI 扩展。

---

### 3.3 `engine-render-core`

- **本引擎手册**：[`../modules/engine-render-core.md`](../modules/engine-render-core.md)
- **UE 5.10 / 6.0 对标手册**：[`RenderCore & RDG`](./modules/rendercore-rdg.md) · [`GPUScene & SceneCulling`](./modules/gpuscene-sceneculling.md) · [`Virtual Texturing`](./modules/virtual-texturing.md) · [`Lumen`](./modules/lumen.md)

#### 现状与已有优势（✅ 核心 P0/P1 已全面落地）
- **源码定位**：[crates/engine-render-core/src/](../../crates/engine-render-core/src/) 经深度模块化拆分（`gpu_scene/spatial_culling.rs`、`ray_scene/{khr_blas,skinned,static_emit,surfaces,wind}.rs`、`virtual_texture/{encoding,pool,reads,upload,rvt}.rs`、`rdg/{plan,batches,transient,validation,lower/{images,buffers,finalize}}.rs`、`geometry_streaming/*`、`static_scene/*`、`snapshot/extract/*`）。
- **已达成里程碑**（当前引擎最具含金量的渲染内核中台！）：
  1. **`✅ P0 落地：SpatialHashSceneIndex 8×8×8 多视图空间哈希粗剔除`**：[gpu_scene/spatial_culling.rs](../../crates/engine-render-core/src/gpu_scene/spatial_culling.rs) 随脏补丁增量维护基础尺度 $S_0 = 8\text{ m}$ 的幂次分层 $8\times 8\times 8$ 块、64-bit `coarse_cell_mask`、64 实例 Chunk（20 B `PackedChunkAttributes`）与 32 并发视锥 P-vertex 剔除，复杂度降至 $O(\text{visible chunks})$；
  2. **`✅ P0 落地：RayScene 双后端（NV CLAS / KHR BLAS）+ FarFieldTlas`**：[ray_scene/khr_blas.rs](../../crates/engine-render-core/src/ray_scene/khr_blas.rs) 自动分派 NV CLAS（含资产级 `SharedWindAsset` 共享模板，降 P95 70%、省 71.5 MiB）或跨厂商 `KhrBlasPool`（静态构建 + 动态原地 Refit），并新增 `[180, 220] m` 三次 Hermite 重叠衔接的 `FarFieldTlas`；
  3. **`✅ P0–P2 全量落地：零 Vulkan 耦合 RDG 编译器（多波次三队列 + 图像/缓冲双瞬态堆 + 序言屏障提升合并 + Worker 并行录制 + 2D 甘特图与 NaN 投毒）`**：覆盖感知死 Pass 裁剪与 `Deferred` 延迟回调 → 解锁 Compute RayQuery 与 `Transfer` 队列的单调多波次三队列 Fork/Join（实测 **8 硬件批、3 轮 Fork/Join、15–16 AsyncCompute + 5 Transfer Pass**）+ 三维向量时钟校验 → 持久池化 + 16 帧 GC `PlacedResourceCache` 图像/缓冲双瞬态堆装箱（**实测合计节省 `81.14 MiB` VRAM：`42.09 MiB` 图像 + `39.05 MiB` 缓冲**）→ 序言屏障提升与共享 ROP 附件消除 `MergeRenderPasses`（**实测 `MergedRP 2 (hoisted 2)`**）→ Worker 并行二级录制（**104–116 Pass**）+ `RecordState` 绑定去重（**省 117–126 次绑定**）+ `--rdg-clobber`（35 Pass 零花屏）与 Studio 2D 甘特图；
  4. **`✅ P1 落地：RuntimeVirtualTexture（RVT）核心框架`**：[virtual_texture/rvt.rs](../../crates/engine-render-core/src/virtual_texture/rvt.rs) 复用 `136×136` 物理瓦片与页表编码，落地 `invalidate_world_rect` 多 Mip 脏区失效、预算限流重烘队列与 $O(1)$ 祖先页表回退；
  5. **双 ECS 增量提取与虚拟流送闭环**：1024 m 量化 LWC `GpuSceneCache`（128 B 脏补丁散射）、`FastGeoPage` $O(1)$ 缓存、`.ndag` 20% 投影误差领先预取 + `FixupChunk` 原子切页、SVT 8 步 `advance_refinement` 淡入、STBN / GGX BRDF / Heitz LTC LUT 与 $\text{EV}_{100}$ 物理曝光。

#### 对标 UE 5.10 / 6.0 的剩余差距（对照 [`gpuscene-sceneculling.md`](./modules/gpuscene-sceneculling.md) / [`rendercore-rdg.md`](./modules/rendercore-rdg.md) / [`virtual-texturing.md`](./modules/virtual-texturing.md)）
1. **多视图粗剔除尚未全量切换为 GPU-Driven 间接消费**：`SpatialHashSceneIndex` 已完成 CPU 增量维护与 `PackedChunkAttributes` 紧凑编码，但下游 `render-geometry` 主视图与 `render-shadow` 多级 VSM 视图尚未全量经 GPU Chunk 列表取代线性实例扫描。
2. **RVT 尚缺 GPU Compute 实时页光栅烘焙器与快速 BC1/BC5 压缩反馈 Pass**：当前 `RuntimeVirtualTexture` 已完备页表/脏区失效/预算调度，需接入 GPU 端多材质地形/道路/雪地足迹实时写入物理图集。
3. **已消除主要差距**：RDG P0–P2 升级已打通多波次 `AsyncCompute`（`WorldLightGrid` / `WorldOccluders` / `LightGrid` / `SkyLut` / `Gtao` / `VolumetricFog`+RayQuery / `Particles` / `AutoExposure`）、`Transfer` 帧内反馈读回、单帧缓冲瞬态别名与 `engine-rhi-vulkan` 彻底解耦。

#### 具体改进方案
- **目标文件**：`crates/engine-render-core/src/gpu_scene/spatial_culling.rs`（上传 Chunk 列表至 GPU BDA 供 `render-geometry` / `render-shadow` 直接消费）、`crates/engine-render-core/src/virtual_texture/rvt.rs` + 新增 `shaders/rvt_bake_bc.slang`。

#### 优先级评级与落地状态
- **`P1（RDG P0–P2 已全量落地）**：**空间哈希索引、双后端光追 + 远场 TLAS、零 Vulkan 耦合 RDG（省 `81.14 MiB`、多波次三队列、序言屏障提升合并、Worker 并行录制、2D 甘特图）与 RVT 框架已全数落地**，剩余 GPU-Driven Chunk 接管与 RVT GPU 烘焙将作为后续阶段增量演进。

---

## 4. Layer 3 · 去中心化渲染特性包层（8 个 Crate，彼此零互依赖）

### 4.1 `render-geometry`

- **本引擎手册**：[`../modules/render-geometry.md`](../modules/render-geometry.md)
- **UE 5.10 / 6.0 对标手册**：[`Nanite`](./modules/nanite.md) · [`GPUScene & SceneCulling`](./modules/gpuscene-sceneculling.md)

#### 现状与已有优势
- **源码定位**：[crates/render-geometry/src/](../../crates/render-geometry/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`culling.rs`、`raster.rs`、`push.rs`）与 20 个 SPIR-V 目标。
- **已达成里程碑**：生产**零 `engine-rhi-vulkan`/`ash` 依赖**；两趟 Reverse-Z Hi-Z 遮挡剔除（`Main` + `HiZMid` + `Recovery` + `HiZFinal`）；32-lane 莫顿波前裁剪；8-Way BVH 双层融合遍历；统一 64-bit `vis64_buf` 四路混合光栅（传统间接绘制、硬 Mesh Shader 分离 Early-Z 不透明与覆盖测试、24.8 定点精确软光栅、64 桶对数深度排序 SGGX `4×4×4` 微体素砖 `ReverseBrickBits` DDA）以及 GPU 原生非展平 `GpuAssemblyPart` 遍历。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §1.2–§1.5 与 [`nanite.md`](./modules/nanite.md)）
1. **缺失 GPU 自适应细分与微多边形置换管线（对标 `NaniteSplit` / `TessellationTable` / `NaniteDice`）**：无法在运行时依据置换贴图将岩石、雪地、泥路、树皮动态切分为约 2 px 微三角形写入 `vis64_buf`，导致近景地表/岩崖微轮廓仍受限于基础网格面数。
2. **BVH8 固定层级乒乓派发易触发队列溢出**：固定深度间接乒乓缓冲与静态上限（`DAG_TRI_LIMIT = 1 << 21`、`DAG_BRICK_LIMIT = 524_288`）在超深层级或嵌套装配体下仍可能推高 `CARGS_STAT_QUEUE_OVERFLOW`。
3. **动态蒙皮簇剔除包围盒未做逐节点 16 骨紧致变换（对标 `SkinClusterBounds`）**：百人同屏时粗包围球会引入过多冗余簇光栅。

#### 具体改进方案
- **目标文件**：新增 `shaders/cluster_split.slang`、`shaders/cluster_dice_rast.slang`、`crates/render-geometry/src/tessellation.rs`，更新 `schedule.rs`、`culling.rs`、`build.rs`。
- **GPU 自适应细分与置换**：
  - 在 `engine-render-core` 预生成 `TessellationTable`（`SIZE = 14`，15-bit 定点重心表）；
  - 在 `ClusterOcclusion`（Main / Recovery）计算屏幕边细分因子：

$$T_i = \frac{\|\mathbf{P}_{i_0} - \mathbf{P}_{i_1}\|}{\max\!\big(\min(z_{i_0}, z_{i_1}),\; z_{\text{near}}\big)} \cdot \text{LODScale} \cdot \text{InvDiceRate} \cdot \text{DistantScale}$$

  - 当 $\max(T_x, T_y, T_z) > 14$ 时进入 `cluster_split.slang` 最多 6 级递归拆分，采用 **Nießner & Loop (2021) 位移法线锥紧致包围盒**剔除子 Patch：

$$\mathbf{A} = \gamma\,|\mathbf{c}|, \qquad \mathbf{B} = \sqrt{\max(0, 1 - \gamma^2)\cdot \max(0, \mathbf{1} - \mathbf{c}\odot\mathbf{c})}$$

$$\text{Cap}_{\min} = \mathbf{A} - \mathbf{B}, \qquad \text{Cap}_{\max,k} = \begin{cases} 1.0, & |c_k| \ge \gamma \\ A_k + B_k, & |c_k| < \gamma \end{cases}$$

  - 在 `cluster_dice_rast.slang` 查表生成微三角形、采样置换贴图并经 `InterlockedMax` 写入 `vis64_buf`。
- **紧致蒙皮节点边界 & GPU Chunk 消费**：消费 `.ndag` v13 节点级 16 骨表与 `SpatialHashSceneIndex` GPU Chunk 列表。

#### 优先级评级
- **`P0`（核心短板）**：GPU 自适应细分置换是 `scene-kovir` 雪山岩崖、积雪车辙与树干微几何达到《巫师 4》级保真度的决定性能力。

---

### 4.2 `render-material`

- **本引擎手册**：[`../modules/render-material.md`](../modules/render-material.md)
- **UE 5.10 / 6.0 对标手册**：[`Substrate`](./modules/substrate.md) · [`Virtual Texturing`](./modules/virtual-texturing.md)

#### 现状与已有优势
- **源码定位**：[crates/render-material/src/](../../crates/render-material/src/)（`build.rs`、`pipelines.rs`、`lib.rs`）与 11 个 SPIR-V 目标（`material_bin_{count,reserve,scatter}.slang`、`material_resolve.slang` 7 特化入口、`material_eval.slang`、`material_ops.slang`、`bsdf.slang`）。
- **已达成里程碑**：零 Vulkan/`ash` 依赖；$8\times 8$ 莫顿瓦片 7 桶 Per-Pixel Shading Binning（`0.5 B/px` `shading_mask_buf` + 2D 65535 折叠间接派发）；解析透视重心与精确屏幕偏导数（叠加超分梯度缩放）；无切线余切法线扰动 + 几何曲率/法线方差/SGGX Specular AA；16 指令 SSA 材质字节码 VM；6 层三平面地形 + 16 B/px 精简 GBuffer 与深度锚定零漂移运动矢量；SVT 8× 各向异性 + 8×8 抖动缺页反馈。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §2 与 [`substrate.md`](./modules/substrate.md)）
1. **`surface_buf` 仅 10-bit 材质槽索引（上限 1024 种材质）且为单层闭合**：无法像 Substrate 那样通过多闭合 Slab 表达泥泞湿甲、绒毛织物+皮革、皮肤次表面+汗水清漆或积雪覆盖岩石的垂直/水平透射衰减与粗糙度传播。
2. **缺少 GGX 多散射能量守恒、Burley MFP 次表面散射与 Disney Sheen LTC（Fuzz）**：高粗糙度金属与暗色介质掠射角存在能量损失偏暗，且皮肤/毛皮/织物缺乏物理微表面散射模型。
3. **光照端未按材质复杂度执行 8×8 Tile 分类**：简单石材像素与含清漆/各向异性/SSS 的复杂像素共用高寄存器光照核。

#### 具体改进方案
- **目标文件**：`shaders/bsdf.slang`、`shaders/material_resolve.slang`、`shaders/material_eval.slang`、`crates/render-material/src/lib.rs`，新增 `shaders/material_tile_classify.slang`。
- **64-bit `surface_buf` 与 8×8 Tile 复杂度分类**：将 `material_id` 扩至 16-bit（支持 65,536 材质），保留 22-bit 切线与 12-bit 特性掩码 `[Coat | Aniso | Fuzz | SssMfp | DualLobe | MultiSlab]`；在 `MaterialResolve` 尾用 `WaveActiveBitOr` 输出 `Simple`/`Single`/`Complex` 三类 Tile 间接列表。
- **多散射能量守恒与垂直双层透射（对齐 [`substrate.md`](./modules/substrate.md)）**：基于现有 `brdf_lut` 方向反照率 $E(\mu) = f_x + f_y$：

$$f_{\text{ms}} = 1 + F_0 \left(\frac{1}{E(\mathbf{n}\cdot\mathbf{v})} - 1\right), \qquad k_d = (1 - m)\cdot\big(1 - \bar{F}_{\text{spec}}(\mathbf{n}\cdot\mathbf{v})\big)$$

$$T_V(\theta_v) = \exp\!\left(-\frac{\sigma_t d}{\max(|\cos\theta_v|, 10^{-4})}\right), \qquad T_L(\theta_l) = T_N^{1 / \max(\cos\theta_l, 10^{-3})}$$

  同步补充 `SheenLTC` 绒毛衰减 $\text{Atten}_{\text{under}} = \operatorname{lerp}(1, 1 - E_{\text{cloth}}, w_{\text{fuzz}})$ 与 `Burley` MFP 次表面透射项。

#### 优先级评级
- **`P1`（显著提质提效）**：在不推翻现有 7 桶分桶框架的前提下，显著拉升角色皮肤、毛皮披风、湿雪与金属质感并降低简单像素光照寄存器压力。

---

### 4.3 `render-shadow`

- **本引擎手册**：[`../modules/render-shadow.md`](../modules/render-shadow.md)
- **UE 5.10 / 6.0 对标手册**：[`Virtual Shadow Maps`](./modules/virtual-shadow-maps.md) · [`GPUScene & SceneCulling`](./modules/gpuscene-sceneculling.md)

#### 现状与已有优势
- **源码定位**：[crates/render-shadow/src/](../../crates/render-shadow/src/)（`build.rs`、`pipelines.rs`、`vsm_state.rs`、`schedule.rs`、`culling.rs`、`raster.rs`、`lib.rs`）与 20 个 SPIR-V 目标。
- **已达成里程碑**：零 `ash` 依赖；互斥双后端——`RayShadows` 硬件 Inline RayQuery + 锥形足迹 Alpha-Cutout（零 VSM 显存分配，省 ~118 MiB），或 15 阶段 5 级相机中心 VSM Clipmap（320 虚拟页、256 物理槽绝对页标签免拷贝滚动、64-bit 交换内容签名静态失效、共享 6 视图 8-Way BVH + 溢出根重试、6×3 跨页 SMRT + 12-tap 远景 PCF + 4 步屏幕接触阴影）。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §4 与 [`virtual-shadow-maps.md`](./modules/virtual-shadow-maps.md)）
1. **VSM 物理页池容量偏小（256 页）且仅支持 1 盏主方向光**：4K 或高空远眺视角下页池易饱和退回远景 `shadow_map_far`；且缺少局部点/聚/面光 VSM（无 HWRT 设备上 MegaLights 缺少第一级 VSM 加速）。
2. **静态/动态双切片物理页缓存粒度仍可进一步精细化**：需彻底做到静态页跨帧零重光栅持久化，仅动态物体 AABB 投影精准失效动态切片。
3. **缺少 Wave-Uniform 单页 PCSS 快路径**：[shadow_mask.slang](../../shaders/shadow_mask.slang) 每步 SMRT 均执行跨页坐标换算与页表间接查表，尚未用 `WaveActiveAllEqual(PageCoord)` 走零跨页寻址快路径。
4. **残留 `engine-rhi-vulkan` 生产依赖**：仅 `vsm_state.rs` 懒分配缓冲/图像时引用。

#### 具体改进方案
- **目标文件**：`crates/render-shadow/src/vsm_state.rs`、`shaders/vsm_{invalidate,allocate}.slang`、`shaders/shadow_mask.slang`。
- 将 `vsm_pool` 升级为预算可配（默认 1024 页，高配 2048–4096 页，`Static`/`Dynamic` 真正独立缓存），接入 `SpatialHashSceneIndex` 32-bit `active_view_mask` 共享主光与局部光 VSM 粗剔除；在 `shadow_mask.slang` 加入 `WaveActiveAllEqual(vid)` 单页快路径；将 `vsm_state.rs` 资源创建收口至 `engine-render-core` 托管接口，实现全部 7 个核心 `render-*` 包 100% 零 Vulkan 依赖。

#### 优先级评级
- **`P1`（显著提质提效）**：保障非 HWRT 平台与 4K 高空场景的阴影锐度与低更新开销。

---

### 4.4 `render-lighting`

- **本引擎手册**：[`../modules/render-lighting.md`](../modules/render-lighting.md)
- **UE 5.10 / 6.0 对标手册**：[`Lumen`](./modules/lumen.md) · [`LumenPT`](./modules/lumen-pt.md) · [`MegaLights`](./modules/megalights.md) · [`SkyAtmosphere`](./modules/atmosphere-volumetrics-hair-water.md)

#### 现状与已有优势
- **源码定位**：[crates/render-lighting/src/](../../crates/render-lighting/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`light_grid.rs`、`world_grid.rs`、`direct/*`、`cache.rs`、`gi.rs`、`radiance.rs`、`irradiance.rs`、`dispatch.rs`）与 66 个 SPIR-V 目标，生产零 Vulkan/`ash` 依赖。
- **已达成里程碑**（当前引擎最逼近 UE 6.0 理念的核心渲染模块！）：
  1. **UE 6.0 级稀疏 `WorldCache`**：20-bit 哈希目录（1M 槽）、524,288 紧凑数据池、24 级对数尺度（`WC_FINE = 0.128 m`）、每帧 256 条 `cs_defrag` 退碎片、`worldParent` 父级历史继承、自适应 TTL 与 3 反弹 `cs_propagate` 反向传播；
  2. **UE 6.0 级 `MegaLights` 直接光核心**：128b+64b 8×8 Tile Bloom 引导、`StratifiedCdf4` 分层 RIS + 相邻同光合并、屏幕预追踪/硬光追、12-tap Catmull-Rom + 21-tap YCoCg LDS 时域与 Hammersley 残差噪声早退空域滤波；
  3. **多模式间接光照与物理大气**：14 阶段 `Gi12` 屏幕定向探针 + 4 级 $48^3$ `RadianceCache` / 6 级 $64^3$ `IrradianceField`、异步计算 16×10×24 两级 `LightGrid`（>128 灯两层裁剪）、`WorldLightGrid`/`WorldOccluders` 与 Hillaire 2020 大气 LUT + L2 SH。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §2–§4 与 [`lumen-pt.md`](./modules/lumen-pt.md) / [`lumen.md`](./modules/lumen.md) / [`megalights.md`](./modules/megalights.md)）
1. **缺少 UE 6.0 `LumenPT` 1-spp SER 全统一硬件路径追踪**：当前直接光、间接 GI 与镜面反射仍为三路分治，尚未在具备 SER 硬件的设备上提供统一 `HitObject` + 射线锥终止接入 `world_cache` + Bounded VNDF + $\sqrt{\text{Lum}}$ 俄罗斯轮盘的无专用降噪器路径追踪模式。
2. **`MegaLights` 尚缺四项关键吞吐与画质特性**：4-Rooks `2×2` 降采样 + 随机双线性上采样、Z-Order `32×32` 莫顿波前压缩、VSM → 50 步 HZB 前推 `RayDistance` → HWRT/`FarFieldTlas` 三级可见性级联 + SSS 光源向表面反向厚度射线（$\text{Thickness} = t_{\max} - t_{\text{hit}}$）、DPV FP16 双像素向量化与特化常量缩减 66 个 SPIR-V 变体。
3. **`Gi12` 与 `RadianceCache` 缺高频短距细节与半透明体积 GI**：缺少 **32-bit 扇区位掩码 `ShortRangeAO/GI`**、ScreenProbe **结构化重要性采样（3 低 PDF 换 1 高 PDF 4 细分）**、`RadianceCache` 扩至 6 级 + 球面视差立体角雅可比修正 $\frac{T^2}{R(d'\cdot d)}$，以及 2 阶球谐 `TranslucencyGIVolume`。

#### 具体改进方案
- **目标文件**：`shaders/gtao_pass.slang`、`shaders/gi_schedule.slang`、`shaders/radiance_*.slang`、`shaders/light_visibility.slang`、`shaders/direct_denoise.slang`，新增 `shaders/translucency_gi_volume.slang` 及 Phase C 的 `shaders/lumen_pt_*.slang` + `crates/render-lighting/src/lumen_pt.rs`。
- **【P1】32-bit 位掩码 `ShortRangeAO/GI`**：每切片维护 32-bit `OccludedMask`，二次步长 $r_i = (i + \xi)^2 R_{\max} / N^2$，同步采样历史 `hdr_color` 按新置位比特数累加短距溢色：

$$w_{\text{SRGI}} = \frac{\operatorname{countbits}\!\left(\text{StepMask} \ \& \ \sim\text{OccludedMaskForGI}\right)}{32}$$

- **【P1】ScreenProbe 结构化重要性细分 + 6 级 `RadianceCache` 雅可比 + `TranslucencyGIVolume`（32×18×32 L2 SH）**；
- **【P1】MegaLights 4-Rooks 2×2 可选降采样 + Z-Order 压缩 + 三级可见性级联 + SSS 反向厚度射线**；
- **【P2】UE 6.0 `LumenPT` 1-spp SER 路径追踪（Phase C）**：直接复用成熟 `world_cache.slang` 作为 `LumenPTWorldCache` 射线锥终点（$r_{\text{cone}} > k\cdot w_{\text{cell}}$），经 `engine-rhi-vulkan` SER 派发与 TSR/DLSS-RR 联动。

#### 优先级评级
- **`P1`（显著提质提效）**：短距位掩码 GI/AO、重要性细分、MegaLights 4-Rooks/SSS 反向射线与 `TranslucencyGIVolume` 收益极高；`LumenPT` 为 Phase C 旗舰目标。

---

### 4.5 `render-denoise`

- **本引擎手册**：[`../modules/render-denoise.md`](../modules/render-denoise.md)
- **UE 5.10 / 6.0 对标手册**：[`Lumen`](./modules/lumen.md) · [`MegaLights`](./modules/megalights.md)

#### 现状与已有优势
- **源码定位**：[crates/render-denoise/src/](../../crates/render-denoise/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`temporal.rs`、`lib.rs`）与 3 个 SPIR-V 目标（`denoise_atrous`、`temporal_shadow`、`temporal_specular`）。
- **已达成里程碑**：零 Vulkan/`ash` 依赖；三点精准穿插分信号时空滤波（`TemporalShadow` 4 邻域方差裁剪 + 4/10 帧速度自适应累积、`RelaxAtrous` 步长 2 边缘保持间接光滤波 + 直通热切换、`TemporalReflections` **已落地粗糙度投影波瓣 3×3 空间预重构 + 虚像视差重投影 `mirrorHistory` + 3D 实测终点验证 + 反应式方差裁剪**），并与 `DLSS-RR` 严格互斥避免二次模糊。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §3.3.4、§4.5 与 [`lumen.md`](./modules/lumen.md) / [`megalights.md`](./modules/megalights.md)）
1. **漫反射 `RelaxAtrous` 仍为单趟固定 `stride = 2` 且无方差引导**：[denoise_atrous.slang](../../shaders/denoise_atrous.slang) 不感知距离缩放、亮度方差 $\sigma_L$ 或历史长度 `history_len`，刚去遮挡的高噪区降噪半径不足（仅 ±2 px），收敛区则过度模糊细部。
2. **`TemporalShadow` 仍用最近邻取整重投影且未利用半影命中距离 HitT**：相机斜向慢移时存在轻微阴影锯齿爬行，5-tap 钳制未随遮挡距离自适应放宽/收紧历史权重。
3. **滤波核尚未应用 DPV FP16 双像素向量化**：在高分辨率下吞吐低于 UE 6.0 `MegaLights` 风格 FP16 打包滤波。

#### 具体改进方案
- **目标文件**：`shaders/denoise_atrous.slang`、`shaders/temporal.slang`、`crates/render-denoise/src/lib.rs`。
- **多尺度方差引导 À-trous（3 趟 `stride = 1, 2, 4` + 残差早退）**：传入漫反射历史亮度一/二阶矩 $(M_1, M_2)$ 求方差 $\sigma = \sqrt{\max(M_2 - M_1^2, 0)}$，收敛像素（$\sigma / \max(M_1, \epsilon) < 0.25$）跳过第 3 趟交由 TSR 吸收，采用平面距离 + 方差双边核：

$$w_{pq} = h_k \cdot \max(\mathbf{n}_p\cdot\mathbf{n}_q, 0)^{\alpha_n} \cdot \exp\!\left(-\frac{|\mathbf{n}_p\cdot(\mathbf{x}_q - \mathbf{x}_p)|^2}{\sigma_z^2\,z^2} - \frac{|L_p - L_q|}{\sigma_L \sqrt{\operatorname{Var}(p)} + \epsilon}\right)$$

- **阴影双线性重投影 + HitT 半影自适应权重**与 **DPV FP16 向量化**。

#### 优先级评级
- **`P1`（显著提质提效）**：反射视差重投影已就位，补齐多趟方差引导漫反射 À-trous 后可根除低样本 GI 去遮挡斑块。

---

### 4.6 `render-effects`

- **本引擎手册**：[`../modules/render-effects.md`](../modules/render-effects.md)
- **UE 5.10 / 6.0 对标手册**：[`大气、体积雾云、毛发与水体`](./modules/atmosphere-volumetrics-hair-water.md) · [`Lumen`](./modules/lumen.md)

#### 现状与已有优势
- **源码定位**：[crates/render-effects/src/](../../crates/render-effects/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`lib.rs`、`reflections.rs`、`transmission.rs`、`particles.rs`）与 14 个 SPIR-V 目标，零 Vulkan/`ash` 依赖。
- **已达成里程碑**：`160×90×64` 对数深度 Froxel 体积雾（双高度指数雾 + 3D 低谷薄雾 + VSM/光追神光 + LightGrid + Beer-Lambert 解析积分）；SSR 二次步进 5 步二分 + Hybrid RT + 截断 GGX 锥 ReSTIR 镜面反射与能量守恒天空替换；精确 Snell/Fresnel/TIR 多界面电介质折射与吸收；物理天空/平流 4 切片云场/空中透视合成；$13^3$ 世界对齐 4 m 网格无状态 PCG 与 5×5 定点原子顺序无关粒子。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §5.2–§5.4 与 [`atmosphere-volumetrics-hair-water.md`](./modules/atmosphere-volumetrics-hair-water.md)）
1. **云层仍为 4 切片平流 2D 云场（由 `render-lighting` 环境端生成 `cloud_field.slang`）而非真 3D `VolumetricCloud`**：缺少行星曲率球壳步进、3D Worley/Perlin 侵蚀、双 Henyey-Greenstein 相函数（银边前向散射 + 后向柔光）、多散射级数近似、向地面/体积雾投射的动态云影图（Cloud Shadow Map）与 1/4 分辨率棋盘格时域重投影。
2. **体积雾缺少亚体素 Halton 抖动、跨帧 3D 时域重投影与 `TranslucencyGIVolume` 间接散射**：强逆光穿林丁达尔光柱下易出现 Froxel 切片条带闪烁。
3. **缺少独立物理 `SingleLayerWater` 通道**：当前水体仅在 `material_resolve.slang` 做 6 倍频波浪并复用通用 `transmission.slang`，缺少单趟水下深度 Beer-Lambert 吸收/散射、水底焦散、水深调制折射与独立水面反射/雾合成（对 `scene-kovir` 峡湾视觉上限影响极大）。
4. **完全缺失发丝级 `HairStrands` 管线（Marschner + Dual Scattering + DOM）**，且 GPU 粒子仍为无状态解析轨迹原型，缺乏状态缓冲仿真（速度/风场力/深度碰撞/软粒子）。

#### 具体改进方案
- **目标文件**：`shaders/volumetric_fog.slang`、`shaders/transmission.slang`、`shaders/particles.slang`，新增 `shaders/volumetric_cloud.slang`、`shaders/single_layer_water.slang`、`crates/render-effects/src/water.rs` 与 Phase C 的 `shaders/hair_strands.slang` + `crates/render-effects/src/hair.rs`。
- **【P0】体积雾时域重投影 + 真 3D `VolumetricCloud`**：
  - `volumetric_fog.slang` 引入 3D Halton 亚体素抖动 + `vol_fog_history` 3D 重投影（`alpha = 0.05..0.15` + 越界回退）并采样 `TranslucencyGIVolume`；
  - `volumetric_cloud.slang`（1/4 分辨率棋盘格重投影 + 256×256 云影图）采用双瓣 HG 相函数与 $N = 4$ 阶多散射级数：

$$\Phi_{\text{dual}}(\theta) = (1 - w)\,\Phi_{\text{HG}}(\theta, g_1) + w\,\Phi_{\text{HG}}(\theta, g_2), \qquad L_{\text{ms}} = \sum_{n=0}^{3} a^n \exp\!\left(-b^n \tau\right) \Phi_{\text{dual}}(\theta; c^n g)$$

- **【P0】物理 `SingleLayerWater` 通道**：读取不透明深度与预雾场景色 `SceneColorBeforeWater`，按水体穿越厚度 $d_w = z_{\text{bed}} - z_{\text{surf}}$ 计算吸收/散射/反射合成：

$$T_w = \exp\!\left(-(\boldsymbol{\sigma}_a + \boldsymbol{\sigma}_s)\,d_w\right), \qquad L_{\text{water}} = L_{\text{bed}} T_w + \frac{\boldsymbol{\sigma}_s}{\boldsymbol{\sigma}_a + \boldsymbol{\sigma}_s}(1 - T_w)\,L_{\text{in}} + F(\theta_v)\,L_{\text{refl}}$$

- **【P2】`HairStrands` 曲线毛发管线（Phase C）**：Mesh Shader 展开 B-Spline 发丝缎带写入专用 `HairVisBuffer`，结合 `Marschner`（$R/TT/TRT$）与深层体素透射率，支撑英雄长发与战马鬃毛。

#### 优先级评级
- **`P0`（核心短板）**：3D 体积云 + 云影、时域抗锯齿体积雾与物理 `SingleLayerWater` 直接决定 `scene-kovir` 北欧峡湾的视觉氛围天花板。

---

### 4.7 `render-post`

- **本引擎手册**：[`../modules/render-post.md`](../modules/render-post.md)
- **UE 5.10 / 6.0 对标手册**：[`PostProcess: TSR / 曝光 / ACES 2.0`](./modules/postprocess-tsr-aces2.md)

#### 现状与已有优势
- **源码定位**：[crates/render-post/src/](../../crates/render-post/src/)（`build.rs`、`pipelines.rs`、`reconstruct.rs`、`lib.rs`）与 8 个 SPIR-V 目标，零 Vulkan/`ash`/`render-ngx` 依赖。
- **已达成里程碑**：标准化 `ReconstructionGuides`（深度、反向运动矢量与 6 通道 RR 引导）；感知 GCS 空间（$c / (c + 0.17)$）3×3 相位高斯重构 + 5-tap Catmull-Rom + `fp16` 对比度记忆防闪烁 TAA（及外部重建统一调度与双线性回退）；64-bin 24-EV 截尾（10%/5%）自动曝光；6 级 13-tap Karis/Jimenez + 9-tap Dual-Kawase 物理辉光金字塔；Post-TAA 4 邻域 CAS 锐化 + ACES Filmic + sRGB 输出。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §6.1–§6.4 与 [`postprocess-tsr-aces2.md`](./modules/postprocess-tsr-aces2.md)）
1. **原生 TAA 仅工作在 1:1 分辨率且缺少历史复活（对标 `TSR`）**：非 NVIDIA 显卡上缺少内置 50%–75% 高质量时域超分（`TSR`），且缺 3×3 最近深度速度膨胀（`DilateVelocity`）、**历史复活（`History Resurrection`）**、摩尔纹检测、`DetectThinGeometry` + 去遮挡空域抗锯齿及四次多项式输入核。
2. **自动曝光为纯指数适应且缺少 32 层双边网格局部曝光（Local Exposure）**：在暗室望向雪山/强阳光或暗巷望向霓虹的极端光比下，难以兼顾高光不爆、暗部不死黑与局部微对比度。
3. **色调映射停留在 ACES 1.x 拟合且硬编码 sRGB 输出**：缺少 **`32³` 3D Color Grading + Tonemap LUT**、**ACES 2.0（Hellwig2022 CAM16 $JMh$ + Michaelis-Menten）**（解决高饱和霓虹蓝/火光橙偏色）以及对 `VulkanSwapchain` 已就绪的 **HDR10 ST2084（PQ） / scRGB** 输出支持。

#### 具体改进方案
- **目标文件**：`shaders/post_taa_aces.slang`、`shaders/auto_exposure.slang`、`shaders/camera_response.slang`、`crates/render-post/src/lib.rs`，新增 `shaders/tsr_*.slang`、`shaders/local_exposure_bilateral.slang`、`shaders/combine_lut_aces2.slang`。
- **【P1】原生轻量 `TSR` 4 阶段演进**：`DilateVelocity`（3×3 最近深度膨胀）→ `RejectAndResurrect`（历史拒绝 + 复活快照比对 + 细几何检测）→ `UpdateHistory`（输入 $\to$ 显示分辨率 5-tap Catmull-Rom + 四次多项式输入核 $W(x) = \operatorname{sat}(0.9 x^4 - 1.9 x^2 + 1 + w_{\min})$ + 负 Mip 偏置 $\log_2(f_{\text{res}})$）→ `SpatialAA`。
- **【P1】32 层双边网格局部曝光 + 混合线性/指数适应**（$|\Delta\text{EV}| > d_0$ 线性步进，阈值内指数收敛 $\log_2 E_t = \log_2 E_{t-1} + \Delta\text{EV}(1 - 2^{-\Delta t \cdot v})$）。
- **【P1】`32³` 3D LUT + ACES 2.0 + 真 HDR10/scRGB 输出**：每帧（或参数变更时）烘焙 Hellwig2022 CAM16 $JMh$ + Michaelis-Menten + 360 槽色相边界压缩至 3D LUT：

$$c' = \frac{400\,\operatorname{sign}(c)\,(F_L |c|/100)^{0.42}}{27.13 + (F_L |c|/100)^{0.42}}, \qquad f(x) = m_2\!\left(\frac{\max(0, x)}{x + s_2}\right)^{g}, \qquad Y_{\text{out}} = n_r\frac{f^2}{f + t_1}$$

  `cs_tonemap` 仅执行一次硬件三线性查表并按 `SwapchainColorSpace` 输出 sRGB / HDR10 ST2084 / scRGB。

#### 优先级评级
- **`P1`（显著提质提效）**：ACES 2.0 3D LUT、局部曝光与原生 TSR 风险低且肉眼观感提升最直观。

---

### 4.8 `render-ngx`

- **本引擎手册**：[`../modules/render-ngx.md`](../modules/render-ngx.md)
- **UE 5.10 / 6.0 对标手册**：[`PostProcess / TSR`](./modules/postprocess-tsr-aces2.md) · [`RHI Core`](./modules/rhi-core.md)

#### 现状与已有优势
- **源码定位**：[crates/render-ngx/](../../crates/render-ngx/)（`src/{lib,native}.rs`、`src/bridge.cpp`、`build.rs`、`setup.ps1`）。
- **已达成里程碑**：默认零 SDK/`ash`/C++ 耦合的插件典范；可选 `sdk` 特性 + `#[cfg(has_ngx)]` 封装 C++17 C-ABI（`Image` 32 B / `Frame` 464 B）；支持 DLAA / DLSS-SR / DLSS-RR（Preset E）、32 相位 Halton 抖动与 Mip 梯度补偿、RAII `wait_idle` 销毁以及三级零黑屏原生回退。

#### 对标 UE 5.10 / 6.0 的具体差距与改进方案
1. **平台与厂商覆盖扩展**：[build.rs](../../crates/render-ngx/build.rs) 当前锁定 `x86_64-pc-windows-msvc`，后续可扩展 Linux Vulkan NGX，并按相同 `ReconstructionProvider` 零侵入契约新增同级 `crates/render-fsr`（AMD FSR 3.1）/ `crates/render-xess`（Intel XeSS）插件。
2. **动态分辨率缩放（DRS）闭环**：在 `engine-render-core::reconstruction` 增加 `DynamicScalePolicy`，向 `nre_ngx_record` 透传当帧有效 `RenderSubrectDimensions`，结合 `GpuFrame` 滑动窗口耗时在 55%–100% 之间平滑微调渲染比例死锁目标帧率。

#### 优先级评级
- **`P2`（前瞻演进）**：现有 `render-ngx` 质量极高，搭配 Phase B 原生 TSR 即可覆盖全厂商，DRS 与 FSR/Linux 插件置于 Phase C。

---

## 5. Layer 4 · 引擎总装编排与非阻塞 Studio UI 层（2 个 Crate）

### 5.1 `engine-runtime`

- **本引擎手册**：[`../modules/engine-runtime.md`](../modules/engine-runtime.md)
- **UE 5.10 / 6.0 对标手册**：[`MassCrowd & ZoneGraph`](./modules/mass-crowd-zonegraph.md) · [`StateStream`](./modules/statestream.md) · [`WorldPartition`](./modules/world-partition-hlod.md) · [`UAF Runtime`](./modules/uaf-runtime.md)

#### 现状与已有优势
- **源码定位**：[crates/engine-runtime/src/](../../crates/engine-runtime/src/)（`runtime/{types,frame,graph/*,physics,movement/*,animation/*,inspection}.rs`、`physical.rs`、`simulation/{agents,bodies}.rs`、`render_systems.rs`、`render_thread.rs`、`scene/*`、`camera.rs`、`controls.rs`、`tests/module_boundaries.rs`）。
- **已达成里程碑**（经 `68121c3` 精简重构，已彻底移除遗留业务态 `RotationMotor` 与 `RespawnPolicy`，保持运行时纯粹机制化）：
  1. **五线程 + 双隔离工作池帧重叠**：GT / RT / RHI / `PhysicsThread` / `IoPool` + `engine-game-worker`（2–8 线程）与 `engine-render-worker`（2–6 线程）物理隔离，稳态达成 $GT(N+1) \parallel RT(N) \parallel RHI(N) \parallel GPU(N-1)$；
  2. **25 节点声明式 `WorldSystemGraph` + `WaveCost` 自适应并行准入**：统一编排引擎阶段、ECS 阶段、UE6 `TickGroup` UAF 事件与场景系统；
  3. **四级活动集、250 桶 MassLOD 与动画零拷贝优化**：稀疏睡眠网格 + 250 桶 MassLOD 调度 `active/reduced/background/dormant` 四级 `AgentSets`；屏幕投影高度双滞回（42/48 px、16/20 px）远距降频 + `RigConsumers` 需求驱动骨骼 LOD + `PosePublication` 休眠调色板零拷贝复用 + 帧 $N-1$ 根一致性 `PhysicalPose`；
  4. **唯一默认渲染装配与 CI 守卫**：`default_render_systems()` 装配全部 7 个核心 `render-*` 包；`tests/module_boundaries.rs` 离线锁版本守护全工作区 6 条单向依赖红线。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §4.3–§4.4 与 [`mass-crowd-zonegraph.md`](./modules/mass-crowd-zonegraph.md)）
1. **缺少 `MassCrowd` CPA 预测避让、`ZoneGraph` 贝塞尔车道与 `SmartObjects` 交互槽**：`AgentSets` 已接入 250 桶 MassLOD，但 NPC 移动仍依赖场景路点往返巡游（无彼此预测避让，高密 300+ 集市人群会互相穿模，且缺乏自然车道转向与摊位/铁匠铺/酒馆等环境行为交互）。
2. **缺少开发期 Shader / 材质 / UAF 图实时热重载闭环**：当前 `UiCommand::ReloadShaders` 已打通运行时管线与 RDG 刷新信号，但尚缺后台文件监听器异步重编单个 `.slang` 并经 `DeferredDeletionQueue` 热替换 `PipelineRegistry`。
3. **缺少 `ClothSimulation` 绑定与统一动画/物理冲量事件总线**。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-runtime/src/crowd/{avoidance,zone_graph,smart_objects}.rs`、`crates/engine-runtime/src/hot_reload.rs`，扩展 `simulation/agents.rs` 与 `runtime/graph.rs`。
- **【P0】`MassCrowd` CPA 预测避让 + `ZoneGraph` + `SmartObjects`**：在 `NpcMover` 前新增并行 `CrowdSteering` 波次，复用 `engine-world::SpatialHashGrid` 查询邻近角色，计算最近接近时间（CPA）预测避让力 + 平方分离力 + 幽灵站立避让：

$$t_{\text{CPA}} = \operatorname{clamp}\!\left(-\frac{\Delta\mathbf{p}\cdot\Delta\mathbf{v}}{\max(\|\Delta\mathbf{v}\|^2, \epsilon)},\; 0,\; T_{\text{horizon}}\right), \qquad \mathbf{d}_{\text{CPA}} = \Delta\mathbf{p} + t_{\text{CPA}}\,\Delta\mathbf{v}$$

$$\mathbf{F}_{\text{avoid}} = w_{\text{avoid}}\,\left(1 - \frac{t_{\text{CPA}}}{T_{\text{horizon}}}\right) \max\!\left(0,\, r_i + r_j + m - \|\mathbf{d}_{\text{CPA}}\|\right) \frac{\mathbf{d}_{\text{CPA}}}{\max(\|\mathbf{d}_{\text{CPA}}\|, \epsilon)}$$

  配合 `ZoneGraph` 三次贝塞尔车道/交叉口与原子占用 `SmartObjectRegistry`，驱动 300–1,000+ 有机城镇居民生态（并响应 `KelpieRider` 战马靠近时的主动让路避让）。
- **【P1】后台文件监听热重载与 `ClothSimulation` 接线**：在 `PhysicalPose` 旁挂载布料顶点缓冲提交，打通 `UafModule` 脚步/物理冲量事件流。

#### 优先级评级
- **`P0`（核心短板）**：CPA 预测避让 + `ZoneGraph` + `SmartObjects` 是将 `scene-kovir` Valdrest 集市（64 人）与 `scene-afterlight`（48 人）推向 300–1,000+ 有机鲜活城镇生态的最后一块核心拼图。

---

### 5.2 `engine-ui`

- **本引擎手册**：[`../modules/engine-ui.md`](../modules/engine-ui.md)
- **UE 5.10 / 6.0 对标手册**：[`Core` 并发追踪](./modules/core-concurrency-memory.md) · [`RenderCore` / RDG](./modules/rendercore-rdg.md)

#### 现状与已有优势（✅ 核心 P1 面板与时间轴已落地）
- **源码定位**：[crates/engine-ui/src/](../../crates/engine-ui/src/)（`lib.rs`、`viewport.rs`、`studio.rs`、`studio/{controls,environment,gpu,partition,timeline}.rs`）。
- **已达成里程碑**：
  1. `gpui =0.2.2` 主线程零阻塞宿主 + CI 严格白名单（生产依赖**唯一允许**的内部引擎包为 `engine-telemetry`）；
  2. Win32 `WS_POPUP` + `MA_NOACTIVATE` 防抢焦视口 + DPI 归一化鼠标捕获与失焦拖拽取消；
  3. **`✅ P1 已落地五合一内置 Studio 检视器`**：
     - **Chunks**：`abs_diff` 稀疏负坐标防溢出 2D 分区地图 + $O(M)$ Top-120 分区列表 + Persistent 层与单实体检视；
     - **Controls**：SVT/灯光/NPC/物理/RDG 汇总、巡游/自由切换与阴影/降噪/TAA/昼夜开关；
     - **Look-Dev（`studio/environment.rs`）**：时间 + 4 预设、曝光 EV、雾密度、云覆盖、风强、8 档 `DebugViewMode`、`ReloadShaders` 与视口平台诊断；
     - **GPU（`studio/gpu.rs`）**：按需启停 12 帧硬件时间戳采样、`Isolated/Overlap` 切换、Freeze 冻结、`uniform_list` 虚拟滚动 Pass 列表与 14 类 `MemoryClass` 显存表；
     - **Timeline（`studio/timeline.rs`）**：120 帧滚动历史（视窗渲染最近 60 根柱状波形）、`> 2x avg` 卡顿告警横幅、RDG 瞬态显存物理/节省占比双色条与 Sync2 屏障折叠统计；
  4. 开放 `PanelId` + `StudioPanel` 插件注册接口。

#### 对标 UE 5.10 / 6.0 的剩余差距与改进方案
1. **缺少 3D 视口实体拾取与变换 Gizmo**：当前已具备只读实体属性卡片与全套 Look-Dev 调参，后续可经 `UiCommand` 补充屏幕坐标射线拾取请求与 TRS 3D 变换操纵杆，支持编辑器内直接摆放灯光/道具。
2. **Linux（Wayland / X11）与 macOS（AppKit Metal）原生视口嵌入**：目前非 Windows 平台为 `HeadlessViewport` 回退，需补齐跨平台原生子视图嵌入以完善多平台开发体验。

#### 优先级评级与落地状态
- **`P2（P1 已落地）**：**Look-Dev、GPU 按需剖析与 120 帧 Timeline/RDG/Sync2 可视化五大面板均已交付**，3D Gizmo 与 Linux/macOS 原生视口归入 Phase C 编辑器演进。

---

## 6. Layer 5 · 场景内容包与顶层应用宿主层（3 个 Crate）

### 6.1 `scene-afterlight`

- **本引擎手册**：[`../modules/scene-afterlight.md`](../modules/scene-afterlight.md)
- **UE 5.10 / 6.0 对标手册**：[`WorldPartition & HLOD`](./modules/world-partition-hlod.md) · [`MassCrowd`](./modules/mass-crowd-zonegraph.md) · [`MegaLights`](./modules/megalights.md)

#### 现状与已有优势
- **源码定位**：[scenes/afterlight/](../../scenes/afterlight/)（`scene.json`、`src/{lib,library,sky,dispatch,dispatch/review}.rs`、`blender/build.py`、`cameras/*.json`、`review/build.py`）。
- **已达成里程碑**：旗舰级赛博港湾城市场景压测标杆——17 GLB / 84 唯一模型 / 4,748,726 唯一三角 / **175,481 实例（14.43 亿源三角）** / **13,992 局部灯** / 2,390 个 48 m 分区 / 3 级 HLOD / 高空 310→716 m 地平线扩展 / 解析无漂移高架穿梭列车 / 48 名 7 部件 Pico NPC 与确定性 Tick `Performer` 审查；**RTX 5070 实测 92.2 FPS / 10.84 ms，Sync2 `386 -> 195`（-49.5%），`faults: 0`**。

#### 剩余演进方向与优先级
- 保持 `scene-afterlight` 作为硬表面、海量实例与万级局部灯的黄金回归基线；待 Phase A.2 `CrowdSteering` + `ZoneGraph` 落地后在 [dispatch.rs](../../scenes/afterlight/src/dispatch.rs) 接入支持 `--npcs 300` 城市高峰人群压测。
- **优先级评级**：**`P2`（前瞻演进）**。

---

### 6.2 `scene-kovir`（新增第 26 个 Crate · Valdrest Fjord 自然生态与双骨架示范场景）

- **本引擎手册**：[`../modules/scene-kovir.md`](../modules/scene-kovir.md)
- **UE 5.10 / 6.0 对标手册**：[`Nanite`](./modules/nanite.md) · [`PCG`](./modules/pcg.md) · [`大气、体积雾云、毛发与水体`](./modules/atmosphere-volumetrics-hair-water.md) · [`UAF Runtime`](./modules/uaf-runtime.md)

#### 现状与已有优势
- **源码定位**：[scenes/kovir/](../../scenes/kovir/)（`scene.json`、`src/{lib,library,actors,sky}.rs`、`blender/build.py`、`assets/kovir/inventory.csv`）。
- **已达成里程碑**（与 `scene-afterlight` 精准互补，灵感源自 *The Witcher 4* UE 5.6 技术演示）：
  1. **高纬度北欧峡湾与中世纪海港全流程管线**：Blender 5.3.1 离线生成 11 GLB 原型库 / 76 唯一模型 / 188,706 唯一三角，经 8 组递归装配体展开为 **2,210 实例（4.64M 源三角）**、34 盏火盆/铁匠炉局部灯、21 个 48 m 空间分区、3 级 HLOD 与 420→820 m 高空峡湾地平线扩展；
  2. **1,393 株 12 骨层次化风动 + SGGX 体素植被**：全场景针叶松林与灌木共享 32 组空间去同步 12 骨风场变体（仅 24 KiB/帧槽，零 WPO、精确双帧骨骼速度矢量），远景无缝退化至各向异性 SGGX 体素表达，彻底消除针叶 Alpha-Test 闪烁；
  3. **65 名双骨架异构 UAF 角色并跑**：同一场景同时运行 1 名 26 骨骑乘战马的主角 **`KelpieRider`**（按坐标 $z = -20\text{ m}$ 自动在林间 `gallop` 与集市 `trot`/`idle` 间切换）与 64 名 13 骨 **`NordicVillager`/`NordicMerchant`** 村民商贩（黄金比例相位分布），验证 `RigCache`/`RigConsumers` 跨骨架隔离与按需骨骼 LOD；
  4. **4 层三平面山地、18–36 m 高程积雪与五幕 90 s 巡游**：配置 `GpuWorldSurfaceParams`（三平面玄武岩峭壁 + 苔藓松针土 + 高程积雪 + 海岸微湿）与 14 m 峡湾谷雾低斜阳丁达尔神光；**RTX 5070 实测 126.5 FPS / 7.90 ms，Sync2 `345 -> 181`（-47.5%），`faults: 0`**。

#### 对标《巫师 4》UE 5.6 演示的差距与下一步演进（对照 [06 巫师4可行性与场景蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)）
1. **自然地貌与微几何密度待二次跃升**：当前 188,706 唯一三角、2,210 实例为首期高速闭环基线（126.5 FPS 留有充足 GPU 预算余量），待 Phase A.2/B 引擎特性到位后，需接入 **GPU 自适应细分置换**（雪地马蹄车辙、玄武岩峭壁微轮廓）、**`RuntimeVirtualTexture`** 多层地表/路网融合以及 **`engine-procgen::HiGenScheduler`** 动态生成万级林下灌木/碎石 `FastGeoPage`。
2. **大气水体与角色细节升级**：待 `render-effects` 3D `VolumetricCloud` + 物理 `SingleLayerWater` 峡湾水体、`engine-physics` XPBD 披风布料、`engine-uaf` `RigStack` 四足战马坡地贴合 + `HairStrands` 鬃毛长发以及 `engine-runtime` `MassCrowd` + `SmartObjects` 落地后，将 Valdrest 集市从 64 人扩容至 **300+ 有机避让与交互摊位人群**。

#### 具体改进方案
- **目标文件**：`scenes/kovir/src/{library,actors,sky}.rs`、`scenes/kovir/blender/`。
- 分阶段作为全部 Phase A.2 / B / C 新特性的第一验收试验场：先接 `HiGenScheduler` + 置换岩崖/雪地 + 3D 云与 `SingleLayerWater` 峡湾，再接 `MassCrowd` 300 人集市、XPBD 披风与四足 `RigStack`。

#### 优先级评级
- **`P1`（显著提质提效）**：作为全引擎自然生态、角色物理、植被与氛围渲染的综合验收旗舰场景，持续随引擎 Phase A.2–C 迭代升级。

---

### 6.3 `citadel-studio`

- **本引擎手册**：[`../modules/citadel-studio.md`](../modules/citadel-studio.md)
- **UE 5.10 / 6.0 对标手册**：[`RenderCore` / RDG](./modules/rendercore-rdg.md) · [`PostProcess / TSR`](./modules/postprocess-tsr-aces2.md) · [`VulkanRHI`](./modules/vulkan-rhi.md)

#### 现状与已有优势
- **源码定位**：[apps/citadel-studio/src/](../../apps/citadel-studio/src/)（`main.rs`、`cli.rs`、`cli/tests.rs`、`packages.rs`、`camera.rs`、`interactive.rs`、`benchmark.rs`、`benchmark/{stats,report}.rs`、`capture.rs`、`capture/{audit,tests/*}.rs`、`video.rs`、`bake.rs`、`graphs.rs`、`gpu_report.rs`、`memory_report.rs`、`stream_report.rs`）。
- **已达成里程碑**（经 `68121c3` 将 `benchmark.rs` 拆分为 `stats.rs`/`report.rs` 并补全 50+ CLI 强校验单测）：全工作区唯一 Composition Root，同时注册 `scene-afterlight` 与 `scene-kovir` 并以 `--features dlss` 零侵入注入 `render-ngx`；10 种工程 CLI 模式涵盖交互式 GPUI Studio、10 帧预热零回读 P95 基准（精确帧号对齐与 Sync2/Hi-Z/VSM/WC 全指标汇报）、流式收敛静帧与恒定空间三帧 Rec.709 亮度反转 `--flicker-audit`、零外部依赖 OpenH264 + ISO-BMFF MP4 录制、CPU+GPU+RHI `systems.html` 导出、跨场景去重并行 `.ndag`/`.vtex` 烘焙、`.wcell`/`static.rpack` 打包，以及全模式 `--trace` / `--validate-resources` 审计。

#### 对标 UE 5.10 / 6.0 的剩余差距与改进方案
1. **自动化感知图像回归门禁（FLIP / SSIM）**：在 `capture/audit.rs` 与 `cli.rs` 新增 `--compare-baseline <dir>`，纯 Rust 计算逐通道 sRGB/Lab 误差与局部 SSIM，超阈输出热力图并以非零码退出，接入 CI 视觉回归。
2. **`--watch-shaders` 实时热重载监听与多后端矩阵基准**：在 `interactive.rs` 挂载文件监听驱动着色器热更，并支持一键自动化跑完 `KHR-RT vs NV-CLAS vs VSM` 与 `TSR vs DLSS-RR` 的帧耗/VRAM 对比表。

#### 优先级评级
- **`P2`（前瞻演进）**：现有工程诊断工具链已高度成熟，感知回归比对与热重载监听将随 Phase B/C 自然补齐。

---

## 7. 分阶段实施路线图与跨模块依赖图

基于当前 **26 个 Crate** 的真实完成度与上下游依赖关系，按 **Phase A.1（已完成）→ Phase A.2（剩余 P0 清零）→ Phase B（高 ROI P1 跃迁）→ Phase C（UE 6.0 前沿终极演进）** 推进，每一阶段均绑定明确的可量化实机门禁：

### Phase A.1 · 全厂商光追解耦、空间流送与自然演示闭环（✅ 已完成并实机验收）

- **已交付核心里程碑**：
  1. `engine-rhi` + `engine-rhi-vulkan` + `engine-render-core`：4 级 `RayTracingTier` + 跨厂商 `KhrRayTracingDevice`/`KhrBlas`/`KhrBlasPool` 彻底解耦 NV CLAS + `FarFieldTlas`（180–220 m）；`SpatialHashSceneIndex` 8×8×8 空间哈希多视图粗剔除；Sync2 全局内存屏障折叠（**-47.5% ~ -49.5%**）；4 条时间线（含 `fork_timeline`）与四阶段 RDG（两趟 Fork/Join + 双管线瞬态别名省 **`42.09 MiB`** + `MergeRenderPasses`）；`RuntimeVirtualTexture` 框架；
  2. `engine-world` + `engine-procgen`：P0–P2 全量落地（`.wcell` v3 `FastGeoPage`、250 桶 `LodBucketScheduler`、HLOD 5 帧 GPU 驻留门控、2D/3D `LHGrid` & `SpatialHashGrid`、`DataLayerManager`、`WorldPersistenceStore`、CoW `StateStream`；$O(1)$ 跨层泊松 + `HiGenScheduler`）；
  3. `engine-ui` + `engine-telemetry` + `scene-kovir`：五合一 Studio 检视器（含 Look-Dev、GPU 12 帧按需、120 帧 Timeline 波形与 RDG/Sync2 可视化）；第 26 个 Crate `scene-kovir`（1,393 株 12 骨风动+SGGX 植被 + 65 名双骨架 UAF 角色）落地；全工作区模块化清理。
- **已达成实机验证基线（RTX 5070 · 1280×720）**：`scene-afterlight` **92.2 FPS / 10.84 ms**、`scene-kovir` **126.5 FPS / 7.90 ms**，双场景 `ResourceValidation` **`faults: 0`**，CI 6 条边界守卫全绿。

### Phase A.2 · 剩余 P0 短板清零：微几何置换、布料物理、3D 云水与大规模有机人群

- **核心目标**：打通全部剩余 **`P0`** 核心能力，把 `scene-kovir` 的自然地貌、峡湾大气水体与 Valdrest 集市人群推向次世代 RPG 水准。
- **关键交付物**：
  1. `engine-assets` + `render-geometry`：`.ndag` v13 位移法线锥与 16 骨紧致节点边界 + GPU 自适应细分置换（`TessellationTable` / 6 级 `cluster_split` + Nießner-Loop 位移锥 / `cluster_dice_rast`）；
  2. `engine-physics` + `engine-runtime`：`ChaosCloth` XPBD 织物+气动解算器 + `PhysicsControlDrive`（$\omega_n, \zeta$）主动布娃娃 PD + `MassCrowd` CPA 预测避让 + `ZoneGraph` 贝塞尔车道 + `SmartObjects`；
  3. `render-effects` + `scene-kovir`：真 3D 双 HG 多散射 `VolumetricCloud`（含云影图）、Halton 时域重投影 `VolumetricFog`、物理 `SingleLayerWater` 峡湾水体，以及 `scene-kovir` 接入 `HiGenScheduler` 林下地被与 300+ 有机集市人群。
- **量化验收门禁**：100k+ 3D 植被与置换地表在 1440p 下 `render-geometry` ≤ 3.5 ms；300 NPC 城镇高峰无穿模、GT 帧耗 ≤ 5.0 ms；英雄披风 60 Hz 稳定无穿透且 `PhysicsThread` ≤ 2.5 ms。

### Phase B · 物理材质、光照精修、原生 TSR + ACES 2.0 与异步计算吞吐跃迁（高 ROI `P1`）

- **核心目标**：全面拉齐 UE 5.10 旗舰画质与全厂商超分体验，并借助 GPU-Driven 粗剔除、AsyncCompute 卸载与着色器特化常量回收 1.5–3.0 ms GPU 预算。
- **关键交付物**：
  1. `render-post`：原生跨厂商 `TSR`（50%–75% 超分 + 速度膨胀 + 历史复活 + 薄几何检测）、32 层双边网格局部曝光、`32³` 3D LUT **ACES 2.0**（Hellwig2022 + Michaelis-Menten）与真 HDR10 ST2084 / scRGB 输出；
  2. `render-material` + `render-lighting` + `render-denoise`：64-bit `surface_buf`（16-bit 材质槽）+ Substrate 多散射/Burley MFP SSS/Sheen LTC Fuzz + 8×8 Tile 分类；32-bit 位掩码 `ShortRangeAO/GI` + ScreenProbe 重要性细分 + 6 级 `RadianceCache` 雅可比 + `TranslucencyGIVolume` + MegaLights 4-Rooks/三级级联/SSS 反向射线；多趟方差引导 À-trous（`1/2/4`）+ HitT 阴影重投影 + DPV FP16；
  3. `render-shadow` + `engine-render-core` + `engine-shader-build`：大容量静态真缓存 VSM + 局部光 VSM + Wave-Uniform 单页 PCSS + 剥离 `engine-rhi-vulkan` 依赖；`SpatialHashSceneIndex` GPU-Driven 间接消费、RVT GPU 页烘焙 + BC 压缩、多 Pass `AsyncCompute` 卸载；`.shader-cache/` 内容哈希缓存与 SPIR-V 特化常量代码生成；
  4. `engine-core` + `engine-jobs` + `engine-mover` + `engine-uaf` + `engine-runtime`：统一 `WorldTilePos`、`FrameBumpArena`、无锁 `TaskPipe`、双墙折缝 + 残余时间片、精确五次多项式惯性化 + 阻尼 `DeadBlending` + 资产化 `RigStack`（四足坐骑地形贴合），以及开发期 Shader/资产热重载闭环。
- **量化验收门禁**：1440p 原生 TSR 67% 渲染比例画质逼近原生且总帧耗 ≤ 14.5 ms（稳定 ≥ 60 FPS）；高反差室内外光比与霓虹夜景无 ACES 1.x 色相偏移；`--flicker-audit` 三帧亮度反转像素率 < 0.15%。

### Phase C · UE 6.0 `LumenPT`、发丝毛发、神经形变与前沿 RHI 终极演进（`P2` 次世代前沿）

- **核心目标**：全面对标 UE 6.0 旗舰路线，面向 RTX 50 / RDNA 4+ 解锁 1-spp 全路径追踪与电影级角色细节。
- **关键交付物**：
  1. `engine-rhi` + `engine-rhi-vulkan` + `render-lighting`：`VK_KHR_ray_tracing_pipeline` SBT + 跨厂商 SER 完整派发 + **`[UE6]` `LumenPT` 1-spp 统一路径追踪**（直接复用 `world_cache`）；`VK_EXT_descriptor_buffer`/`heap`（256 B Push）+ `VK_EXT_shader_object` + 独立 Interrupt Thread；
  2. `render-effects` + `engine-assets` + `engine-uaf` + `engine-physics`：**`HairStrands`** B-Spline 曲线光栅 + Marschner 双散射 + DOM、**`MLDeformer`** GPU 神经形变、`ChaosFlesh` 四面体软体与 `ChaosMover` PT 内联回滚；
  3. `render-ngx` + `engine-ui` + `engine-telemetry` + `citadel-studio`：DRS 动态分辨率闭环 + 可选 `render-fsr`/`render-xess`；3D 变换 Gizmo + Linux/macOS 原生视口；FLIP/SSIM 自动化视觉回归 CI 与实时火焰图遥测流。

### 跨模块依赖演进路线图

```mermaid
flowchart LR
  subgraph PA1["Phase A.1 · 已完成基石 (RTX 5070 实机 0 故障)"]
    D1["engine-rhi / engine-rhi-vulkan\n标准 KHR 光追解耦 + Sync2 折叠 -49%\n4 时间线 + SER 探测 + 特化常量"]
    D2["engine-render-core\n8x8x8 空间哈希 + KhrBlasPool/FarFieldTlas\n四阶段 RDG (省 42.09 MiB) + RVT 框架"]
    D3["engine-world + engine-procgen\nP0-P2 全量 (FastGeo/MassLOD/StateStream)\nO(1) 泊松 + HiGenScheduler"]
    D4["engine-ui + engine-telemetry + scene-kovir\n五合一 Studio + 120 帧 Timeline\nValdrest Fjord (1393 风动树 / 65 双骨架 UAF)"]
  end

  subgraph PA2["Phase A.2 · 剩余 P0 清零"]
    A1["engine-assets + render-geometry\n.ndag v13 位移锥 + 16 骨边界\nGPU 自适应细分置换"]
    A2["engine-physics + engine-runtime\nXPBD ClothSolver + PhysicsControl\nMassCrowd CPA + ZoneGraph + SmartObjects"]
    A3["render-effects + scene-kovir\n3D VolumetricCloud + 时域体积雾\nSingleLayerWater + HiGen 林下地被"]
  end

  subgraph PB["Phase B · 高 ROI P1 画质与吞吐跃迁"]
    B1["engine-shader-build + engine-render-core\n内容哈希缓存 + 特化常量反射\nGPU 粗剔除 + RVT 烘焙 + AsyncCompute"]
    B2["render-shadow + render-material\n大容量静态真缓存 VSM + 局部光 VSM\n16b 材质槽 + Substrate 多散射/SSS/Fuzz"]
    B3["render-lighting + render-denoise\n32b ShortRangeGI + MegaLights 级联/4-Rooks\n多趟方差 À-trous + HitT 重投影"]
    B4["render-post\n原生 TSR (历史复活) + 双边局部曝光\n32^3 3D LUT ACES 2.0 + HDR10/scRGB"]
    B5["engine-core / jobs / mover / uaf / runtime\nWorldTilePos + TaskPipe + 双墙折缝\n五次惯性化 + RigStack 四足 + 热重载"]
  end

  subgraph PC["Phase C · UE 6.0 前沿终极演进"]
    C1["engine-rhi / engine-rhi-vulkan\nRT Pipeline SBT + SER 派发\nDescriptorBuffer + ShaderObject"]
    C2["render-lighting\nUE 6.0 LumenPT 1-spp 统一路径追踪"]
    C3["render-effects + engine-uaf + engine-physics\nHairStrands Marschner + MLDeformer\nChaosFlesh + ChaosMover PT 内联"]
    C4["render-ngx + engine-ui + citadel-studio\nDRS + FSR/XeSS + 3D Gizmo/Linux 视口\nFLIP/SSIM 视觉回归 CI"]
  end

  D1 --> D2
  D2 --> B1
  D2 --> A1
  D3 --> A2
  D3 --> A3
  D4 --> A3
  A1 --> B2
  A1 --> A3
  A2 --> B5
  A3 --> B3
  A3 --> B4
  B1 --> B2
  B1 --> B3
  B2 --> B3
  B3 --> B4
  D1 --> C1
  B1 --> C1
  B3 --> C2
  C1 --> C2
  A2 --> C3
  B5 --> C3
  B4 --> C4
  D4 --> C4
```

---

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01](01-core-world-streaming-crowd.md) · [02](02-physics-mover-uaf.md) · [03](03-geometry-material-shadow-rhi.md) · [04](04-lighting-lumen-lumenpt-megalights-post.md) · [06 巫师4可行性](06-witcher4-demo-feasibility-and-scene-plan.md)
