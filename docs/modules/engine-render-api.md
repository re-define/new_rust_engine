# `engine-render-api` — 零 Vulkan 场景面向与跨渲染特性契约层

- **所属层级**：Layer 2A — 后端无关渲染 API 与数据契约层（Zero-Vulkan Scene & Cross-Feature Render Contract）
- **Crate 路径**：`crates/engine-render-api`
- **工作区依赖**：`engine-core`、`engine-gpu-abi`、`engine-assets`、`engine-telemetry`、`engine-rhi`、`engine-rdg`（**零 `engine-rhi-vulkan`、零 `ash`、零 `engine-world`、零 `engine-render-core`、零 `render-*`**，由 `module_boundaries.rs` 永久强制守护）。

---

## 1. 模块职责与架构定位

`engine-render-api` 将原本耦合在重型渲染运行时 `engine-render-core` 中的**纯数据、纯算法、后端无关渲染契约**独立剥离，彻底切断场景包（`scene-*`）和纯 CPU 仿真层向 Vulkan 驱动与渲染器实现的依赖泄漏：

1. **GPU 共享 C-ABI 与相机投影（`abi.rs`）**：承载 `GpuCamera` (864 B)、`GpuDrawInstance` (96 B)、`GpuInstancePatch` (100 B)、`GpuMaterial` (240 B)、`GpuMeshTableEntry` (40 B)、`GpuPrevModel` (48 B)、`GpuLight` (64 B)、`GpuAssemblyPart` (64 B)、`GpuVisFrameDesc` (200 B)、`GpuVsmFrame` (176 B)、`GpuFeedbackPacket` (568 B) 以及 `CameraSnapshot`（Reverse-Z 无限远投影与 5 平面视锥提取），由 `engine-render-core` 编译期统一校验 Rust↔Slang 布局一致性。
2. **视图选项与渲染特性协商（`config.rs`、`exposure.rs`、`atmosphere.rs`）**：集中定义 `RenderConfig`、`RenderOptions`、`GeometryTuning`、各类渲染模式枚举（`ShadowMode` / `SecondaryRays` / `DirectMode` / `IndirectMode` / `CloudMode` / `ParticleMode` / `PcgMode` 等）、ISO 12232 EV100 物理相机曝光模型 `CameraExposure`，以及 80 B `GpuAtmosphereParams` / 96 B `AtmosphereFrame` / 112 B `GpuStylizedParams`。
3. **强类型逻辑产物、黑板槽位与开放需求协商（`products.rs`）**：单一真相源定义 80+ 零开销强类型 `prod::*` 产物令牌、元素类型绑定的 `BufferKey<T>`（`buf::*`）、将 `GraphProduct` 绑定至具体载荷类型的强类型黑板契约 `BlackboardSlot`（内置 `GtaoSlot`、`BloomSlot`、`TaaHistorySlot`、`ReflectionScratchSlot`），以及栈内联 16 槽零堆分配的开放式 `DemandSet` / `RenderDemand`（`demand::*`）。
4. **不可变列式快照数据模型与扩展包（`snapshot.rs`、`extractor.rs`）**：提供纯零 Vulkan、零 `engine-world` 的 `RenderSnapshot`、`RenderScene`、`RenderColumns`/`RenderView`/`RenderItem`、`SnapshotBuffers`、`GpuLightHistory` (8 B)、`FrameColumn<T>`/`SkinSlices` 与 `RenderPageStats`；配套提供低成本 `Arc` 克隆的 `SnapshotExtensions`（`TypeId -> Arc<dyn Any + Send + Sync>`）以及与 `engine-vfx` 零耦合的 `DynamicPointLight` / `DynamicLightPacket`，承载 `WorldExtractor` 产出的不可变每帧子系统包（VFX 粒子与动态点光源、RVT 及自定义插件），彻底消除 `RenderScene` 硬编码字段克隆与 `engine-render-core -> engine-world / engine-vfx` 依赖。
4. **CPU 分页策略与虚拟纹理契约（`paging.rs`、`vt.rs`、`rvt.rs`）**：提供 `PageBudgets`、`PageLru`、`QualityScale`、`TableRanges`、`FEEDBACK_*`，SVT 64 B 描述符与 8 步时间淡入页表编码，以及完整的 UE6 风格 Runtime Virtual Texture CPU 状态机（`RvtWorld`、`RuntimeVirtualTexture`、`GpuRvtStamp` 64 B、`GpuRvtVolume` 96 B、`GpuRvtVolumeTable` 400 B）。
5. **后端无关重建插件接口（`reconstruction.rs`）**：定义 `ReconstructionProvider`、`Reconstruction`、`ReconstructionFrame`、`RayGuides` 与 Halton `jitter`，允许第三方超分/光追重建插件（如 `render-ngx`）仅通过 `NativeDeviceHandle` 对接而零污染渲染内核。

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
├── products.rs       # prod::*, buf::*, demand::*, BufferKey<T>, DemandSet, RenderDemand
├── reconstruction.rs # ReconstructionProvider, Reconstruction, RayGuides 与 Halton jitter
├── rvt/              # RvtWorld, RuntimeVirtualTexture 与脏页旋转状态机 (mod.rs, abi.rs 64/96/400B GPU 结构体, world.rs, tests.rs)
├── snapshot.rs       # RenderSnapshot, RenderScene, RenderBatch, SnapshotBuffers, GpuLightHistory, RenderPageStats
│   ├── columns.rs    # RenderColumns 不可变列式几何/材质/64 B RenderTransform (DVec3 + Mat3)/包围球/蒙皮/运动历史切片视图
│   └── frame_column.rs # FrameColumn<T> / SkinSlices 代际分页稀疏表 (含 FAST_GEO_GEN_BIT 隔离命名空间)
└── vt.rs             # GpuVtDescriptor, SvtRuntimeStats, SVT 键/页表编码与 8 步淡入状态机
```

---

## 3. 相关文档

- 渲染线程宿主与持久 GPUScene：[engine-render-core.md](engine-render-core.md)
- 跨语言 C-ABI 布局字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- 跨模块边界与接口契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
