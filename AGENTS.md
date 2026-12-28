---
description: NewRustEngine AI Agent 工程规范、重构全量迁移、死代码与零行为变更清理、克制防御、零环境变量堆砌、高信噪比测试、文件与函数粒度拆分、着色器功能分类、文档同步更新、远端交付与构建缓存清理准则
---

# NewRustEngine Agent 工程与重构准则 (`AGENTS.md`)

本文件是所有在本仓库工作的 AI Agent 必须无条件遵守的最高工程契约。每次执行重构、性能优化、架构演进、数据结构调整、功能改进或专项清理时，必须按以下**十一条铁律**逐项闭环，缺一不可。

---

## 一、 每次重构、改进与交付的十一条强制铁律

### 1. 确认所有相关实现 100% 迁移到新接口（Zero Partial Migrations）
- 每当新增、修改或替换任何接口、数据结构、协议或布局（包括但不限于 Rust Trait、ECS `Component` / `Relationship` / `Message`、GPU C-ABI 结构体、Push Constant、材质纹理槽位、位掩码标志、RDG `GraphProduct` 名称、离线归档格式）时，**必须全仓检索所有关联代码**：
  - 核心与运行时：`crates/*`
  - 离线烘焙与无头评测工具：`crates/engine-baker`、`crates/engine-harness`
  - 场景包与顶层宿主：`scenes/*`、`apps/citadel-studio`
  - 着色器代码：`shaders/**/*.slang`
  - 全部单元测试、`tests/*.rs` 集成测试与文档内嵌示例
- **严禁遗留半迁移状态**：确认每一处生产实现、辅助工具与测试调用点均已完整切换到新接口。不允许仅迁移主路径而遗漏离线烘焙器、阴影/光追副路径、回退分支或另一个场景包。

### 2. 彻底清除多余代码、重复工具与过时残留，并定期执行零行为变更清理（Ruthless Dead Code Elimination & Periodic Zero-Delta Cleanup）
- 新接口迁移完毕后，必须在同一批次内**彻底清理所有被取代的旧代码**：
  - 删除旧接口、旧兼容包装函数（legacy shims / adapter wrappers）、双轨并存分支、废弃结构体与未读字段；
  - 删除未使用的着色器入口、废弃常量、未引用的 Push Constant 填充字段、冗余缓存以及孤立源文件；
  - **严禁使用 `#[allow(dead_code)]` 掩盖废弃实现**（平台条件编译、构建期生成代码或 FFI 绑定除外）。
- **定期专项清理纪律（Zero Behavior Change）**：定期组织专项清理轮次，专删重构残留的死代码、静默吞错、过时兼容分支以及跨 Crate / 跨文件重复造轮子的工具函数（优先替换为标准库原生方法或统一收敛至单一真源辅助函数）；**执行清理轮次时必须严守零功能增加、零功能减少**，不夹带新特性、不悄悄裁剪已有能力。

