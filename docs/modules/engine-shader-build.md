# `engine-shader-build` 模块技术文档

> **架构层级**：Layer 0 — 构建期去中心化 Slang → SPIR-V 1.6 编译器、Rust ↔ Slang C-ABI 代码生成器与 SPIR-V 字节码注入器  
> **物理路径**：[`crates/engine-shader-build/`](../../crates/engine-shader-build/)

---

[SPIR-V 解析器](../../crates/engine-shader-build/src/spirv.rs)将输入划为 4 字节字和尾部。长度不足五个字或存在尾部都拒绝解析，随后按小端解码并核对魔数。

## 1. 模块定位与核心职责

`engine-shader-build` 只依赖 `engine-gpu-abi`。`engine-render-core` 和 7 个包含 Slang 着色器的 `render-*` 包在各自的 `build.rs` 调用同一入口 `compile_crate_shaders(&targets)`。构建期完成以下工作。

1. **单一真源常量导出（`write_engine_layout`）**：直接遍历 `engine_gpu_abi::ALL_SLANG_TABLES` 生成 `OUT_DIR/engine_layout.slang`（零手工镜像表）。
2. **生成 31 项 GPU 结构体的 C-ABI 定义和校验**。`write_engine_structs` 每次同时生成核心、VFX 和 HUD 三组头文件与对应的 Rust 断言。各结构所有者仅编译本组的断言。
3. **传递依赖扫描、多线程 `slangc` 编译与 SPIR-V Push Constant 反射校验（`compile_crate_shaders` / `reflect_push_constant_bytes`）**：递归追踪 `.slang` 的 `#include` / `import` 依赖闭包，按 `spirv_1_6` + Vulkan Scalar Layout 并行编译，从每个编译后的 SPIR-V 二进制直接反射 `StorageClass::PushConstant` 字节跨度、强制断言 `<= 128 B`，并在 `OUT_DIR/compiled_shaders.rs` 同步导出字节切片与 `<SYM>_PUSH_BYTES` 编译期常量。
4. **SPIR-V 二进制级 `PerPrimitiveEXT` 修补（`inject_per_primitive_ext`）**：为消费 Mesh Shader 逐图元属性的 Fragment Shader 自动注入 `SPV_EXT_mesh_shader` 扩展、`MeshShadingEXT` 能力与 `PerPrimitiveEXT` 输入修饰符。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 依赖**：工作区内仅依赖零外部依赖的 Layer 0 常量包 `engine-gpu-abi`（彻底移除历史 `#[path = "../../engine-render-core/src/layout.rs"]` 跨包偷渡，使 Cargo 通过原生依赖 DAG 自动追踪常量变更）。

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-shader-build/src/lib.rs) | `ShaderTarget`（含 `.define(k, v)` / `.precise()`）、`compile_crate_shaders` | 编译目标 DSL、依赖追踪、按目标数与可用并行度分配线程的 `slangc` 调度器及单目标编译入口 `compile_target` |
| [`src/spirv.rs`](../../crates/engine-shader-build/src/spirv.rs) | `inject_per_primitive_ext`、`reflect_push_constant_bytes` | 共享 32 位 SPIR-V 字流解码器、`PushLayout` 递归求解 Push Constant 字节跨度并执行编译期校验（`<= 128 B`）与 `PerPrimitiveEXT` 字节码重写器 |
| [`src/tests.rs`](../../crates/engine-shader-build/src/tests.rs) | 构建契约测试 | 覆盖阶段文件名、传递依赖、缺失逐图元输入与结构体偏移 |
| [`src/structs.rs`](../../crates/engine-shader-build/src/structs.rs) | `FieldType`、`FieldSpec`、`StructSpec`、`write_engine_structs` | 验证 Vulkan Scalar Layout 对齐，按表生成 Slang 定义和 Rust 的尺寸及字段偏移断言 |
| [`src/structs/core.rs`](../../crates/engine-shader-build/src/structs/core.rs) | `SHARED_STRUCTS` (25 项) | 核心引擎与资产层共享 GPU 结构体 ABI 声明表 |
| [`src/structs/vfx_hud.rs`](../../crates/engine-shader-build/src/structs/vfx_hud.rs) | `VFX_STRUCTS` (4 项)、`HUD_STRUCTS` (2 项) | Niagara VFX 与 HUD 共享 GPU 结构体 ABI 声明表 |

