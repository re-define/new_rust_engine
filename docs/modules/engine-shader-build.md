# `engine-shader-build` 模块技术文档

> **架构层级**：Layer 0 — 构建期去中心化 Slang → SPIR-V 1.6 编译器、Rust ↔ Slang C-ABI 代码生成器与 SPIR-V 字节码注入器  
> **物理路径**：[`crates/engine-shader-build/`](../../crates/engine-shader-build/)

---

## 1. 模块定位与核心职责

`engine-shader-build` 是**零外部 Crate 依赖**的构建脚本支持库（仅出现在 `engine-render-core` 与 7 个 `render-*` 特性包的 `[build-dependencies]` 中），确保工作区构建期能够最先秒级编译构建工具并去中心化并行构建各特性包自有着色器：

1. **单一真源常量导出（`write_engine_layout`）**：直接遍历 `engine_gpu_abi::ALL_SLANG_TABLES` 生成 `OUT_DIR/engine_layout.slang`（零手工镜像表）。
2. **25 + 4 个跨语言 GPU 结构体 C-ABI 生成与编译期校验（`write_engine_structs`）**：从声明式 `SHARED_STRUCTS`（25 项核心渲染结构体）与 `VFX_STRUCTS`（4 项 Niagara VFX 结构体）同时生成 `OUT_DIR/engine_structs.slang`、`OUT_DIR/vfx_structs.slang` 及按需编译期 `size_of` + 逐字段 `offset_of!` 静态断言文件（`engine_struct_checks.rs` 由 `engine-render-core` 校验，`vfx_struct_checks.rs` 由 `render-effects` 校验）。
3. **传递依赖扫描、多线程 `slangc` 编译与 SPIR-V Push Constant 反射校验（`compile_crate_shaders` / `reflect_push_constant_bytes`）**：递归追踪 `.slang` 的 `#include` / `import` 依赖闭包，按 `spirv_1_6` + Vulkan Scalar Layout 并行编译，从每个编译后的 SPIR-V 二进制直接反射 `StorageClass::PushConstant` 字节跨度、强制断言 `<= 128 B`，并在 `OUT_DIR/compiled_shaders.rs` 同步导出字节切片与 `<SYM>_PUSH_BYTES` 编译期常量。
4. **SPIR-V 二进制级 `PerPrimitiveEXT` 修补（`inject_per_primitive_ext`）**：为消费 Mesh Shader 逐图元属性的 Fragment Shader 自动注入 `SPV_EXT_mesh_shader` 扩展、`MeshShadingEXT` 能力与 `PerPrimitiveEXT` 输入修饰符。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 依赖**：工作区内仅依赖零外部依赖的 Layer 0 常量包 `engine-gpu-abi`（彻底移除历史 `#[path = "../../engine-render-core/src/layout.rs"]` 跨包偷渡，使 Cargo 通过原生依赖 DAG 自动追踪常量变更）。

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-shader-build/src/lib.rs) | `ShaderTarget`（含 `.define(k, v)` / `.precise()`）、`compile_crate_shaders`、`compile_crate_shaders_with_struct_checks`、`compile_crate_shaders_with_vfx_struct_checks` | 编译目标 DSL、依赖追踪、无固定线程上限的动态窃取并行 `slangc` 驱动与内联 SPIR-V Push Constant 反射 |
| [`src/spirv.rs`](../../crates/engine-shader-build/src/spirv.rs) | `inject_per_primitive_ext`、`reflect_push_constant_bytes` | 共享 32 位 SPIR-V 字流解码器、Push Constant 字节跨度编译期反射校验（`<= 128 B`）与 `PerPrimitiveEXT` 字节码重写器 |
| [`src/structs.rs`](../../crates/engine-shader-build/src/structs.rs) | `FieldType`、`FieldSpec`、`StructSpec`、`SHARED_STRUCTS` (25 项)、`VFX_STRUCTS` (4 项)、`write_engine_structs` | Vulkan Scalar Layout 对齐规则检验、`engine_structs.slang`/`vfx_structs.slang` 与 Rust `offset_of!` 断言单源生成 |

---

## 3. 核心数据结构与 Vulkan Scalar Layout 不变量

### 3.1 `ShaderTarget` 编译目标描述符

- `ShaderTarget::cs(source)` / `ShaderTarget::cs_entry(symbol, source, entry)`：定义 Compute 着色器入口（`source` 为相对于 `shaders/` 的分类路径，如 `"geometry/hiz_build"`，`cs()` 自动提取末段文件名生成 `HIZ_BUILD_COMP` 与 `hiz_build.comp.spv`）；链式 `.precise()` 开启 `-fp-mode precise` 严格 IEEE-754 浮点模式（用于 24.8 定点软件光栅与 Nanite 细分拆分/光栅，杜绝跨阶段 FMA 收缩裂缝）；链式 `.define(key, value)` 直接透传 `-D KEY=VAL` 宏定义给 `slangc`（替代 10 个单行 `#define` 包装 `.slang` 文件）。
- `ShaderTarget::raster(symbol, source, entry, stage, output, per_primitive)`：定义 `vertex` / `mesh` / `fragment` 阶段目标及需要打 `PerPrimitiveEXT` 修饰符的 `Location` 索引列表。