### 3. 严守六层 34-Crate 架构边界与跨语言 ABI 一致性（Architecture & ABI Guardrails）
- **单向依赖 DAG（由 `crates/engine-runtime/tests/module_boundaries.rs` 强制守护，含传递依赖闭包校验）**：
  - `engine-*` 与 `render-*` **严禁**反向依赖任何 `scene-*` 或 `citadel-studio`；
  - `engine-sim` 与所有 `scene-*` 包的**传递依赖闭包**严禁引入 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash` 或任何 `render-*` 着色器包（场景包仅依赖 `engine-sim` + `engine-render-api`）；
  - `engine-render-api` 的**传递依赖闭包**严禁引入 `engine-rhi-vulkan`、`ash`、`engine-world`、`engine-render-core` 或任何 `render-*`；
  - `engine-render-core` 与全部 8 个 `render-*` 特性包的**传递依赖闭包**严禁引入 `engine-world`，且 `engine-render-core` 严禁引入 `engine-vfx`（静态页/几何策略 DTO 归 `engine-assets::static_page`，`RenderSnapshot` 数据模型归 `engine-render-api::snapshot`，游戏线程 `ExtractionCache` 归 `engine-sim::extract`，VFX 粒子与动态光源均经 `SnapshotExtensions` 传递）；
  - `engine-render-core` 与 8 个 `render-*` 特性包之间**严禁互相依赖**（特性统一在 `engine-runtime` 组装）；
  - `engine-rdg` 必须保持 **100% 纯 RHI 抽象、零 `engine_rhi_vulkan` / `ash::vk` 导入**；
  - 7 个渲染特性包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）生产依赖**严禁**引入 `engine-rhi-vulkan` 或 `ash`（仅 `render-ngx` 因 NVIDIA NGX 原生 Vulkan 句柄桥接豁免）；`engine-render-core/src/{resources,signals,blackboard,reconstruction}.rs` 亦强制零 `engine_rhi_vulkan` 导入；
  - `engine-world` **严禁**依赖任何模拟或渲染执行器（`engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-core`）；
  - `engine-uaf` 生产依赖**严禁**引入 `engine-mover` 或 `engine-physics`（跨模块交互仅通过 `engine_core::motion::{MotionProgram, TraversalMotion}` 契约完成）；
  - `engine-baker` 必须保持纯 CPU 无头零 GPU/UI/视频依赖；`engine-harness` 严禁引入 `engine-ui`、`gpui`、`engine-uaf`、`engine-assets` 或 `engine-render-core`（统一经 `engine-runtime` + `engine-render-api` 门面采集）；`engine-gpu-tests` 必须保持零生产 `[dependencies]`（纯 `[dev-dependencies]` 独立 GPU 集成测试包）且任何其他 Crate 严禁反向依赖它；`engine-telemetry` / `engine-ui` 必须严守各自 UI 隔离契约。
- **开放扩展优先**：新增着色分桶、实体标签、语义 GameplayTag、UI 控制命令、遥测面板、渲染黑板槽位、世界快照提取器或 Studio 检视器时，优先使用现有开放注册表与泛型契约（`TagRegistry`、`GameplayTagRegistry`、`MaterialPassRegistry`、`BlackboardSlot`、`WorldExtractor` / `SnapshotExtensions`、`UiCommand`、`TelemetrySections`、`StudioPanel`），不在底层包堆砌封闭业务枚举。
- **Rust ↔ Slang C-ABI 锁步一致**：凡修改跨 CPU/GPU 共享结构体或布局常量，必须同步更新 [`crates/engine-gpu-abi/src/lib.rs`](crates/engine-gpu-abi/src/lib.rs) 与 [`crates/engine-shader-build/src/structs.rs`](crates/engine-shader-build/src/structs.rs)，确保 Vulkan Scalar Layout 下零隐式填充并通过全部编译期 `size_of` 与 `offset_of!` 断言。

### 4. 控制文件与函数粒度：先审拆分，非必要不构造超大文件或超长函数（Modular Granularity & Anti-Monolith Discipline）
- **动笔前先做拆分判定**：在新建源文件、大幅扩充既有文件，或编写/扩展函数前，若预估单个生产源文件将超过约 **600–800 行**，或单个函数将超过约 **120–150 行**（或混合 2 个以上独立职责/管线阶段），**必须先确认该文件与函数能否按职责边界、数据类型或执行阶段自然拆分为高内聚的子模块与辅助函数**。
- **非必要不构造超大文件或巨型函数**：仅在确有强工程必要性时（如不可割裂的单源 ABI/常量声明表、拆开会破坏所有权借用或热路径局部性的紧耦合核心循环、或单入口着色器连续寄存器管线）才允许构造超大文件或长函数；严禁把数据结构定义、缓存/内存分配、核心算法、GPU 录制与数百行 `#[cfg(test)]` 堆砌进同一个巨型文件或“上帝函数”（大段单元测试默认应独立至同名 `tests.rs` 或 `tests/` 子目录）。
- **克制且高内聚的拆分原则**：拆分必须服务于可读性、可维护性与增量编译清晰度，保持接口窄而直观，避免为凑行数强行制造碎片文件或破坏 Crate 内部紧耦合封装。