---

## 3. 核心数据结构与 Vulkan Scalar Layout 不变量

### 3.1 `ShaderTarget` 编译目标描述符

- `ShaderTarget::cs(source)` / `ShaderTarget::cs_entry(name, source, entry)`：定义 Compute 着色器入口（`source` 为相对于 `shaders/` 的分类路径，如 `"geometry/hiz_build"`，`cs()` 自动提取末段文件名生成 `HIZ_BUILD_COMP` 与 `hiz_build.comp.spv`）；链式 `.precise()` 开启 `-fp-mode precise` 严格 IEEE-754 浮点模式（用于 24.8 定点软件光栅与 Nanite 细分拆分/光栅，配合 `shaders/core/common.slang` 的显式 FMA `preciseDot4`/`preciseMul4`/`preciseMul4x4` 锁死矩阵与向量乘法舍入，杜绝跨阶段与跨优化层级收缩裂缝）；链式 `.define(key, value)` 直接透传 `-D KEY=VAL` 宏定义给 `slangc`（替代 10 个单行 `#define` 包装 `.slang` 文件）。
- `ShaderTarget::raster(symbol, source, entry, stage, output_stem, per_primitive)`：定义 `vertex` / `mesh` / `fragment` 阶段目标及需要打 `PerPrimitiveEXT` 修饰符的 `Location` 索引列表。

### 3.2 Vulkan Scalar Layout (`-fvk-use-scalar-layout`) 严格零填充规则

`GpuWorldSurfaceParams` 以 `engine_gpu_abi::WORLD_SURFACE_BYTES` 规定的 168 B 为尺寸约束。三行调色系数分别声明为 `Float3`，字节偏移为 128、140、152。最后的 `F32` 权重从偏移 164 开始。这样既能锁定 Rust 数组与 Slang 向量间的步长，也能避免隐式矩阵行列约定。

在 `structs.rs` 中，所有 `F32`、`U32`、`Float2`、`Float3`、`Float4`、`Int3`、`Uint4`、`Float4x4` 的标量对齐均为 **4 B**，唯独 `U64`（64 位 Buffer Device Address）对齐为 **8 B**。生成器对三组共 **31 个共享结构体**（其中核心 25 个，从 24 B `VertexData`、32 B `GpuVoxelBrick`、64 B `GpuBvhNode`/`GpuMeshlet`/`GpuAssemblyPart`、96 B `GpuDrawInstance`/100 B `GpuInstancePatch`、176 B `GpuVsmFrame`、240 B `GpuMaterial` 到 864 B `GpuCamera`，完整字节表见 [`docs/data-structures-and-abi.md`](../data-structures-and-abi.md)）强制执行两项静态不变量：

$$
\forall f_k:\; \text{offset}(f_k) \bmod \text{align}(f_k) = 0, \qquad
\text{total\_size} \bmod \max_k \text{align}(f_k) = 0
$$

任何填充字必须显式声明在表内。生成器检查总大小，消费方以 `size_of` 和每个字段的 `offset_of!` 验证 Rust 布局。下表所有生成文件均位于该包自己的 `OUT_DIR`。

| 表及记录 | Slang 头文件 | 编译断言及消费方 |
| --- | --- | --- |
| `SHARED_STRUCTS`，25 项 | `engine_structs.slang` | `engine_struct_checks.rs`，由 [engine-render-core 的 snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) 引入 |
| `VFX_STRUCTS`，4 项粒子、发射器、生成批次与拖尾 | `vfx_structs.slang` | `vfx_struct_checks.rs`，由 [render-effects 的 niagara/state.rs](../../crates/render-effects/src/niagara/state.rs) 引入 |
| `HUD_STRUCTS`，32 B `GpuHudPrimitive`、16 B `GpuHudTile` | `hud_structs.slang` | `hud_struct_checks.rs`，由 [render-post 的 hud.rs](../../crates/render-post/src/hud.rs) 校验 [engine-hud](engine-hud.md) 的类型 |

`HudPush` 属于独立的推送常量布局，40 B 跨度由 SPIR-V 反射校验，未计入共享结构表。

---

## 4. 核心算法与实现机制

### 4.1 传递着色器依赖闭包扫描与并行 `slangc` 调度

