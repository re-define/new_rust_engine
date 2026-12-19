# engine-shader-build · 去中心化 Slang 编译期工具链与传递增量监听

[模块索引](../modules.md) · [包清单](../../crates/engine-shader-build/Cargo.toml) · [engine-render-core](engine-render-core.md) · [渲染架构](../rendering.md)

## 1. 模块作用与定位

`engine-shader-build` 是供 `engine-render-core` 与全部 7 个渲染功能包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）在各自 `build.rs` 中复用的共享着色器编译期辅助包：
1. **去中心化着色器归属**：取代旧架构中由 `engine-render-core/build.rs` 垄断全引擎着色器编译的模式，每个渲染包独立声明并仅编译自身管线所需的 `.slang` 入口，生成各自 `OUT_DIR/compiled_shaders.rs`。
2. **按目标传递依赖精准监听**：静态解析每个 `ShaderTarget` 的 `#include "..."` 与 `import <module>;` 传递引用图，并剥离 Windows `\\?\` 逐字路径前缀后发射 `cargo:rerun-if-changed`，确保修改某一个 `.slang` 着色器时仅触发其归属包增量重编。
3. **统一 CPU/GPU ABI 常量生成与 Mesh-to-Frag SPIR-V 修补**：编译期读取 [engine-render-core/src/layout.rs](../../crates/engine-render-core/src/layout.rs) 自动输出 `engine_layout.slang`，并行调用 `slangc` 生成 SPIR-V 1.6，并对搭配 Mesh Shader `out primitives` 的片元着色器自动注入 `PerPrimitiveEXT` 装饰。

---

## 2. 核心架构与文件布局

单文件零外部依赖（纯 Rust `std`）实现 [crates/engine-shader-build/src/lib.rs](../../crates/engine-shader-build/src/lib.rs)：

| 核心类型 / 函数 | 设计职责 |
| --- | --- |
| `ShaderTarget` | 描述单个着色器入口：`cs(name)`（默认 `cs_main`）、`cs_entry(name, source, entry)`、`raster(symbol, source, entry, stage, output_stem, per_primitive)`，支持链式 `.precise()`（追加 `-fp-mode precise`）与 `.output_stem(...)` |
| `compile_crate_shaders(&[ShaderTarget])` | 完整构建入口：发射传递监听指令、写入 `engine_layout.slang`、校验输出文件名与常量符号唯一性、按 `NUM_JOBS.clamp(1, 6)` 启动作用域线程池并行调用 `slangc`，最后输出 `OUT_DIR/compiled_shaders.rs` |
| `write_engine_layout(out_dir)` | 通过 `#[path = "../../engine-render-core/src/layout.rs"]` 共享 Rust 常量与 `cluster_args`/`feedback`/`culling`/`draw_flags`/`svt`/`lighting_stride` 步长定义，生成 `OUT_DIR/engine_layout.slang` 供 `-I $OUT_DIR` 引入 |
| `emit_transitive_shader_watches` & `clean_watch_path` | 深度遍历各目标源文件的 `#include "..."` 与 `import foo.bar;`（映射为 `foo/bar.slang`），经 `canonicalize` 并剥离 Windows `\\?\` 前缀后输出精准 `cargo:rerun-if-changed`，额外监听 `build.rs`、`layout.rs`、`engine-assets/src/dag_bvh/limits.rs` 与环境变量 `SLANGC` |
| `inject_per_primitive_ext(bytes, locations)` | 解析 SPIR-V 1.6 二进制字流，按需补齐 `OpCapability MeshShadingEXT`（5283）、`OpExtension "SPV_EXT_mesh_shader"`，并对指定 `Location` 的 `Input` 变量插入 `OpDecorate %var PerPrimitiveEXT`（5271） |

---

## 3. 编译期构建流水线

```mermaid
flowchart TD
  BRS["各渲染包 build.rs\n调用 compile_crate_shaders(&targets)"] --> WATCH["1. 传递依赖扫描 (emit_transitive_shader_watches)\n递归解析 #include / import + 剥离 Windows 逐字路径前缀\n输出精确 cargo:rerun-if-changed"]
  WATCH --> ABI["2. 导出共享 ABI 头文件\n读取 layout.rs → 写入 OUT_DIR/engine_layout.slang"]
  ABI --> CHECK["3. 校验所有 target.output 与 target.symbol 唯一"]
  CHECK --> PAR["4. std::thread::scope 并行调用 slangc (workers = NUM_JOBS.clamp(1, 6))\n-target spirv -profile spirv_1_6\n-matrix-layout-column-major -fvk-use-scalar-layout\n(可选 -fp-mode precise)"]
  PAR --> PATCH["5. 按需修补 Mesh→Frag SPIR-V\ninject_per_primitive_ext 注入 MeshShadingEXT 与 PerPrimitiveEXT"]
  PATCH --> GEN["6. 生成 OUT_DIR/compiled_shaders.rs\npub const SYMBOL: &[u8] = include_bytes!(...)"]
```

- **自定义编译器路径**：支持通过环境变量 `SLANGC` 覆盖默认 `slangc` 可执行路径（`cargo:rerun-if-env-changed=SLANGC`）。
- **全工作区着色器目标分布**：
  - `engine-render-core`：1 个计算目标（`ray_skin`）
  - `render-geometry`：20 个目标（11 计算 + 9 光栅阶段）
  - `render-material`：11 个计算目标
  - `render-shadow`：20 个目标（13 计算 + 7 光栅阶段）
  - `render-lighting`：66 个计算目标（58 基础 + 8 光追查询）
  - `render-denoise`：3 个计算目标
  - `render-effects`：14 个计算目标（10 基础 + 4 光追查询）
  - `render-post`：8 个计算目标

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | 无（编译期直接通过 `#[path]` 引用 `engine-render-core/src/layout.rs`） |
| 外部依赖 | 无（纯 Rust 标准库） |
| `[build-dependencies]` 使用者 | [engine-render-core](engine-render-core.md)、[render-geometry](render-geometry.md)、[render-material](render-material.md)、[render-shadow](render-shadow.md)、[render-lighting](render-lighting.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-post](render-post.md) |

---

## 5. 验证命令

```powershell
# 编译检查零依赖构建辅助库
cargo check --locked -p engine-shader-build
# 验证单个渲染包着色器增量编译（仅重编该包及其传递着色器）
cargo check --locked -p render-material
```
