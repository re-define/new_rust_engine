# `engine-shader-build` — Slang 编译、布局生成与 SPIR-V 检查

- **Crate 路径**　[`crates/engine-shader-build`](../../crates/engine-shader-build/Cargo.toml)
- **实现入口**　[lib.rs](../../crates/engine-shader-build/src/lib.rs) · [structs.rs](../../crates/engine-shader-build/src/structs.rs) · [spirv.rs](../../crates/engine-shader-build/src/spirv.rs)

## 职责与边界

[渲染内核](../../crates/engine-render-core/build.rs)与七个渲染特性包各自在 `build.rs` 注册 `ShaderTarget`，由 `compile_crate_shaders` 编译本包的目标。构建器从 [engine-gpu-abi](engine-gpu-abi.md) 读取常量，生成共享布局、推送常量大小与字节码绑定。运行时直接使用嵌入程序的 SPIR-V，独立游戏无需分发 Slang 源码和编译器。

## 数据流与生命周期

### 构建依赖与失效

`shader_dependencies` 从相对 `shaders/` 且带后缀的入口开始，按行扫描两类引用。双引号 `#include` 先查源文件所在目录，再查着色器根目录。`import core.common;` 指向 [core/common.slang](../../shaders/core/common.slang)。同一文件作为多个入口或被多个模块引用时只读取一次。`BTreeSet` 决定 Cargo 监视路径的输出顺序。Windows 上保留本地盘符和 UNC 共享根。

构建脚本监视以下输入。

- 已解析的源文件、`build.rs` 及 `SLANGC` 环境变量。入口或已找到的依赖读取失败会报告路径。扫描器只登记物理文件，由 `slangc` 判断预处理后仍缺失的引用。
- `SLANGC` 指向现有编译器文件时也监视该文件，原地替换会触发重编译。仅通过 PATH 查找的命令没有对应的文件监视项。切换工具链时可将 `SLANGC` 设为新编译器的绝对路径。
- Cargo 跟踪构建依赖的源码变化。每次重跑时重新生成本包 `OUT_DIR` 下的常量头、结构头和布局断言。生成头本身不进入源文件监视列表。

### 共享布局

[结构生成器](../../crates/engine-shader-build/src/structs.rs) 在 Vulkan 标量布局下逐字段计算偏移，普通 32 位分量对齐到 4 B，64 位设备地址对齐到 8 B。嵌套结构复用同一张表内已校验的大小和最大对齐。数组长度取自 Slang 声明中的十进制字面量或 `ALL_SLANG_TABLES` 中的同名常量。例如 `GpuRvtVolumeTable.volumes` 使用先前声明的 `GpuRvtVolume` 和 `RVT_MAX_VOLUMES`，无需另填元素字节数和对齐。

生成器拒绝隐式字段填充、尾部填充或总大小不符的表。消费包引入对应的 `*_struct_checks.rs`，用 `size_of` 和 `offset_of!` 静态核对 Rust 类型与映射字段。数值与单位见[数据结构与 ABI](../data-structures-and-abi.md)。

| 布局入口 | 生成头 | 编译断言消费方 |
| --- | --- | --- |
| [SHARED_STRUCTS](../../crates/engine-shader-build/src/structs/core.rs) | `engine_structs.slang` | [engine-render-core 的 snapshot](../../crates/engine-render-core/src/snapshot.rs) |
| [VFX_STRUCTS](../../crates/engine-shader-build/src/structs/vfx_hud.rs) | `vfx_structs.slang` | [Niagara 状态](../../crates/render-effects/src/niagara/state.rs) |
| [HUD_STRUCTS](../../crates/engine-shader-build/src/structs/vfx_hud.rs) | `hud_structs.slang` | [HUD 合成](../../crates/render-post/src/hud.rs) |

### 编译、补丁与发布

生产构建与设备测试共用 `compiler_command` 的优化级别、着色阶段、矩阵列主序和标量布局。`compile_test_compute` 仅由开发依赖调用，直接接收标准输出中的 SPIR-V，反射推送尺寸并在不匹配时报告入口。诊断单独读取，避免残留临时二进制文件。