1. **DFS 依赖扫描（`collect_transitive_shader_watches` / `emit_transitive_shader_watches`）**：从目标列表的分类路径 `.slang` 文件出发（着色器按功能与用途划分为 `core/`、`sampling/`、`raytracing/`、`geometry/`、`material/`、`shadow/`、`lighting/{,direct,world_cache,radiance,gi}/`、`denoise/`、`effects/`、`post/`、`tests/` 共 11 个顶层目录，根目录零平铺文件），逐行解析 `#include "..."`（优先当前目录，回退至 `shaders/` 根目录）与 `import core.common;`（映射为 `shaders/core/common.slang`），**仅对物理存在的源码文件（`path.is_file()`）** 剥离 Windows `\\?\` Verbatim 前缀后输出 `cargo:rerun-if-changed=`，跳过生成于 `OUT_DIR` 的虚拟头文件 `engine_layout.slang`、`engine_structs.slang`、`vfx_structs.slang` 和 `hud_structs.slang`。单个 `BTreeSet` 按规范化路径去重并确定输出顺序。目标源码或已发现的依赖文件读取失败会报告文件路径和原因；同时 `ShaderTarget::output_stem` 严格按阶段输出 `.comp.spv`（Compute）与 `.spv`（Raster）。
2. **并行编译**。调度前检查同一目标列表中的 SPIR-V 输出路径和 Rust 符号名分别唯一，避免并发覆盖或绑定重名。使用 `NUM_JOBS`，缺省时查询系统可用并行度，工作线程数限制在 1 和目标数量之间，在 `std::thread::scope` 内以共享 `AtomicUsize` 游标动态领取目标调用 `slangc`（消除重型光追着色器扎堆单线程的长尾失衡），并在工作线程内直接由内存中的 SPIR-V 字节完成 `reflect_push_constant_bytes` 反射：
   ```text
   slangc [-fp-mode precise] [-DK=V ...] <src> -I shaders -I <OUT_DIR> -O2 -target spirv -profile spirv_1_6 \
          -matrix-layout-column-major -fvk-use-scalar-layout -entry <entry> -stage <stage> -o <out.spv>
   ```

### 4.2 Push Constant 布局校验

`reflect_push_constant_bytes` 收集类型、常量、数组及矩阵步长和成员偏移。`PushLayout::size` 递归计算成员的最大结束位置。没有 Push Constant 的阶段返回 0。若存在 Push Constant 声明但指针类型无效或结构体成员缺少 `Offset`，构建立即报告对应类型或字段编号，避免低估推送区大小。

### 4.3 SPIR-V 二进制级 `PerPrimitiveEXT` 注入算法（`inject_per_primitive_ext`）

针对 Vulkan Mesh Shader 管线中逐图元输出（如簇槽/图元 ID）传入 Fragment Shader 时 Slang 编译器未自动附带 `PerPrimitiveEXT` 的场景，直接解析并重写 32 位小端 SPIR-V 字流（魔数 `0x0723_0203`）：

1. **第一遍线性扫描**（从偏移 `word = 5` 开始，按 `word_count = w >> 16`、`opcode = w & 0xFFFF` 步进）：
   - 检测是否已存在 `OpCapability(17) MeshShadingEXT(5283)` 与 `OpExtension(10) "SPV_EXT_mesh_shader"`；
   - 记录所有 `StorageClass == Input(1)` 的 `OpVariable(59)` 结果 `%id`；
   - 记录所有 `OpDecorate(71)` 上的 `Location(30)` 映射 `%id -> loc` 及已有 `PerPrimitiveEXT(5271)` 集合。
2. **第二遍保段序重写与严格缺失拦截**：对 `per_primitive` 列表中的每个目标 `Location`，若检测到位于接口块结构体成员上的 `OpMemberDecorate` 或未匹配到独立输入 `OpVariable`，直接返回显式编译错误并阻断构建（严禁静默返回未补丁 SPIR-V）；否则严格遵照 SPIR-V 指令段序插入 `OpCapability MeshShadingEXT`（2 字）、4 字节对齐的 `OpExtension "SPV_EXT_mesh_shader\0"`（6 字）以及各目标 `%id` 的 `OpDecorate %id PerPrimitiveEXT`（3 字）。
