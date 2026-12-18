# render-geometry · 两阶段 Hi-Z 遮挡剔除与混合硬件/软光栅 64-bit VisBuffer

[模块索引](../modules.md) · [包清单](../../crates/render-geometry/Cargo.toml) · [NDAG 剔除流程](../ndag-culling.md) · [CLOD 原理](../clod.md)

## 1. 模块作用与定位

`render-geometry` 是每帧渲染管线的第一道几何可见性关卡，负责在海量放置和复杂几何下高效地把全场景三角网格、Paged Cluster DAG 网格簇与微体素砖块光栅化到紧凑的 **64-bit Visibility Buffer（`vis64_buf`）** 与 **Reverse-Z 深度缓冲（`depth_reverse_z`）** 中，并同时产出供下一帧和屏幕空间光追使用的 **Hi-Z 深度金字塔**：
1. **两阶段遮挡剔除（`Main` + `Recovery`）**：先用上一帧 Hi-Z 剔除并光栅化主力可见几何，基于本次结果生成中段 `HiZMid` 后，对被误剔除的延迟实例/簇执行二次遮挡重测与补绘，彻底消除转角空洞与闪缺。
2. **四路混合光栅化**：统一支持传统顶点/片元间接绘制（并行二级命令缓冲）、`VK_EXT_mesh_shader` 硬件三角簇、计算着色器软件细小三角光栅化、以及微体素砖块的按深度桶排序硬件/软件光栅化。
3. **几何流送反馈**：在簇遮挡阶段自动标记命中页与缺失细分页，驱动 `GeometryStreamingSystem` 下帧异步拉取 128 KiB 流送页。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [schedule.rs](../../crates/render-geometry/src/schedule.rs) | `VisibilityStage`（13 变体）、`add_visibility_systems` | 向 `RenderSystemGraph` 注册完整两阶段可见性流水线；根据 `supports_mesh_shader` 与活跃实例数动态启用簇路径，并在 `scene.rays.surface() != 0` 时打开最近深度半金字塔生成 |
| [lib.rs](../../crates/render-geometry/src/lib.rs) | `Phase`（`Main` / `Recovery`）、`RasterLists`、`Geometry` | 封装 `InstancePatches`（将 `dirty_patches_buf` 散列写入 `instances_gpu_buf`）、`VisibilityClear`（清零 `vis64_buf`、桶计数与反馈缓冲）、深度前缀和及砖块桶散列 |
| [culling.rs](../../crates/render-geometry/src/culling.rs) | `instances`、`seed`、`traverse`、`occlusion` | 传统实例视锥+Hi-Z 剔除、`ClusterInstancesSeedPass`、多层级间接 8 路 BVH 遍历（`BvhPass::{Main,Recovery}`）、以及将簇分流到 HW 不透明/镂空三角、SW 三角、HW/SW 砖块桶并写入流送反馈 |
| [raster.rs](../../crates/render-geometry/src/raster.rs) | `hardware`、`software`、`hiz` | `hardware` 在动态渲染 Pass 内结合并行 `record_depth_batches` 二级命令缓冲与 `mesh_shader_fn` 间接簇/砖块绘制；`software` 以 `ComputeAtomicOverlap` 原子写入 `vis64_buf`；`hiz` 逐 Mip 生成最大/最近深度金字塔 |
| [push.rs](../../crates/render-geometry/src/push.rs) | 12 个带编译期大小断言的 `#[repr(C)]` Push 常量结构体 | 严格对齐所有剔除、前缀和、软/硬光栅与 Hi-Z Slang 着色器的 16B–128B Push 参数 |

---

## 3. 帧内执行顺序（全部位于 `RdgQueue::Graphics`）

```mermaid
flowchart TD
  P0["InstancePatches (按需) → VisibilityClear"] --> M1["Phase::Main<br/>InstanceCull → ClusterSeed → ClusterTraversal (BVH8) → ClusterOcclusion"]
  M1 --> M2["DepthPrefix → SortSoftBricks & SortHardwareBricks"]
  M2 --> M3["HardwareRaster (传统并行 CB + MeshShader) → SoftTriangles & SoftBricks"]
  M3 --> H1["HiZMid (逐 Mip 生成中段遮挡金字塔)"]
  H1 --> R1["Phase::Recovery<br/>InstanceRecovery → ClusterRecovery → ClusterRetest → RecoveryDepthPrefix → Sort"]
  R1 --> R2["RecoveryHardwareRaster → RecoverySoftTriangles & RecoverySoftBricks"]
  R2 --> H2["HiZFinal (生成最终 Hi-Z + 可选最近深度半金字塔，标记外部持久输出)"]
```

- 下游消费关系：`render-material` 的 `MaterialCount` 与 `render-shadow` 的 `VsmMark` 均以 `.after(&["HiZFinal"])` 为显式屏障读取最终 `vis64_buf` 与深度金字塔。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 外部依赖 | `anyhow`、`ash`、`bytemuck` |
| 禁止依赖（CI 强制） | 任何其他 `render-*` 包与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 对照开启/关闭 NDAG 分层遮挡的提交三角形数与 Pass 耗时
cargo run --release --locked -p citadel-studio -- --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz all --gpu-profile target/hiz_all.csv
cargo run --release --locked -p citadel-studio -- --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz none
# 在有 Vulkan 环境的机器上运行 NDAG 回归测试
cargo test --release --locked -p citadel-studio ndag -- --ignored --test-threads=1
```
