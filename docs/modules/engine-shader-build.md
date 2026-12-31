# `engine-shader-build` — Slang 编译、布局生成与 SPIR-V 检查

- **所属层级**　Layer 0
- **Crate 路径**　`crates/engine-shader-build`
- **实现入口**　[lib.rs](../../crates/engine-shader-build/src/lib.rs) · [structs.rs](../../crates/engine-shader-build/src/structs.rs) · [spirv.rs](../../crates/engine-shader-build/src/spirv.rs)

## 职责与边界

构建脚本以 `compile_crate_shaders` 声明本包的编译目标。构建器从 `engine-gpu-abi` 导入公共限制，输出 Rust 和 Slang 共用的布局及已编译字节码，运行时只读取产物。

## 数据流与生命周期

每个目标收集传递包含文件并注册重编译条件。生成结构与常量后编译、反射推送常量和校验字节码，最后在包的 `OUT_DIR` 发布。编译失败应保留目标与源文件上下文。

###  Vulkan Scalar Layout 不变量

#### `ShaderTarget` 编译目标描述符

- `ShaderTarget::cs(source)` / `ShaderTarget::cs_entry(name, source, entry)`：定义 Compute 目标（`source` 为相对于 `shaders/` 的分类路径，如 `"geometry/hiz_build"`，`cs()` 提取末段文件名生成 `HIZ_BUILD_COMP` 与 `hiz_build.comp.spv`）；链式 `.precise()` 开启 `-fp-mode precise` 严格 IEEE-754 浮点模式（用于 24.8 定点软件光栅与 Nanite 细分拆分/光栅，配合 `shaders/core/common.slang` 的显式 FMA `preciseDot4`/`preciseMul4`/`preciseMul4x4` 锁定舍入）；链式 `.define(key, value)` 透传 `-D KEY=VAL` 宏定义给 `slangc`。
- `ShaderTarget::raster(symbol, source, entry, stage, output_stem, per_primitive)`：定义 `vertex` / `mesh` / `fragment` 阶段目标及需要注入 `PerPrimitiveEXT` 修饰符的 `Location` 列表。

#### Vulkan Scalar Layout (`-fvk-use-scalar-layout`) 规则

在 `structs.rs` 中，`F32`、`U32`、`Float2`、`Float3`、`Float4`、`Int3`、`Uint4`、`Float4x4` 的标量对齐均为 **4 B**，`U64`（64 位 BDA）对齐为 **8 B**（例如 `GpuWorldSurfaceParams` 以 `engine_gpu_abi::WORLD_SURFACE_BYTES` 约束 168 B，将三行线性 RGB 系数声明为连续 `Float3` 以锁定步长并避免隐式矩阵行列约定）。生成器对三组共 **31 个共享结构体**（完整字段与字节表见[数据结构与 ABI](../data-structures-and-abi.md)）强制执行两项静态不变量：

$$
\forall f_k:\; \text{offset}(f_k) \bmod \text{align}(f_k) = 0, \qquad
\text{total\_size} \bmod \max_k \text{align}(f_k) = 0
$$

所有填充字均在表内显式声明。生成器校验总大小，各消费方以 `size_of` 与逐字段 `offset_of!` 校验 Rust 布局（下表文件均输出至各自包的 `OUT_DIR`）：

| 表及记录 | Slang 头文件 | 编译断言及消费方 |
| --- | --- | --- |
| `SHARED_STRUCTS`（25 项） | `engine_structs.slang` | `engine_struct_checks.rs`，由 [engine-render-core/src/snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) 引入 |
| `VFX_STRUCTS`（4 项：粒子、发射器、生成批次、拖尾） | `vfx_structs.slang` | `vfx_struct_checks.rs`，由 [render-effects/src/niagara/state.rs](../../crates/render-effects/src/niagara/state.rs) 引入 |
| `HUD_STRUCTS`（2 项：32 B `GpuHudPrimitive`、16 B `GpuHudTile`） | `hud_structs.slang` | `hud_struct_checks.rs`，由 [render-post/src/hud.rs](../../crates/render-post/src/hud.rs) 校验 [engine-hud](engine-hud.md) 类型 |

`HudPush` 为独立 40 B 推送常量，由 SPIR-V 反射校验，不计入共享结构表。

### 实现机制

#### 传递着色器依赖闭包扫描与并行 `slangc` 调度