### 5. 着色器按功能与用途分层分类存放，严禁平铺根目录（Functional Shader Directory Taxonomy）
- **严禁在 `shaders/` 根目录平铺散落 `.slang` 文件**：所有 Slang 着色器与公共头文件必须严格按**功能与用途**归入对应的语义子目录：
  - `shaders/core/`：跨管线共享内核模块与基础物理光学库（`common`、`visbuf`、`ndag_abi`、`sggx`、`vsm_abi`、`skinning`、`virtual_texture`、`svt`、`rvt`、`noise`、`bsdf`、`surface`、`dielectric`、`camera_response`、`lighting_exposure`、`weather`、`reset_indirect`）
  - `shaders/sampling/`：蒙特卡洛采样序列、分布、Reservoir/ReSTIR、探针与 2D 队列分发数学库
  - `shaders/raytracing/`：硬件光追基础设施（MegaGeometry Per-Page CLAS / Cluster-BLAS / 变形池、PTLAS、RayQuery 与表面命中重建）
  - `shaders/geometry/`：场景更新、Hi-Z、BVH8 剔除、硬件/软件微三角光栅、Nanite 曲面细分与 4×4×4 体素砖块
  - `shaders/material/`：延迟材质分箱、SSA 材质 VM、GBuffer 解析与 RVT 运行时地形烘焙
  - `shaders/shadow/`：光追圆盘软阴影与 5 级联双切片 VSM + SMRT 阴影管线
  - `shaders/lighting/`：物理大气天穹（`sky_atmosphere`、`cloud_field`）与 `gtao_pass`，下设 `direct/`（Froxel 光源网格与 MegaLights 直接光）、`world_cache/`（24 级联空间哈希世界缓存与世界光源/遮挡网格）、`radiance/`（方向辐射度缓存与 IrradianceField 探针体）与 `gi/`（Gi12 混合漫反射 GI）四个子目录
  - `shaders/denoise/`：阴影/镜面时域滤波与 À-Trous 空间降噪
  - `shaders/effects/`：混合光追/ReSTIR 反射、电介质透射、天穹合成、环境粒子与 Niagara GPU 特效
  - `shaders/post/`：重构引导、自动曝光、Bloom、TAA/ACES 色调映射与 Look-Dev DebugView
  - `shaders/tests/`：离线物理光学与采样契约着色器测试套件
- **路径引用全仓 100% 同步**：凡新增、重命名或移动任何 `.slang` 文件，必须在同一批次内同步更新所有 Slang `import <dir>.<mod>;` / `#include "<dir>/<file>.slang"`、全部 Crate 的 `build.rs`（`ShaderTarget` 相对路径）、`engine-shader-build` 单元测试、`optics_tests.rs`、Rust 源码注释与全部相关技术文档，确认全仓零残留旧路径。

### 6. 拒绝过度防御：边界校验、热路径信任不变量，杜绝死兜底与静默吞错（No Over-Defensive Coding or Silent Fallbacks）
- **校验归边界，热路径轻装**：输入合法性检查只放在系统边界（CLI 参数、磁盘资产/归档解码、外部 FFI/Vulkan 返回值、用户配置入口）。一旦上游架构、类型系统或构造期已经确立不变量（如数组长度对齐、非零步长、已验证的句柄/索引、已检查的 GPU 特性能力），**严禁在热路径循环中反复叠加冗余的边界/类型/空值/有限性/设备状态校验**；确需开发期守卫的内部不变量优先使用 `debug_assert!`。
- **严禁不会触发的兜底分支与静默吞错**：禁止为“以防万一”编写永不触发的 fallback 路径、无意义的重试/恢复代码或用 `let _ = ...` / `.ok()` / `unwrap_or_default()` 静默掩盖真实逻辑错误与 I/O/GPU 异常（明确声明为 best-effort 的关停通道或非关键遥测发送除外）。出错应显式向上传播或快速失败，而不是吞错后继续产出损坏状态。