### 3.2 Vulkan Scalar Layout (`-fvk-use-scalar-layout`) 严格零填充规则

在 `structs.rs` 中，所有 `F32`、`U32`、`Float2`、`Float3`、`Float4`、`Int3`、`Uint4`、`Float4x4` 的标量对齐均为 **4 B**，唯独 `U64`（64 位 Buffer Device Address）对齐为 **8 B**。生成器对全部 **25 个共享结构体**（从 24 B `VertexData`、32 B `GpuVoxelBrick`、64 B `GpuBvhNode`/`GpuMeshlet`/`GpuAssemblyPart`、96 B `GpuDrawInstance`/100 B `GpuInstancePatch`、176 B `GpuVsmFrame`、240 B `GpuMaterial` 到 864 B `GpuCamera`，完整字节表见 [`docs/data-structures-and-abi.md`](../data-structures-and-abi.md)）强制执行两项静态不变量：

$$
\forall f_k:\; \text{offset}(f_k) \bmod \text{align}(f_k) = 0, \qquad
\text{total\_size} \bmod \max_k \text{align}(f_k) = 0
$$

即**零隐式内部填充、零隐式尾部填充**；任何填充字必须显式声明在 Schema 中，并在 `engine-render-core` 编译时由 `std::mem::offset_of!` 逐字段静态锁定。

---

## 4. 核心算法与实现机制

### 4.1 传递着色器依赖闭包扫描与并行 `slangc` 调度

1. **DFS 依赖扫描（`collect_transitive_shader_watches` / `emit_transitive_shader_watches`）**：从目标列表的分类路径 `.slang` 文件出发（全仓 181 个着色器按功能与用途划分为 `core/`、`sampling/`、`raytracing/`、`geometry/`、`material/`、`shadow/`、`lighting/{,direct,world_cache,radiance,gi}/`、`denoise/`、`effects/`、`post/`、`tests/` 共 11 个顶层目录，根目录零平铺文件），逐行解析 `#include "..."`（优先当前目录，回退至 `shaders/` 根目录）与 `import foo.bar;`（映射为 `shaders/foo/bar.slang`），**仅对物理存在的源码文件（`path.is_file()`）** 剥离 Windows `\\?\` Verbatim 前缀后输出 `cargo:rerun-if-changed=`，跳过生成于 `OUT_DIR` 的虚拟头文件 `engine_layout.slang` 与 `engine_structs.slang`，彻底消除增量构建 `build.rs` 永久脏化；同时 `ShaderTarget::output_stem` 严格按阶段输出 `.comp.spv`（Compute）与 `.spv`（Raster）。
2. **动态工作窃取多线程编译**：读取 `NUM_JOBS`（夹紧至 `1..=6`），在 `std::thread::scope` 内以共享 `AtomicUsize` 游标动态领取目标调用 `slangc`（消除重型光追着色器扎堆单线程的长尾失衡），并在工作线程内直接由内存中的 SPIR-V 字节完成 `reflect_push_constant_bytes` 反射：
   ```text
   slangc <src> [-fp-mode precise] [-D K=V ...] -I shaders -I <OUT_DIR> -target spirv -profile spirv_1_6 \
          -matrix-layout-column-major -fvk-use-scalar-layout -entry <entry> -stage <stage> -o <out.spv>
   ```

### 4.2 SPIR-V 二进制级 `PerPrimitiveEXT` 注入算法（`inject_per_primitive_ext`）

针对 Vulkan Mesh Shader 管线中逐图元输出（如簇槽/图元 ID）传入 Fragment Shader 时 Slang 编译器未自动附带 `PerPrimitiveEXT` 的场景，直接解析并重写 32 位小端 SPIR-V 字流（魔数 `0x0723_0203`）：

1. **第一遍线性扫描**（从偏移 `word = 5` 开始，按 `word_count = w >> 16`、`opcode = w & 0xFFFF` 步进）：
   - 检测是否已存在 `OpCapability(17) MeshShadingEXT(5283)` 与 `OpExtension(10) "SPV_EXT_mesh_shader"`；
   - 记录所有 `StorageClass == Input(1)` 的 `OpVariable(59)` 结果 `%id`；
   - 记录所有 `OpDecorate(71)` 上的 `Location(30)` 映射 `%id -> loc` 及已有 `PerPrimitiveEXT(5271)` 集合。
2. **第二遍保段序重写与严格缺失拦截**：对 `per_primitive` 列表中的每个目标 `Location`，若检测到位于接口块结构体成员上的 `OpMemberDecorate` 或未匹配到独立输入 `OpVariable`，直接返回显式编译错误并阻断构建（严禁静默返回未补丁 SPIR-V）；否则严格遵照 SPIR-V 指令段序插入 `OpCapability MeshShadingEXT`（2 字）、4 字节对齐的 `OpExtension "SPV_EXT_mesh_shader\0"`（7 字）以及各目标 `%id` 的 `OpDecorate %id PerPrimitiveEXT`（3 字）。
