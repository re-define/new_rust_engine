# `engine-render-api` — 零 Vulkan 场景面向与跨渲染特性契约层

- **所属层级**：Layer 2A — 后端无关渲染 API 与数据契约层（Zero-Vulkan Scene & Cross-Feature Render Contract）
- **Crate 路径**：`crates/engine-render-api`
- **工作区依赖**：`engine-core`、`engine-gpu-abi`、`engine-assets`、`engine-telemetry`、`engine-rhi`、`engine-rdg`（**零 `engine-rhi-vulkan`、零 `ash`、零 `engine-world`、零 `engine-render-core`、零 `render-*`**，由 `module_boundaries.rs` 永久强制守护）。

[页反馈解码](../../crates/engine-render-api/src/paging.rs)按 8 字节记录作未对齐读取。首对保留给失败计数，后续排除零键并按优先级降序、键升序输出。CPU 和 GPU 的记录格式不变。

---

## 1. 模块职责与架构定位

`engine-render-api` 将原本耦合在重型渲染运行时 `engine-render-core` 中的**纯数据、纯算法、后端无关渲染契约**独立剥离，彻底切断场景包（`scene-*`）和纯 CPU 仿真层向 Vulkan 驱动与渲染器实现的依赖泄漏：

1. **GPU 共享 C-ABI 与相机投影（`abi.rs`）**：承载 `GpuCamera` (864 B)、`GpuDrawInstance` (96 B)、`GpuInstancePatch` (100 B)、`GpuMaterial` (240 B)、`GpuMeshTableEntry` (40 B)、`GpuPrevModel` (48 B)、`GpuLight` (64 B)、`GpuAssemblyPart` (64 B)、`GpuVisFrameDesc` (200 B)、`GpuVsmFrame` (176 B)、`GpuFeedbackPacket` (568 B) 以及 `CameraSnapshot`（Reverse-Z 无限远投影与 5 平面视锥提取），由 `engine-render-core` 编译期统一校验 Rust↔Slang 布局一致性。
2. **视图选项与渲染特性协商（`config.rs`、`exposure.rs`、`atmosphere.rs`）**：集中定义 `RenderConfig`、`RenderOptions`、`GeometryTuning`、各类渲染模式枚举（`ShadowMode` / `SecondaryRays` / `DirectMode` / `IndirectMode` / `CloudMode` / `ParticleMode` / `PcgMode` 等）、ISO 12232 EV100 物理相机曝光模型 `CameraExposure`，以及 80 B `GpuAtmosphereParams` / 96 B `AtmosphereFrame` / 112 B `GpuStylizedParams`。 `GpuStylizedParams::penumbra_enabled()` 统一判断明暗交界线强度是否超过 0.001，供渲染图声明和显示历史判断共用。未增加 GPU 字段。
3. **强类型逻辑产物、黑板槽位与开放需求协商（`products.rs`）**：单一真相源定义 80+ 零开销强类型 `prod::*` 产物令牌、元素类型绑定的 `BufferKey<T>`（`buf::*`）、将 `GraphProduct` 绑定至具体载荷类型的强类型黑板契约 `BlackboardSlot`（内置 `GtaoSlot`、`BloomSlot`、`TaaHistorySlot`、`ReflectionScratchSlot`），以及栈内联 16 槽零堆分配的开放式 `DemandSet` / `RenderDemand`（`demand::*`）。
4. **不可变列式快照数据模型与扩展包（`snapshot.rs`、`extractor.rs`）**：提供纯零 Vulkan、零 `engine-world` 的 `RenderSnapshot`、`RenderScene`、`RenderColumns`/`RenderView`/`RenderItem`、`SnapshotBuffers`、`GpuLightHistory` (8 B)、`FrameColumn<T>`/`SkinSlices` 与 `RenderPageStats`；配套提供低成本 `Arc` 克隆的 `SnapshotExtensions`（`TypeId -> Arc<dyn Any + Send + Sync>`）以及与 `engine-vfx` 零耦合的 `DynamicPointLight` / `DynamicLightPacket`，承载 `WorldExtractor` 产出的不可变每帧子系统包（VFX 粒子与动态点光源、RVT、HUD 及自定义插件），彻底消除 `RenderScene` 硬编码字段克隆与 `engine-render-core -> engine-world / engine-vfx` 依赖。
5. **CPU 分页策略与虚拟纹理契约（`paging.rs`、`vt.rs`、`rvt/mod.rs`）**：提供 `PageBudgets`、`PageLru`、`QualityScale`、`TableRanges`、`FEEDBACK_*`，SVT 64 B 描述符与 8 步时间淡入页表编码，以及完整的 UE6 风格 Runtime Virtual Texture CPU 状态机（`RvtWorld`、`RuntimeVirtualTexture`、`GpuRvtStamp` 64 B、`GpuRvtVolume` 96 B、`GpuRvtVolumeTable` 400 B）。
6. **后端无关重建插件接口（`reconstruction.rs`）**：定义 `ReconstructionProvider`、`Reconstruction`、`ReconstructionFrame`、`RayGuides` 与 Halton `jitter`，允许第三方超分/光追重建插件（如 `render-ngx`）仅通过 `NativeDeviceHandle` 对接而零污染渲染内核。