1. **DFS 依赖扫描（`shader_dependencies` / `emit_transitive_shader_watches`）**　从目标列表对应的 `shaders/` 分类路径 `.slang` 文件出发，逐行解析 `#include "..."`（优先当前目录，回退至 `shaders/` 根目录）与 `import core.common;`（映射为 `shaders/core/common.slang`），仅对物理存在的文件（`path.is_file()`）剥离 Windows `\\?\` Verbatim 前缀后输出 `cargo:rerun-if-changed=`，跳过生成于 `OUT_DIR` 的 `engine_layout.slang`、`engine_structs.slang`、`vfx_structs.slang` 与 `hud_structs.slang`。通过 `BTreeSet` 去重并确定输出顺序；源码或已发现依赖读取失败时显式报错。`ShaderTarget::output_stem` 按阶段生成 `.comp.spv`（Compute）与 `.spv`（Raster）。
2. **并行编译**　调度前校验同一目标列表内 SPIR-V 输出路径与 Rust 符号名均唯一。线程数取 `NUM_JOBS`（缺省为系统可用并行度）并夹限在 `1..=targets.len()`，在 `std::thread::scope` 内通过共享 `AtomicUsize` 游标动态领取目标调用 `slangc`，随后直接在工作线程内存中执行 `reflect_push_constant_bytes` 反射：
   ```text
   slangc [-fp-mode precise] [-DK=V ...] <src> -I shaders -I <OUT_DIR> -O2 -target spirv -profile spirv_1_6 \
          -matrix-layout-column-major -fvk-use-scalar-layout -entry <entry> -stage <stage> -o <out.spv>
   ```

#### SPIR-V 解码与 Push Constant 校验

[`src/spirv.rs`](../../crates/engine-shader-build/src/spirv.rs) 将字节流按 4 字节切片拆分为字流与尾部，长度不足 5 个字或存在尾部即拒绝解析，再按小端解码并核对魔数 `0x0723_0203`。

`reflect_push_constant_bytes` 收集类型、常量、数组/矩阵步长与成员偏移，`PushLayout::size` 递归计算成员最大结束位置（无 Push Constant 的阶段返回 `0`）。若存在 Push Constant 声明但指针类型无效或结构体成员缺少 `Offset` 修饰，构建直接报告对应类型或字段编号，避免低估推送区大小。

#### SPIR-V 二进制级 `PerPrimitiveEXT` 注入（`inject_per_primitive_ext`）

针对 Vulkan Mesh Shader 管线中逐图元输出传入 Fragment Shader 时 Slang 未自动附带 `PerPrimitiveEXT` 的场景，重写 32 位 SPIR-V 字流：

1. **第一遍线性扫描**（从 `word = 5` 开始，按 `word_count = w >> 16`、`opcode = w & 0xFFFF` 步进）：
   - 检测 `OpCapability(17) MeshShadingEXT(5283)` 与 `OpExtension(10) "SPV_EXT_mesh_shader"`；
   - 记录所有 `StorageClass == Input(1)` 的 `OpVariable(59)` 结果 `%id`；
   - 记录所有 `OpDecorate(71)` 上的 `Location(30)` 映射 `%id -> loc` 及已有 `PerPrimitiveEXT(5271)` 集合。
2. **第二遍保段序重写与缺失拦截**　对 `per_primitive` 中的每个目标 `Location`，若位于接口块成员的 `OpMemberDecorate` 或未匹配到独立输入 `OpVariable`，立即返回错误阻断构建；否则按 SPIR-V 指令段序插入 `OpCapability MeshShadingEXT`（2 字）、4 字节对齐的 `OpExtension "SPV_EXT_mesh_shader\0"`（6 字）以及各目标 `%id` 的 `OpDecorate %id PerPrimitiveEXT`（3 字）。

## 修改与扩展

新增共享字段要同时维护 Rust 定义、生成表、偏移断言及每个消费管线。新增着色器从所属包的构建脚本登记入口，并测试共享头的传递重编译。避免提交本机生成副本。

### 源码布局

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-shader-build/src/lib.rs) | `ShaderTarget`（含 `.define(k, v)` / `.precise()`）、`compile_crate_shaders`、`shader_dependencies` | 编译目标 DSL、传递依赖追踪、并发 `slangc` 调度与单目标编译入口 `compile_target` |
| [`src/spirv.rs`](../../crates/engine-shader-build/src/spirv.rs) | `inject_per_primitive_ext`、`reflect_push_constant_bytes` | 32 位 SPIR-V 字流解码、`PushLayout` 推送常量跨度反射（`<= 128 B`）与 `PerPrimitiveEXT` 字节码重写 |
| [`src/tests.rs`](../../crates/engine-shader-build/src/tests.rs) | 构建契约测试 | 覆盖阶段文件名、传递依赖、缺失逐图元输入与结构体偏移 |
| [`src/structs.rs`](../../crates/engine-shader-build/src/structs.rs) | `FieldType`、`FieldSpec`、`StructSpec`、`write_engine_structs` | 校验 Vulkan Scalar Layout 对齐，生成 Slang 定义及 Rust `size_of` / `offset_of!` 断言 |
| [`src/structs/core.rs`](../../crates/engine-shader-build/src/structs/core.rs) | `SHARED_STRUCTS` (25 项) | 核心引擎与资产层共享 GPU 结构体 ABI 表 |
| [`src/structs/vfx_hud.rs`](../../crates/engine-shader-build/src/structs/vfx_hud.rs) | `VFX_STRUCTS` (4 项)、`HUD_STRUCTS` (2 项) | Niagara VFX 与 HUD 共享 GPU 结构体 ABI 表 |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-shader-build`。

新增目标时在构建脚本使用 `ShaderTarget` 的源路径参数。构建和仓库孤立文件检查共用 `shader_dependencies`，入口相对 `shaders/` 且带后缀，返回去重后的绝对文件路径。新增构造形式时同步迁移[入口识别](../../crates/engine-runtime/tests/repo_hygiene/lexer.rs)。

反射失败时先定位目标与首个不一致字段，再看布局模式和编译参数。改公共头时重建全部依赖包，确认没有遗漏的着色器目标。