### 7. 严控环境变量：禁止新增开关堆砌，以架构与运行时信息直接决策（No Env-Var Sprawl — Prefer Architecture & Runtime State）
- **原则上禁止新增运行时环境变量开关**：严禁在重构或加特性时为求稳顺手增加 `std::env::var` / `env::var_os` 开关来保留旧实现或切换行为——这会在多轮迭代后迅速堆积无人敢删的死分支与测试盲区。
- **用架构与运行时信息直接判断**：执行路径与硬件降级必须直接由**设备能力查询（`DeviceCapabilities`、Vulkan 扩展/物理设备特性）**、**编译期架构与平台特征**或**类型化的显式运行时配置（`RenderConfig`、CLI 参数）**自动决定。
- **唯一白名单例外**：仅允许在外部构建/平台路径定位（如 Cargo 注入变量 `OUT_DIR` / `CARGO_*` / `TARGET` / `NUM_JOBS`、外部工具链与 SDK 目录 `SLANGC` / `VULKAN_SDK` / `NGX_SDK_ROOT` / `NGX_RUNTIME_DIR` / `LOCALAPPDATA`）等无法由架构状态推导的场景下读取环境变量；其余过时或多余的运行时环境变量开关应及时清除。

### 8. 测试简化与高信噪比：删除凑数、重复、失真与未执行的低价值测试（Test Simplification & High-Signal Coverage）
- **测试只测真实价值**：保留并聚焦于**核心不变量、边界与退化条件、并发与确定性、跨语言 ABI 布局、模块依赖边界红线、文档内嵌契约以及真实回归缺陷**。
- **坚决删减低价值测试**：禁止生成并在清理中主动删除以下测试：
  - **“1+1=2”式凑数测试**：测试语言/标准库语义、断言纯配置结构体的字面量默认值、测试无逻辑的 getter/setter 往返或常量自等；
  - **重复覆盖测试**：与已有用例走完全相同代码路径且无额外边界价值的冗余测试（应合并或删除）；
  - **失真/自测测试**：在测试里抄写一份生产公式测自己、或通过过度 mock 绕开真实生产代码的空心测试；
  - **死测试 / 假绿测试**：长期失修的 `#[ignore]` 测试、从未断言核心结果的空转测试，以及 CI 变绿但实际从未被编译/执行到的孤立测试代码（显式依赖真机 GPU 的 `engine-gpu-tests` 与 `optical_shader_contracts` 除外）。

### 9. 编译、测试与真机资源零故障校验（Build, Test & GPU Resource Validation）
- 代码改进与清理后必须依次通过：
  1. `cargo clippy --workspace --all-targets -- -D warnings`（零警告）
  2. `cargo test -p engine-runtime --test module_boundaries`（架构边界零违规）
  3. 受影响模块及全工作区单元/集成测试（注意 `engine-uaf` 测试通过 `include_str!` 直接编译验证 `docs/modules/engine-uaf.md` 与 `docs/modules/engine-mover.md` 中的 JSON 动画图示例）
  4. 凡涉及 RHI、RDG、GPUScene、流送或着色器的改动，必须在真机运行 `citadel-studio --scene afterlight --validate-resources --benchmark 40` 与 `--scene meadow --validate-resources --benchmark 60`，确认 **`faults: 0`** 且队列 `overflow = 0`；涉及画面表现的改动须导出静帧或关键帧目视核验无裂缝/闪烁/伪影。

