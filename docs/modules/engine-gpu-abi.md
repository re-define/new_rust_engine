# `engine-gpu-abi` 模块技术文档

> **架构层级**：Layer 0 — 零依赖跨 CPU/GPU 布局常量与 Cluster DAG 硬限制单源底座  
> **物理路径**：[`crates/engine-gpu-abi/`](../../crates/engine-gpu-abi/)

---

## 1. 模块定位与核心职责

`engine-gpu-abi` 是工作区最底层的**零外部依赖纯常量 Crate**，作为 `engine-assets`、`engine-shader-build`、`engine-render-core` 以及全部 7 个核心 `render-*` 特性包的共享 ABI 单一真相源：

1. **彻底根除跨 Crate `#[path = "..."]` 源码偷渡**：取代历史遗留的 `engine-shader-build` 与 `engine-render-core/build.rs` 跨包 `#[path = "../../engine-render-core/src/layout.rs"]` 引用，使 Cargo 通过原生依赖 DAG 自动追踪常量变更并触发精确重编。
2. **Cluster DAG 拓扑硬限制单源化（`dag_limits`）**：统一定义 `MAX_MESHLET_VERTS = 128`、`MAX_MESHLET_TRIS = 128` 与 `MAX_BVH_FANOUT = 8`，同步约束离线 `.ndag` 烘焙器、Mesh Shader 共享内存布局与 24.8 软光栅。
3. **跨语言 GPU 缓冲区、间接参数、反馈表与标志位常量字典**：定义 `GPU_MAX_INSTANCES (131_072)`、`GEOM_STREAM_BANK_PAGES = 256`（支撑 `8 × 32 MiB` 按需 `.ndag` 流式页池 Bank 表寻址）、Froxel 光源网格、5 级 VSM 宽度、1,296 B `cluster_args` 间接字偏移表、`GpuFeedbackPacket`、开放寻址流式反馈哈希表 `FEEDBACK_BYTES (32,776 B)`、按域拆分的 6 组标志子模块（`camera_flags`/`world_light`/`world_cache`/`radiance_cache`/`irradiance_field`/`instance_flags`，并统一由 `draw_flags` 重导出）、`culling` 开关位、SVT/RVT、Nanite 细分查表，以及带编译期 `<= u32::MAX` 守卫的 `TOP_LEVEL_SLANG` 与 `ALL_SLANG_TABLES` 单源表（供 `engine-shader-build` 零手工镜像生成 `engine_layout.slang`）。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 依赖**：**无任何外部或工作区依赖**。
- **下游消费方**：
  - `engine-assets`：`src/dag_bvh.rs` 直接重导出 `engine_gpu_abi::dag_limits::*`；
  - `engine-shader-build`：构建期调用 `engine_gpu_abi::emit_slang()` 生成 `OUT_DIR/engine_layout.slang` 并引用其数组维度常量校验 25 个 `SHARED_STRUCTS`；
  - `engine-render-core`：`lib.rs` 通过 `pub use engine_gpu_abi as layout;` 透明公开，且 `build.rs` 通过 `[build-dependencies]` 直接使用 `NOISE_TILE_SIDE` 等常量烘焙 STBN 蓝噪声图集。

| 源码文件 | 核心导出项 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-gpu-abi/src/lib.rs) | `dag_limits`、`cluster_args`、`feedback`、`draw_flags`、`culling`、`emit_slang()` 及全部 GPU 网格/阴影/细分/噪声布局常量 | 跨 Rust 与 Slang 的纯编译期常量真源与 `engine_layout.slang` 生成器 |

---

## 3. 相关文档

- 着色器构建与 25 结构体代码生成：[engine-shader-build.md](engine-shader-build.md)
- 全引擎数据结构与跨语言 ABI 字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