---

## 2. 真实源码目录结构

```text
crates/engine-render-api/src/
├── lib.rs            # 统一导出全部零 Vulkan 渲染 API 与契约符号
├── abi.rs            # 跨 CPU/GPU 共享 C-ABI 结构体、位打包辅助与 CameraSnapshot
├── atmosphere.rs     # GpuAtmosphereParams, GpuStylizedParams, AtmosphereFrame 周期性云层平流
├── config.rs         # RenderConfig, RenderOptions, GeometryTuning, RayDemand 与模式枚举
├── exposure.rs       # CameraExposure (Auto / Fixed / Physical ISO 12232 EV100)
├── extractor.rs      # SnapshotExtensions 类型安全不可变每帧快照扩展包
├── paging.rs         # PageBudgets, PageLru, QualityScale, FEEDBACK_* 与 read_feedback
├── paging/ranges.rs  # TableRanges 有界 GPU 表片段分配与左右合并
├── products.rs       # prod::*, BufferKey<T>, BlackboardSlot 与内建槽位契约
│   ├── buf.rs        # buf::* 强类型 GPU 缓冲键与布局标记
│   └── demands.rs    # RenderDemand, demand::* 与栈内联 16 槽 DemandSet
├── reconstruction.rs # ReconstructionProvider, Reconstruction, RayGuides 与 Halton jitter
├── rvt/              # Runtime Virtual Texturing (UE6 风格世界印记与 CPU 页表状态机)
│   ├── mod.rs        # RVT 契约统一重导出
│   ├── abi.rs        # GpuRvtStamp (64 B), GpuRvtVolume (96 B), GpuRvtVolumeTable (400 B) 与配置描述符
│   ├── world.rs      # RvtWorld 游戏线程卷注册、静态/动态印记环形池与每帧命令包提取
│   ├── page_table.rs # RuntimeVirtualTexture 渲染线程 CPU 页表、LRU 淘汰与脏页旋转烘焙调度
│   └── tests.rs      # RVT 祖先回退、脏页旋转、LRU 淘汰与多卷印记单元测试
├── snapshot.rs       # RenderSnapshot, RenderScene, RenderBatch, SnapshotBuffers, GpuLightHistory, RenderPageStats
│   ├── columns.rs    # RenderColumns 不可变列式几何/材质/64 B RenderTransform (DVec3 + Mat3)/包围球/蒙皮/运动历史切片视图
│   └── frame_column.rs # FrameColumn<T> / SkinSlices 代际分页稀疏表 (含 FAST_GEO_GEN_BIT 隔离命名空间)
└── vt.rs             # GpuVtDescriptor, SvtRuntimeStats, SVT 键/页表编码与 8 步淡入状态机
```

---

## 3. 帧快照和页反馈约定