### 10. 每次改进后必须同步更新所有相关文档（Mandatory Documentation Sync After Every Improvement）
- **代码与文档同批次强制闭环**：每次完成架构重构、性能优化、算法升级、数据结构/ABI 调整、功能改进或专项清理后，**必须在同一提交批次内同步更新所有相关技术文档**，严禁“只改代码、不改文档”或留待后续补写：
  - **受影响的模块手册**：逐一更新对应 Crate 的 `docs/modules/<crate>.md`（同步修正职责定位、真实源码文件树、数据结构字节大小与位域、接口签名、算法流程与数学公式；新增或删除 Crate 时同步增删模块手册）；
  - **全局架构、ABI、契约与审计文档**：
    - 凡改变模块分层、线程并发、帧流水线或 Pass 拓扑，同步更新 [`docs/architecture.md`](docs/architecture.md)、[`README.md`](README.md) 与 [`docs/README.md`](docs/README.md)；
    - 凡改变内存池布局、磁盘归档格式（`.wcell` / `.ndag` / `.vtex`）或跨 CPU/GPU 结构体定义，同步更新 [`docs/data-structures-and-abi.md`](docs/data-structures-and-abi.md)；
    - 凡改变跨模块 Trait、ECS 钩子/关系/消息协议、RDG/RenderSystem 托管契约、开放注册表或 CI 边界规则，同步更新 [`docs/contracts-and-interfaces.md`](docs/contracts-and-interfaces.md)；
    - 凡修复或演进了已登记的审计项，同步更新 [`docs/architecture-audit.md`](docs/architecture-audit.md)，绝不保留与现实代码脱节的过时描述；
  - **文档契约与仓库整洁**：凡改动动画/移动文档必须重跑 `cargo test -p engine-uaf` 确认内嵌 JSON 图示例通过编译测试；禁止向仓库提交临时基准 `.csv` 文件。

### 11. 原子化提交、推送到远端并清理本地无用编译缓存（Commit, Push & Clean Build Cache）
- **每次重构、改进或清理任务结束前必须推送到远端，并在推送成功后清理本地无用编译缓存**：
  1. 运行 `git status --short` 与 `git diff --stat` 逐文件核查变更集（确认代码清理与**所有相关文档更新**均已包含在内）；
  2. **显式按文件路径执行 `git add <paths...>`**（严禁盲目 `git add -A` / `git add .` 误将本地未跟踪目录、`target/`、临时截图视频或 `.csv` 纳入版本库）；
  3. 提交清晰的原子化 Commit Message；
  4. 执行 **`git push origin main`**（或当前工作分支）推送至远端，确认远端同步成功；
  5. **推送成功后立即清理本地无用编译缓存**：删除 `target/debug`（含大量 `clippy`/单测/增量编译产物）、`target/release/{deps,build,incremental,.fingerprint}` 以及 `target/` 下的临时抓帧/测试输出目录（如 `target/tmp`、`target/shots`、`target/graphs` 等），**但必须保留 `target/ngx-sdk`、`target/release/citadel-studio.exe`（最新可直接运行的宿主可执行文件）与 `assets/baked_dag/` 离线烘焙缓存**，随后再向用户汇报。

---

## 二、 工作区六层 34-Crate 拓扑速查