调度前按名称和阶段排除产物与符号冲突。重复宏、换名后完全相同的源文件、入口、阶段、精度、逐图元位置和宏组合都会报错。宏的比较与声明顺序无关，传给编译器时仍保留登记顺序。工作线程按共享游标领取目标，数量由 `NUM_JOBS` 或系统可用并行度决定，非空时最多每个目标一个线程。编译参数固定为列主序、`-fvk-use-scalar-layout`、`-O2` 和 SPIR-V 1.6。

1. 带逐图元输入的片元阶段先执行 `inject_per_primitive_ext`。它按 `Location` 匹配独立输入变量，按 ID 顺序补齐 `PerPrimitiveEXT` 装饰以及需要的扩展和能力。已补齐的模块重复处理保持字节一致。缺失、仅为输出或仅存在于接口块成员的位置会报错。
2. `reflect_shader_interface` 核对字流、魔数和指令边界。逐个核对保留下来的 Set 0 描述符，要求绑定唯一、指向运行时数组、采样图像、存储图像或采样器的类型匹配。未使用的绑定可被编译器裁去。推送变量须通过匹配存储类别的指针指向结构。显式栈按依赖顺序计算类型跨度，复用同一类型的结果，按数组和矩阵步长、成员偏移求最大结束字节。按值循环、缺失偏移、跨度运算溢出或超过引擎 128 B 上限均中止构建。无推送变量时跨度为零。
3. 全部目标成功后按注册顺序写出 `compiled_shaders.rs`。每个目标同时提供字节码和 `<SYM>_PUSH_BYTES`。例如 [HudPush](../../crates/render-post/src/hud.rs) 通过 [assert_push_abi!](../../crates/engine-render-core/src/lib.rs) 与 `HUD_COMP_PUSH_BYTES` 比较。该断言检查总跨度，字段语义仍需单独核对。

## 修改与扩展

- [孤立文件检查](../../crates/engine-runtime/tests/repo_hygiene.rs)从构建脚本的 `ShaderTarget` 及设备测试中的 `engine_shader_build::compile_test_compute` 提取源码参数，再按构建器的依赖规则追踪所有头文件。入口使用不带扩展名的字符串字面量。普通字符串和注释不计入引用。
- 新增阶段可参考 [render-geometry 的目标表](../../crates/render-geometry/build.rs)。`ShaderTarget::cs("geometry/hiz_build")` 使用 `cs_main`，生成 `HIZ_BUILD_COMP` 和 `hiz_build.comp.spv`。其他计算入口用 `cs_entry`。光栅用 `ShaderTarget::new`，输入短名和 `ShaderStage`，由阶段推导 Slang 参数、文件扩展和 Rust 符号。
- 编译变体用 `.define(key, value)`，要求精确舍入的路径沿用 `.precise()`。在管线注册点使用新字节码，在推送结构旁核对每个变体的反射常量。新增目标构造形式时同步更新[仓库入口识别](../../crates/engine-runtime/tests/repo_hygiene/lexer.rs)。
- 修改共享字段时同步维护 Rust 定义、布局表和全部读写管线。新增数组和嵌套结构要先登记依赖的常量与元素结构。只修改源表，生成物由构建脚本更新。

## 验证与排障

在仓库根目录按改动范围运行以下检查。

| 命令 | 通过时覆盖 |
| --- | --- |
| `cargo test --locked -p engine-shader-build` | [合成字节码和依赖闭包](../../crates/engine-shader-build/src/tests.rs)、共享表生成和嵌套数组对齐 |
| `cargo test --locked -p engine-runtime --test repo_hygiene shader_directory_layout_and_no_orphans` | 生产编译目标和设备测试入口可达全部着色器源文件 |
| `cargo build --locked -p engine-runtime` | 重建受影响的着色器包，编译 Rust 布局和推送常量断言 |

反射错误先查目标、类型编号和字段偏移。生成物等价性可逐包比较共享头、布局断言、推送常量值和 SPIR-V 字节。构建通过后，渲染结果和设备兼容性按[真机检查](engine-gpu-tests.md)验证。