- `RenderScene::batch_refs` 保持提交顺序。`instance_batches` 与 `instances` 共用同一个范围解析逻辑。共享页覆盖整页，瞬态批次仅访问声明的行区间。`static_frame` 单独计数。
- `FrameColumn<T>` 通过 `FAST_GEO_GEN_BIT` 选择独立的 ECS 或 FastGeo 页目录，每页 256 个行号。查询核对完整代次，交换删除后只更新被移动元素的行号，清空列时保留分页空间。
- `SnapshotExtensions` 每种具体类型只保存一个 `Arc`。克隆快照时复制目录并共享载荷。在下一帧替换或移除同类型载荷，不影响渲染线程仍持有的上一帧。`insert_arc` 接受已分配的共享载荷。自定义提取器以同一接口放入 [`HudFrame`](engine-hud.md)。运行时追加诊断图元时保留提取器共享的原列表，[render-post](render-post.md) 从同一类型槽读取本帧图元。该 API 包无需依赖 HUD 实现。
- `read_feedback` 允许字节切片带非对齐偏移。首项保留探测失败数，后续请求按优先级降序、键升序排列。
- RVT 静态印记最多占 256 个总槽位的一半。静态或动态印记占用最后一个可用名额后，下一次成功写入会先淘汰最早的动态印记，对原目标卷及新目标卷分别标记脏区。清理单个卷只撤销该卷对应的遮罩位，保留其他卷的共享印记。
- `RvtWorld::invalidate_all` 用于烘焙输入变化，例如地表积雪的高度区间。对支持动态覆层的 Toon 调色板，采样器逐帧读取 `RenderConfig.world_surface` 中的干地调色矩阵、`palette_weight`、积雪覆盖率及色调，更新这些值无需整卷失效。材质注册表的修改由渲染线程跟踪，场景无需重复提交同一失效请求。

### 3.1 诊断请求

[`RenderConfig`](../../crates/engine-render-api/src/config.rs) 把整图、时间线、像素回读和显存预算分成独立选项。

| 请求 | 渲染端行为 |
| --- | --- |
| `capture_graph` | 导出系统、GPU 节点与读写边、提交批次及瞬态资源甘特图。 |
| `capture_timeline` | 仅要求导出瞬态图像与缓冲的甘特条。默认关闭。Studio 打开 `timeline` 面板时由运行时为本帧开启。 |
| `capture_visibility` | 同步回读画面时额外取得每像素 64 位的可见性信息。 |
| `gpu_memory_budget_bytes` | 调节显存压力诊断阈值。零表示不指定本地阈值，页池容量由实际流送和 `page_budgets` 决定。 |

普通帧无需复制甘特条中的资源名称。无论是否捕获图，仍可取得瞬态堆字节数、节省字节数与缓存命中次数。

### 3.2 光追后端的配置时机

`RenderOptions::ray_backend` 在 GPU 场景创建时绑定。`Auto` 按设备能力选取加速结构，`KhrTlas` 禁用分区顶层，`StandardKhr` 同时禁用 NV 簇加速与分区顶层。更换后端需重新加载场景。运行中的 `shadow`、`rays`、`ray_wind` 仍可按帧调整，分别决定主阴影、二次射线需求和植被风动策略。

默认 `SecondaryRays::Auto` 搭配 `SurfaceMode::Hybrid` 时，反射先在屏幕空间查找，缺失或置信度不足才交给硬件补查。无可用硬件查询时仅走屏幕路径。`Mega` 也先查屏幕，但要求支持硬件。`Hardware` 跳过预查，硬件命中经校验后仍可复用屏幕光照。`--reflections screen` 只限制反射，`--rays screen` 限制所有二次表面查询。GI、透射与局部可见性仍由 `SecondaryRays::screen_first` 决定是否预查。

---

## 4. 相关文档

- 渲染线程宿主与持久 GPUScene：[engine-render-core.md](engine-render-core.md)
- 跨语言 C-ABI 布局字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- 跨模块边界与接口契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