| 层级 | 模块（共 34 个 Workspace Crate） | 核心职责边界 |
| :--- | :--- | :--- |
| **Layer 0 · 核心底座与构建** (5) | `engine-core` · `engine-gpu-abi` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` | 64 KiB `WorldMemoryArena`、代次句柄、双层标签、60 Hz 时钟、`SystemGraph<T>`、运动契约、`Trace`；零依赖 GPU 布局常量与 `dag_limits` 真源；优先级工作窃取 DAG `WorkerPool`、防饥饿 `IoPool`、`PageStreamer`、`TripleBuffer`；显存压力迟滞与无锁 `UiBridge`；Slang→SPIR-V 1.6 编译、25 结构体 C-ABI 生成与 `PerPrimitiveEXT` 字节码修补 |
| **Layer 1 · 资产、世界与仿真** (7) | `engine-assets` · `engine-procgen` · `engine-world` · `engine-physics` · `engine-mover` · `engine-uaf` · `engine-vfx` | `.ndag` v13 统一三角+SGGX 体素簇、`.vtex` v5 BC5/BC7、16 指令 SSA 材质 VM；纯数据程序化 `HiGen` 生态散布；64 KiB SoA 分块 + 32 B `EntityLocation` + 16 B 字节带 `Commands` + 32 KiB 原型/对称稀疏 ECS、三态 128 m 流送、统一 `StaticScene` + `FastGeo` 静态世界层、组件钩子与关系；同步双 `Qbvh` `QueryWorld` + 异步 LWC `RapierBackend`；Mover 2.0 确定性胶囊移动、步内 `RemainingMs`、修改器/黑板、反作用冲量与翻越；UE6 UAF 抽象骨架、模块事件波次、Pose Search、多列 `ChooserTable`、有界 `BlendStack`、`InjectionSite`、`UAFWarping` 与全身 IK；UE6 Niagara 风格粒子系统 |
| **Layer 2 · RHI、RDG 与渲染内核** (5) | `engine-rhi` · `engine-rhi-vulkan` · `engine-rdg` · `engine-render-api` · `engine-render-core` | 零 `ash` 抽象硬件契约（含 `RhiDevice`/`RhiBuffer`/`RhiImage` 与无头 `MockRhiDevice`）；Vulkan 1.3 三队列四时间线、生产端 `VulkanRhiDevice`、Sync2 屏障折叠、KHR BLAS / NV CLAS rev 4 + PTLAS rev 1、`ResourceValidation`；零 Vulkan 四阶段自动同步与双瞬态堆别名 RDG 编译器；**零 Vulkan/零 World 渲染接口包 `engine-render-api`**（`RenderSnapshot`/`RenderColumns`/`FrameColumn`/配置/物理曝光/大气/SVT/RVT/`BlackboardSlot`/`SnapshotExtensions`/`DynamicLightPacket`）；**零 `engine-world`/零 `engine-vfx`** 的 1024 m LWC `GpuSceneCache`、全 9 信号 `BlackboardSlot` 写审计、全统一 `.ndag` MegaGeometry `RayScene`（Per-Page CLAS 池 + 3 档 CLOD Cluster-BLAS + 统一蒙皮/风场 `DeformedMegaPool` + 128 m PTLAS 分区与 KHR 双级回退）、`.ndag` 共享小网格 `RootPage` 流送、SVT/RVT、560+120 `TessellationTable` 与光学 LUT |
| **Layer 3 · 去中心化渲染特性** (8) | `render-geometry` · `render-material` · `render-shadow` · `render-lighting` · `render-denoise` · `render-effects` · `render-post` · `render-ngx` | 两趟 Hi-Z + BVH8 + Mesh/SW/Nanite Tessellation/体素 DDA `VisBuffer64`（含统一 Cluster-LOD 远景 HLOD 代理与 RVT 植被踩踏）；7 桶材质分箱 + 解析/位移重心反解 + 16 B/px GBuffer + `RvtBake`；光追主阴影 / 5 级滚动 VSM；大气 LUT + HZB GTAO + MegaLights + 24 级 `WorldCache` + `Gi12`；阴影/直接光/GI/虚像反射时空降噪；混合光追反射、电介质透射、SDF 积云、PCG 与 Niagara 渲染；TAA、自动曝光、Bloom、CAS + ACES 及可选 NVIDIA NGX |
| **Layer 4 · 纯 CPU 仿真、总装与工具** (6) | `engine-sim` · `engine-runtime` · `engine-ui` · `engine-baker` · `engine-harness` · `engine-gpu-tests` | **完整纯 CPU 零 GPU 仿真与提取运行时 `engine-sim`**（`SimRuntime` 单帧物理/Mover/UAF/流送/提取、`ExtractionCache`/`RenderWorld`、`SceneHost`/`SceneBuilder`/`CpuSceneContext`/`WorldSystemGraph`/`WorldExtractor`/`HiGenRuntime`/4 域迟滞仿真）；瘦身四线程 GPU 总装根 `engine-runtime`（组合 `SimRuntime` + `RenderThread` + `StudioState` + 全生命周期 `EnginePlugin`）；非阻塞 `gpui` 主线程工作台与开放 `StudioPanel`；纯 CPU 离线 `.ndag`/`.vtex` 烘焙器；无头评测/录屏包 `engine-harness`（零 UI/UAF/Assets/RenderCore 跨层直连）；独立零生产依赖 GPU 集成与物理光学契约测试包 `engine-gpu-tests` |
| **Layer 5 · 场景包与宿主** (3) | `scene-afterlight` · `scene-meadow` · `citadel-studio` | 零 GPU 传递依赖的场景内容包 `Afterlight`（都市/武术）与 `Meadow`（四季 RVT + 曲面细分 + HiGen）；瘦身后的唯一顶层 CLI 与交互式 Studio 二进制宿主 |

---

## 三、 终端环境与标准验证命令（Windows PowerShell 5.1）

- 本仓库在 Windows 下默认运行于 **Windows PowerShell 5.1**（不支持 `&&` 或 `||`，多命令串联请使用 `; if ($LASTEXITCODE -ne 0) { exit $LASTEXITCODE }`，文件操作使用原生 PowerShell Cmdlet）。
- 临时测试输出、CSV 剖析与抓帧图片统一写入 `target/` 或会话 `scratch/` 目录，**禁止写入仓库 `docs/` 或根目录**。

```powershell
# 1. 全工作区静态检查与 Clippy 零警告门禁
cargo clippy --workspace --all-targets -- -D warnings

