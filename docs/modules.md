# 全部 26 个 Workspace 模块总索引

> 本文档是 `NewRustEngine` 全部 **26 个 Cargo Workspace 成员（6 个架构层级）** 的权威主索引。每一项均对照根清单 [`Cargo.toml`](../Cargo.toml)、CI 依赖守卫 [`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 以及 26 份逐模块深度技术文档核验。

[返回文档中心](./README.md) · [引擎全景架构](./architecture.md) · [模块边界与 CI 守卫](./module-boundaries.md) · [基础设施深度文档](./infrastructure.md)

---

## 工作区全局规模一览

| 统计维度 | 当前真实规模 | 说明 |
| :--- | :---: | :--- |
| **Workspace Crate 总数** | **26** | 15 个 `engine-*` + 8 个 `render-*` + 2 个 `scene-*` + 1 个顶层应用 `citadel-studio` |
| **架构分层数** | **6 层** | Layer 0（基础）→ Layer 1（资产与仿真）→ Layer 2（RHI 与渲染内核）→ Layer 3（渲染特性包）→ Layer 4（编排与 UI）→ Layer 5（场景与宿主） |
| **去中心化 Slang 着色器编译** | **8 包 · 143 个 SPIR-V 1.6 目标** | 共享 162 个 `shaders/*.slang` 源文件，经 `engine-shader-build` 传递依赖监听按包并行增量编译 |
| **CI 强制单向边界审计** | **6 条静态硬红线** | 由 `cargo test -p engine-runtime --test module_boundaries` 基于 `cargo metadata` 在离线锁版本状态下全量验证 |

```mermaid
flowchart LR
    L0["Layer 0 · 基础与构建 (4 Crates)"]
    L1["Layer 1 · 资产与世界仿真 (6 Crates)"]
    L2["Layer 2 · RHI 与渲染内核 (3 Crates)"]
    L3["Layer 3 · 渲染特性包 (8 Crates)"]
    L4["Layer 4 · 编排与非阻塞 UI (2 Crates)"]
    L5["Layer 5 · 场景包与宿主应用 (3 Crates)"]

    L0 --> L1 --> L2 --> L3 --> L4 --> L5
    L0 --> L2
    L0 --> L4
    L1 --> L4
```

---

## Layer 0 · 核心原语、并发、遥测与着色器构建基础层（4 Crates）

该层不依赖任何高层仿真、渲染或场景逻辑，为全引擎提供零分配内存池、确定性时钟、拓扑图调度、工作窃取与无锁通信原语、后端无关显存/性能遥测及构建期着色器编译工具。详见跨模块专题综述 [基础设施与并发原语](./infrastructure.md)。

| Crate | 物理路径 | 核心职责 | 关键算法与数据结构 | CI 依赖边界 | 详细文档 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`engine-core`** | [`crates/engine-core/`](../crates/engine-core/Cargo.toml) | 全引擎最底层根原语、64 KiB 块内存池、固定时钟、通用 DAG 系统图、运动解耦契约与有界追踪 | 64-bit 代次 `EntityId`；FNV-1a & `splitmix64`；128-bit `EntityTags`（`TagRegistry` 88 自定义位）；64 B 对齐 `WorldMemoryArena`；60 Hz 双精度防漂移 `EngineClock`；保序 Kahn + 最小环 + RAW/WAW/WAR `SystemGraph<T>`；`DVec3` `TraversalMotion`/`MotionProgram`；线程弱引用有界 Chrome `Trace` | 零 workspace 内部依赖；禁 `scene-*` | [engine-core.md](./modules/engine-core.md) |
| **`engine-jobs`** | [`crates/engine-jobs/`](../crates/engine-jobs/Cargo.toml) | 隔离作用域工作窃取池、Wait-Free 三缓冲与多车道防饥饿阻塞 IO 池 | 独立 Rayon `WorkerPool` + 零分配二分稀疏遍历 `for_each_selected_mut`；单字节 `AtomicU8 (AcqRel)` 3 槽 `TripleBuffer`；256 槽老化优先级队列（$\text{score} = p + 1024\cdot\text{age}$，至多 64 轮防饿死）+ 单次原子结算 `Permit` + 16 槽代次感知句柄缓存 `IoPool` | 仅依赖 `engine-core`；禁高层与 `scene-*` | [engine-jobs.md](./modules/engine-jobs.md) |
| **`engine-telemetry`** | [`crates/engine-telemetry/`](../crates/engine-telemetry/Cargo.toml) | 后端无关 GPU 剖析模型、14 类显存账本与无锁 Studio 桥接契约 | 默认零依赖 `GpuFrame` / `MemoryClass(14)` / `u128` 交叉乘双仪表滞回 `MemoryPressure`（`90%/85%`、`97%/92%`）；`bridge` feature 下提供 `UiBridge`（双无界 MPSC + `TripleBuffer`）、`TypeId+Any` 开放 `UiCommand`/`TelemetrySections` 与 120 帧 `P99` / $>2\times\text{avg}$ 卡顿检测器 | **CI 白名单**：仅允许依赖 `engine-core`、`engine-jobs`；禁 `render-*`/`scene-*` 与其他 `engine-*` | [engine-telemetry.md](./modules/engine-telemetry.md) |
| **`engine-shader-build`** | [`crates/engine-shader-build/`](../crates/engine-shader-build/Cargo.toml) | 构建期去中心化 Slang→SPIR-V 1.6 编译驱动与 ABI 生成器 | 零第三方依赖；`#[path]` 复用 `layout.rs` 生成 `engine_layout.slang`；`#include`/`import` 传递依赖图 DFS 监听 + Windows `\\?\` 剥离；`clamp(NUM_JOBS, 1, 6)` 跨步并发 `slangc`；双趟 $O(M)$ SPIR-V 二进制流 `PerPrimitiveEXT` 自动注入 | 仅作 8 个渲染包的 `[build-dependencies]`，零运行时链接 | [engine-shader-build.md](./modules/engine-shader-build.md) |

---

## Layer 1 · 资产烘焙、程序化内容与世界仿真层（6 Crates）

该层承载离线/按需资产烘焙、程序化几何/生态合成、开放世界双域 ECS 存储与流式分区，以及彻底解耦的物理求解、角色运动控制与统一动画框架。

| Crate | 物理路径 | 核心职责 | 关键算法与数据结构 | CI 依赖边界 | 详细文档 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`engine-assets`** | [`crates/engine-assets/`](../crates/engine-assets/Cargo.toml) | 开放资产注册表、统一三角/体素 `.ndag` v12 烘焙、BC5/BC7 `.vtex` v5 虚拟纹理与材质字节码 | 4096 槽修订日志 `AssetRegistry`；QEM + 5 维属性 Schur 消元 + 体积守恒简化；4D $R$-序列 16 光线追踪 SGGX 微表面张量与 16 步 Jacobi 分解；30-bit Morton + Kernighan-Lin 分组 + 8-Way SAH BVH；64/128 KiB 无环分页与水密 `FixupChunk`；BC5 / BC7 Mode 6 最小二乘编码 + 奇尺寸面积守恒 Mip + 解码态 Cutout 二分校准；16 寄存器 `SurfaceProgram`；12 骨风动蒙皮与 Nanite Assembly | 仅依赖 `engine-core`；禁 RHI / World / `scene-*` | [engine-assets.md](./modules/engine-assets.md) |
| **`engine-procgen`** | [`crates/engine-procgen/`](../crates/engine-procgen/Cargo.toml) | 纯 Rust 确定性 3D 植被、地质岩体、无缝 PBR 与多尺度运行时 `HiGen` | 64-bit Knuth LCG；二十面体细分 + 3D Voronoi 平滑截切 + `ridged_fbm3`；周期高度图中心差分法线与拉普拉斯曲率 PBR；黄金角轮生枝 + 3 翼 V 形 3D 针叶 + $5\times\text{–}12\times$ 压缩 `GeneratedFoliageAssembly`；$O(1)$ 跨层泊松排斥；视向加权与迟滞清理 `HiGenScheduler`（`0x2000_0000..=0x3FFF_FFFF` `FastGeo` 标签） | 仅依赖 `engine-assets`；与 World / RHI / `scene-*` 正交 | [engine-procgen.md](./modules/engine-procgen.md) |
| **`engine-world`** | [`crates/engine-world/`](../crates/engine-world/Cargo.toml) | 双域分页原型 ECS、World Partition 四态流送、空间索引与状态流 | 64 KiB 空间 SoA 块（736 实体/块）+ 32 KiB 幂次分页原型 ECS + 零迁移 `SparseSet`；4 级短路 `ChangeTick` 脏过滤与 4096 槽原子溢出移除日志；10 阶段 DAG 并发 `Schedule`；`Unloaded/ProxyOnly/LoadedDormant/ActiveSim` 四态迟滞与 `.wcell` v3 分帧构建；`LooseHierarchicalGrid` & `SpatialHashGrid`；零实体 `FastGeoPage` & `DataLayerManager`；250 桶硬上限 `LodBucketScheduler`；`Pow2ChunkedStorage` CoW `StateStream` | **CI 硬红线**：严禁依赖 `engine-physics`、`engine-uaf`、`engine-mover`、`engine-render-core` 与 `scene-*` | [engine-world.md](./modules/engine-world.md) |
| **`engine-physics`** | [`crates/engine-physics/`](../crates/engine-physics/Cargo.toml) | 同步只读双分区空间查询与 1 帧异步 60 Hz 刚体/关节动力学求解器 | 静/动分离双 `Qbvh` `QueryWorld`（64 次编辑懒重平衡 + 运动学多子步 Swept AABB）；独立 `PhysicsThread` 驱动 `RapierBackend`（128 m 量化 / 256 m 迟滞 LWC 浮动原点、8/5 m/s 迟滞 CCD、反弹前趋近速度与 `StepImpulses`、球形关节角电机与运动学父锚点硬投影）；零锁共享 `PhysicsShape(SharedShape)` 与双缓冲回收 | 仅依赖 `engine-core`、`engine-assets`；禁 `scene-*` | [engine-physics.md](./modules/engine-physics.md) |
| **`engine-mover`** | [`crates/engine-mover/`](../crates/engine-mover/Cargo.toml) | Mover 2.0 确定性可回滚 60 Hz 角色运动控制器与翻越几何探测 | 开放 `ModeId`（32-bit FNV-1a）与 `Walking`/`Falling`/`Sliding`/`Traversal` 四内置模式；`LayeredMove` + `MixMode` 三态混合；边沿锁存与零步根位移守恒；3 轮胶囊 Sweep-and-Slide（1 mm 皮肤回退 + 掠切防漏）；$\cos\theta \ge 0.65$ 坡度与台阶吸附；6 步二分厚度四阶段翻越/攀爬探测与全路径预检；0.2/0.4/0.6 s 局部轨迹预测 | 仅依赖 `engine-core`、`engine-physics`；零依赖 `engine-uaf`、`engine-world` 与 `scene-*` | [engine-mover.md](./modules/engine-mover.md) |
| **`engine-uaf`** | [`crates/engine-uaf/`](../crates/engine-uaf/Cargo.toml) | UE6 风格统一动画框架：抽象骨架、模块波次、运动匹配、字节码 VM 与全身 IK | 128-bit FNV-1a `AbstractSkeleton` 与 5 种平移重定向 + `MeshSpace` 旋转混合；优先级 Kahn `UafModule` 与三缓冲变量容器；多通道方差归一化 Pose Search（Parseval 剪枝 `PcaKdTreeIndex` & 三角不等式 `VpTreeIndex`）；Update/Evaluate 读写分离字节码 `EvaluationVm`；Cubic Hermite 惯性化 & 指数衰减 Dead Blending；`SkewWarp`；8 轮骨盆脊柱+两骨解析全身接触 IK 与 LWC 脚部锁定；`JointPlan` 祖先闭包 LOD 与黄金比例错峰 `PoseCadence` | **CI 硬红线**：生产依赖严禁引入 `engine-mover`、`engine-physics` 与 `scene-*`（仅 dev-deps 集成测试） | [engine-uaf.md](./modules/engine-uaf.md) |

---

## Layer 2 · RHI 抽象、Vulkan 1.3 后端与渲染内核层（3 Crates）

该层确立引擎与图形硬件之间的抽象契约、Vulkan 1.3 多队列执行后端以及 Render ECS / GPU Scene / RDG / RayScene / 虚拟几何与纹理流送内核。

| Crate | 物理路径 | 核心职责 | 关键算法与数据结构 | CI 依赖边界 | 详细文档 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`engine-rhi`** | [`crates/engine-rhi/`](../crates/engine-rhi/Cargo.toml) | 零 `ash`/零 WSI 后端无关图形硬件抽象契约 | 8 类 `#[repr(transparent)]` 64-bit 句柄双射；有界并半格位掩码代数；4 级全序 `RayTracingTier` 分类；4 B 小端等宽特化常量编码；Reverse-Z Dynamic Rendering 与 Sync2 `BarrierPlan`；`RenderEncoder` / `ImmediateEncoder` / `ExtensionRequest` / `ExternalDispatch` | 零 workspace 内部依赖；零 `ash` / `gpu-allocator` / WSI | [engine-rhi.md](./modules/engine-rhi.md) |
| **`engine-rhi-vulkan`** | [`crates/engine-rhi-vulkan/`](../crates/engine-rhi-vulkan/Cargo.toml) | Vulkan 1.3 现代显式后端、专用 RHI 线程、双光追引擎与生命周期审计 | 三硬件队列（Graphics/AsyncCompute/Transfer）+ 四条 Timeline Semaphore（含独立 `fork_timeline`）DAG 提交；Sync2 全局内存屏障折叠（`r.Vulkan.UseMemoryBarrierOpt`，压缩 47.5%–49.5%）；跨厂商 `KhrBlas` + NV CLAS rev 4 资产级 `SharedClusterTemplate`；`W × 2` 无锁 `WorkerCommandPools`；`AtomicU64` 视口合并 + 100 ms 防拖放死锁交换链；单调代次 `ResourceValidation` 审计与 VRAM 块级对账 | 仅向 `render-ngx` 开放极窄 `vulkan_interop`；禁 `render-*` 与 `scene-*` | [engine-rhi-vulkan.md](./modules/engine-rhi-vulkan.md) |
| **`engine-render-core`** | [`crates/engine-render-core/`](../crates/engine-render-core/Cargo.toml) | Render ECS、持久化 GPU 场景、光追场景、四阶段 RDG、几何/纹理流送与光学 LUT | 双 ECS 块版本/FastGeo 增量提取与 1024 m 量化 LWC `GpuSceneCache`（128 B 脏补丁散射）；$8\times 8\times 8$ 分层空间哈希多视图粗剔除；`RayScene` 双后端（NV CLAS 共享风动模板 / `KhrBlasPool`）+ 180–220 m `FarFieldTlas`；四阶段 RDG（死 Pass 裁剪 / 双趟 Fork-Join / 双管线 1D 区间瞬态堆别名 / Lowering 优化）；`.ndag` 投影误差 20% 领先预取与 `FixupChunk` 原子切页；SVT 8 步淡入 & RVT 脏区多 Mip 失效；STBN / GGX BRDF / Heitz LTC LUT 与 $\text{EV}_{100}$ 物理曝光（`build.rs` 编译 1 个 SPIR-V：`ray_skin`） | **CI 硬红线**：严禁依赖任何 `render-*` 或 `scene-*`；向所有特性包提供统一 `RenderContext`/`Blackboard`/`PipelineRegistry`/`FeatureStorage` | [engine-render-core.md](./modules/engine-render-core.md) |

---

## Layer 3 · 去中心化渲染特性包层（8 Crates · 彼此零互依赖）

全部 8 个 `render-*` 特性包严格遵守 **"彼此零直接依赖"** 的去中心化插件范式，核心 7 包各自持有独立 `build.rs`（调用 `engine-shader-build` 累计编译 **142 个** SPIR-V 目标，加 `engine-render-core` 共 **143 个**），彼此通过 `engine-render-core` 的逻辑产品名、黑板与 `RenderRequests` 解耦通信，统一由 `engine-runtime` 装配。

| Crate | 物理路径 | SPIR-V 目标数 | 核心职责与代表算法 | 后端依赖与 CI 边界 | 详细文档 |
| :--- | :--- | :---: | :--- | :--- | :--- |
| **`render-geometry`** | [`crates/render-geometry/`](../crates/render-geometry/Cargo.toml) | 20 | 两趟 Reverse-Z Hi-Z 遮挡剔除（Pass 1 历史重投影 + Pass 2 `HiZMid` 零漏画恢复）、32-lane 莫顿波前裁剪、8-Way BVH 双层融合遍历、切线视锥精确投影误差、硬 Mesh Shader（双端共享队列分离 Early-Z 不透明与覆盖测试）+ 24.8 定点精确软件微三角光栅 + 64 桶对数深度排序 SGGX $4\times 4\times 4$ 体素砖 `ReverseBrickBits` DDA，产出 64-bit `vis64_buf` | 零 `render-*`/`scene-*`；生产零 `engine-rhi-vulkan`/`ash` | [render-geometry.md](./modules/render-geometry.md) |
| **`render-material`** | [`crates/render-material/`](../crates/render-material/Cargo.toml) | 11 | $8\times 8$ 莫顿瓦片 7 桶 Per-Pixel Shading Binning（`0.5 B/px` `ShadingMask` + 2D 65535 折叠间接分派）、计算着色器解析透视重心与精确屏幕偏导数、无切线缓冲余切法线扰动、几何曲率 + 法线方差 + SGGX Specular AA、16 指令 SSA 材质字节码 VM、SVT 8× 各向异性与缺页反馈、16 B/px 精简 GBuffer 与深度锚定零漂移双帧运动矢量 | **CI 强禁** `engine-rhi-vulkan`/`ash` 及任何 `render-*`/`scene-*` | [render-material.md](./modules/render-material.md) |
| **`render-shadow`** | [`crates/render-shadow/`](../crates/render-shadow/Cargo.toml) | 20 | 互斥双后端主方向光阴影：硬件 Inline RayQuery + 局部正交基底锥形足迹 Alpha-Cutout（零 VSM 显存）；或 5 级相机中心 VSM Clipmap（320 虚拟页、256 持久化物理槽绝对页标签免拷贝滚动复用、64-bit 交换内容签名静态失效、双切片物理池、共享 6 视图 8-Way BVH 遍历 + 溢出根重试、跨页 6×3 SMRT + 12-tap 远景 PCF + 4 步接触阴影） | 零 `render-*`/`scene-*`；因托管懒分配 `VsmShadowState` 依赖 `engine-rhi-vulkan`（零 `ash`） | [render-shadow.md](./modules/render-shadow.md) |
| **`render-lighting`** | [`crates/render-lighting/`](../crates/render-lighting/Cargo.toml) | 66 | 全场景物理辐射输运：Bruneton/Hillaire 大气 LUT + 分帧 IBL + L2 SH；半分辨率 HZB GTAO + Bent Normal；16×10×24 两级视锥簇光源网格；Cook-Torrance / 椭圆各向异性 / 清漆 / SGGX / Heitz LTC BRDF；MegaLights（4 槽分层 CDF RIS + 时间可见性指南 + 屏幕预追踪/硬光追 + 解调双叶滤波）；24 级对数空间哈希 `WorldCache`（3 跳传播）；双模式 GI（`Gi12` 屏幕探针 + 4 级 $48^3$ 视差雅可比 `RadianceCache` 或 6 级 $64^3$ 切比雪夫 `IrradianceField`） | **CI 强禁**生产依赖 `engine-rhi-vulkan`/`ash` 及任何 `render-*`/`scene-*`（仅 dev-dep `engine-rhi-vulkan` 单测） | [render-lighting.md](./modules/render-lighting.md) |
| **`render-denoise`** | [`crates/render-denoise/`](../crates/render-denoise/Cargo.toml) | 3 | 3 点热切换时空降噪：抖动补偿运动重投影 + 切平面掠射角兼容校验；`TemporalShadow`（4 邻域方差裁剪 + 4/10 帧速度自适应累积）；`RelaxAtrous`（步长 2 边缘保持 À-Trous 间接光滤波 + 直通热切换合成）；`TemporalReflections`（粗糙度投影波瓣 3×3 空间预重构 + 虚像视差重投影 + 3D 实测终点验证 + 反应式方差裁剪） | **CI 强禁** `engine-rhi-vulkan`/`ash` 及任何 `render-*`/`scene-*` | [render-denoise.md](./modules/render-denoise.md) |
| **`render-effects`** | [`crates/render-effects/`](../crates/render-effects/Cargo.toml) | 14 | 160×90×64 对数深度 Froxel 体积雾（双高度指数雾 + 3D 噪声低谷薄雾 + VSM/光追神光 + Beer-Lambert 解析积分）；SSR 二次步进 5 步二分 + Hybrid RT + 截断 GGX 锥 ReSTIR 镜面反射与能量守恒天空替换；精确 Snell/Fresnel/TIR 多界面电介质折射与 Beer-Lambert 吸收；物理天空/平流云/空中透视合成；$13^3$ 世界对齐 4 m 网格无状态 PCG 与 5×5 定点原子顺序无关粒子 | **CI 强禁** `engine-rhi-vulkan`/`ash` 及任何 `render-*`/`scene-*` | [render-effects.md](./modules/render-effects.md) |
| **`render-post`** | [`crates/render-post/`](../crates/render-post/Cargo.toml) | 8 | `ReconstructionGuides` 标准化深度/运动/6 路光线引导导出；感知 GCS 空间 3×3 相位高斯重构 + 5-tap Catmull-Rom 历史 + `fp16` 对比度记忆防闪烁 TAA（及外部重建统一调度与双线性回退）；64 桶 24 EV 档截尾（10%/5%）非对称速率自动曝光；6 级 13-tap Karis / Jimenez + 9-tap Dual-Kawase 辉光金字塔；Post-TAA 4 邻域 CAS 锐化 + ACES Filmic + sRGB 输出 | **CI 强禁** `engine-rhi-vulkan`/`ash` 及任何 `render-*`/`scene-*`（对 `render-ngx` 零感知） | [render-post.md](./modules/render-post.md) |
| **`render-ngx`** | [`crates/render-ngx/`](../crates/render-ngx/Cargo.toml) | 0（无着色器） | 可选 NVIDIA NGX（DLAA / DLSS-SR / DLSS-RR）外部重建提供者：`sdk` 可选特性 + `#[cfg(has_ngx)]` 隔离 C++17 C-ABI（`Image` 32 B / `Frame` 464 B）、32 相位 Halton 抖动与各向异性 Mip 梯度补偿、通过 `ExtensionRequest` 与 `ExternalKernel` 零侵入接入及三级零黑屏原生回退 | 零 `render-*`/`scene-*`；经受控 `vulkan_interop` 接入 `engine-rhi-vulkan`（`ash` 仅限可选 `sdk` 特性） | [render-ngx.md](./modules/render-ngx.md) |

---

## Layer 4 · 引擎总装编排与非阻塞 Studio UI 层（2 Crates）

该层分别负责后台多线程引擎运行时的唯一总装编排，以及操作系统主线程上完全零阻塞的编辑器交互壳层；两者之间严禁直接依赖，仅通过 `engine-telemetry::UiBridge` 通信。

| Crate | 物理路径 | 核心职责 | 关键算法与数据结构 | CI 依赖边界 | 详细文档 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`engine-runtime`** | [`crates/engine-runtime/`](../crates/engine-runtime/Cargo.toml) | 全引擎唯一运行时装配与多线程帧流水线编排中枢 | 五线程 + 双隔离工作池（`engine-game-worker` 2–8 线程 / `engine-render-worker` 2–6 线程）帧重叠调度；25 节点内置 `WorldSystemGraph` + EMA 滞回 `WaveCost` 自适应并行准入；`default_render_systems()` 组装全部 7 个核心渲染特性包；稀疏睡眠网格 + 250 桶 MassLOD 四级活动集；屏幕高度双滞回（42/48 px, 16/20 px）远距降频 + `RigConsumers` 骨骼 LOD；`PosePublication` 休眠调色板零拷贝复用；帧 $N-1$ 根一致性 `PhysicalPose`；Fritsch-Carlson 保形三次 Hermite 巡游与解析指数阻尼自由相机；`SceneRegistry<S>` | 汇总全部内部库；**CI 硬红线**：严禁反向依赖任何 `scene-*`，且自身存放全工作区边界测试 `tests/module_boundaries.rs` | [engine-runtime.md](./modules/engine-runtime.md) |
| **`engine-ui`** | [`crates/engine-ui/`](../crates/engine-ui/Cargo.toml) | 非阻塞 `gpui =0.2.2` 主线程 Studio 宿主、原生 Vulkan 视口与五合一检视器 | 零锁 `UiBridge`（双无界 MPSC + `TripleBuffer`）；跨平台 `ViewportSurface`（Win32 `WS_POPUP` + `MA_NOACTIVATE` 防抢焦 + DPI 归一化指针捕获）；稀疏负坐标无溢出 `MapLayout`（`abs_diff`）+ $O(M)$ Top-120 分区列表；5 大内置面板（Chunks / Controls / Look-Dev / GPU 12 帧按需采样 / 120 帧 Timeline 波形与 RDG/Sync2 可视化）+ 开放 `StudioPanel` 插件口 | **CI 严格白名单**：生产依赖中**唯一允许**的内部引擎 Crate 是 `engine-telemetry`（`engine-runtime` 仅限 dev-deps 指针联调单测） | [engine-ui.md](./modules/engine-ui.md) |

---

## Layer 5 · 场景内容包与顶层应用宿主层（3 Crates）

该层承载具体业务场景数据与工作区唯一可执行二进制入口，严格单向依赖下层引擎契约，绝不被任何库 Crate 反向引用。

| Crate | 物理路径 | 核心职责 | 规模、特性与实测指标（RTX 5070 · 1280×720） | CI 依赖边界 | 详细文档 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **`scene-afterlight`** | [`scenes/afterlight/`](../scenes/afterlight/Cargo.toml) | 旗舰赛博港湾城市场景包（*Afterlight · Port Meridian*） | 17 GLB / 84 模型 / 4,748,726 唯一三角 / 175,481 实例（14.43 亿源三角）/ 13,992 局部灯 / 2,390 个 48 m 分区 / 3 级 HLOD / 高空 310→716 m 地平线扩展 / 解析三角波高架列车 / 48 名 7 部件 Pico NPC 与确定性 Tick `Performer` 审查；**实测 92.2 FPS / 10.84 ms，Sync2 `386 -> 195`（-49.5%），`faults: 0`** | 仅导出 `register()` 与 `Inventory`；仅被 `citadel-studio` 链接 | [scene-afterlight.md](./modules/scene-afterlight.md) |
| **`scene-kovir`** | [`scenes/kovir/`](../scenes/kovir/Cargo.toml) | 北欧峡湾自然地貌与中世纪海港场景包（*Kovir · Valdrest Fjord*） | 11 GLB / 76 模型 / 188,706 唯一三角 / 2,210 实例（4.64M 源三角）/ 34 局部灯 / 21 个 48 m 分区 / 1,393 株 12 骨风动与 SGGX 体素植被 / 4 层三平面山地与 18–36 m 高程积雪 / 65 名双骨架 UAF 角色（26 骨 `KelpieRider` + 64 名 13 骨村民）；**实测 126.5 FPS / 7.90 ms，Sync2 `345 -> 181`（-47.5%），`faults: 0`** | 仅导出 `register()` 与 `Inventory`；仅被 `citadel-studio` 链接 | [scene-kovir.md](./modules/scene-kovir.md) |
| **`scene-meadow`** | [`scenes/meadow/`](../scenes/meadow/Cargo.toml) | 风格化全流程四季交互场景包（*Stylized Diving Bell Meadow*） | 全程序化倾斜潜水钟、192×192 聚焦地形、统一球顶法线与 3 级渐进落叶树冠、760 簇交互草地、128×128 冬季 GPU 位移贴图雪地足迹、4 套 Niagara GPU 天气粒子与风格化 UAF 探索者；**实测 GT `0.35 ms` / RT `3.19 ms` / RHI `4.24 ms`（≈ 235 FPS），`faults: 0`** | 仅导出 `register()`；仅被 `citadel-studio` 链接 | [scene-meadow.md](./modules/scene-meadow.md) · [技术手册](./stylized-meadow.md) |
| **`citadel-studio`** | [`apps/citadel-studio/`](../apps/citadel-studio/Cargo.toml) | 工作区唯一可执行总装根（Composition Root）与 10 模式工程工具链 | 统一表驱动强校验 CLI；交互式 GPUI Studio（主线程 `PreparedSurface` 安全移交）；10 帧预热零回读基准与 P95 报表；流式收敛静帧 PNG 与恒定内存三帧亮度反转闪烁审计；零外部依赖 OpenH264 + ISO-BMFF MP4 录制；CPU+GPU+RHI 系统图 HTML 导出；跨场景去重并行 `.ndag`/`.vtex` 烘焙与 `.wcell`/`static.rpack` 打包；可选 `--features dlss` 注入 `render_ngx::create` | 顶层二进制，不被任何包依赖；唯一同时连接 `engine-runtime`、`engine-ui`、`render-ngx` 与全部 `scene-*` | [citadel-studio.md](./modules/citadel-studio.md) |

---

## 全工作区验证命令

```powershell
# 编译检查全部 26 个 Crate 与全部测试/示例目标
cargo check --workspace --all-targets --locked

# 运行全工作区单元测试与集成测试
cargo test --workspace --locked

# 专项执行 6 条依赖边界 CI 守卫审计
cargo test --locked -p engine-runtime --test module_boundaries
```