# 2. CI 模块依赖边界红线校验
cargo test -p engine-runtime --test module_boundaries

# 3. 核心仿真、渲染内核与全工作区测试
cargo test -p engine-core -p engine-jobs -p engine-world -p engine-physics -p engine-mover -p engine-uaf -p engine-assets -p engine-rdg -p engine-render-core

# 4. 构建 Release 并执行真机双场景 Vulkan 资源与 Sync2 屏障零故障校验
cargo build --release -p citadel-studio
.\target\release\citadel-studio.exe --scene meadow --validate-resources --benchmark 60
.\target\release\citadel-studio.exe --scene afterlight --validate-resources --benchmark 40

# 5. 推送远端成功后清理本地无用编译缓存（保留 target/ngx-sdk、target/release/citadel-studio.exe 与 assets/baked_dag）
foreach ($p in @('target/debug','target/release/deps','target/release/build','target/release/incremental','target/release/.fingerprint','target/release/examples','target/tmp','target/shots','target/graphs')) {
    if (Test-Path $p) { Remove-Item -Recurse -Force $p }
}
```

---

## 四、 技术文档体系索引

- [README.md](README.md)：项目概览、快速构建运行与真机基线
- [docs/README.md](docs/README.md)：全套技术文档总导航
- [docs/architecture.md](docs/architecture.md)：六层 34-Crate 系统架构、五线程双池并发模型与端到端单帧数据流
- [docs/data-structures-and-abi.md](docs/data-structures-and-abi.md)：核心内存数据结构、二进制资产格式与 25 项 Rust↔Slang GPU C-ABI 精确布局字典
- [docs/contracts-and-interfaces.md](docs/contracts-and-interfaces.md)：跨模块 Trait 接口契约、ECS 钩子/关系/消息协议、RDG/RenderSystem 托管契约与 CI 边界矩阵
- [docs/architecture-audit.md](docs/architecture-audit.md)：全项目架构、数据结构与接口深度审计及分级重构路线图
- `docs/modules/<crate>.md`：全部 **34 个 Workspace Crate** 逐模块源码级算法、数学公式与实现手册
