# `engine-shader-build` 模块技术文档

> **架构层级**：Layer 1.5 — 构建期 Slang→SPIR-V 1.6 着色器编译与 ABI 代码生成基础设施（Build-Time Shader Compiler Driver）  
> **物理路径**：[`crates/engine-shader-build/`](../../crates/engine-shader-build/)  
> **核心定位**：零第三方依赖的 Cargo `build-dependencies` 构建辅助库，实现去中心化的按 Crate 增量着色器编译、传递 `#include`/`import` 依赖图 DFS 收敛监听、共享 GPU 常量头 `engine_layout.slang` 自动生成、有界线程池并行 `slangc` SPIR-V 1.6 编译，以及面向 Mesh/Fragment 管线配对的 SPIR-V 二进制 `PerPrimitiveEXT` 能力/装饰自动注入。

---

## 1. 模块定位与核心职责

在大型现代渲染引擎中，集中式单点编译所有着色器会导致任意局部 `.slang` 文件变动都触发全量百余个内核重编，严重拖慢迭代效率。`engine-shader-build` 采用**去中心化所有权（Decentralized Shader Ownership）**设计：共享源码仓库位于工作区根目录 `shaders/`（当前共 162 个 `.slang` 文件），而每个渲染 Crate（`engine-render-core` 以及 7 个 `render-*` 包）在各自的 `build.rs` 中声明并编译本模块拥有的 `ShaderTarget` 列表，输出独立的 `OUT_DIR/compiled_shaders.rs`。

其五大核心职责为：

1. **单一真源（Single Source of Truth）ABI 生成**：通过 `#[path = "../../engine-render-core/src/layout.rs"]` 直接复用 Rust 侧常量定义（及其传递引用的 `engine-assets/src/dag_bvh/limits.rs`），自动生成 `OUT_DIR/engine_layout.slang`，保证主机内存分配与着色器结构步长、位宽、统计槽位编译期 100% 一致。
2. **精确传递依赖监听（Transitive Watch Graph）**：对每个 Crate 声明的入口 `.slang` 文件递归追踪 `#include "..."` 与 `import <module>;`，仅向 Cargo 输出该 Crate 实际可达的着色器文件 `cargo:rerun-if-changed`，避免无关 `.slang` 修改造成跨包级联重建。
3. **跨平台路径规范化**：在 Windows 下剥离 `canonicalize()` 产生的 `\\?\` 逐字前缀，防止 Cargo 构建指纹缓存失效。
4. **受控并发 SPIR-V 1.6 编译**：以 `-target spirv -profile spirv_1_6 -matrix-layout-column-major -fvk-use-scalar-layout` 调用 `slangc`（支持 `SLANGC` 环境变量覆盖与按目标启用 `-fp-mode precise`），并基于 `NUM_JOBS`（钳制于 $[1, 6]$）通过 `std::thread::scope` 并行调度编译任务。
5. **SPIR-V 字节码级 `PerPrimitiveEXT` 注入器**：针对 Slang 编译 Fragment Shader 与 Mesh Shader（`out primitives`）配对时的规范缺口，在合法 SPIR-V 二进制流中精确插入 `OpCapability MeshShadingEXT`、`OpExtension "SPV_EXT_mesh_shader"` 及指定 `Location` 输入变量的 `OpDecorate %var PerPrimitiveEXT`。

---

## 2. 代码架构与真实文件布局

[`crates/engine-shader-build/`](../../crates/engine-shader-build/) 仅依赖 Rust 标准库（`Cargo.toml` 中 `[dependencies]` 为空），结构极致精简：

| 文件路径 | 核心职责与公开符号 |
| :--- | :--- |
| [`crates/engine-shader-build/Cargo.toml`](../../crates/engine-shader-build/Cargo.toml) | 纯标准库构建辅助包，**零外部 crate 依赖** |
| [`crates/engine-shader-build/src/lib.rs`](../../crates/engine-shader-build/src/lib.rs) | `ShaderTarget`（`cs` / `cs_entry` / `raster` / `precise` / `output_stem`）、`compile_crate_shaders`、`write_engine_layout`、`clean_watch_path`、`emit_transitive_shader_watches`、`inject_per_primitive_ext` |
| [`crates/engine-render-core/src/layout.rs`](../../crates/engine-render-core/src/layout.rs) | 通过 `#[path]` 直接编译引入的 Rust/Slang 共享常量真源（含 `shared_constants!` 宏及 6 大子常量表） |
| [`crates/engine-assets/src/dag_bvh/limits.rs`](../../crates/engine-assets/src/dag_bvh/limits.rs) | 通过 `layout.rs` 传递引入并由 `build.rs` 监听的虚拟几何 DAG/Meshlet 上限真源（`MAX_MESHLET_VERTS = 128`, `MAX_MESHLET_TRIS = 128`, `MAX_BVH_FANOUT = 8`） |

当前工作区中调用 `compile_crate_shaders` 的全部 8 个构建脚本分布如下（共 143 个 SPIR-V 目标）：

| 消费 Crate | 构建脚本路径 | 编译目标数 | 典型特色配置 |
| :--- | :--- | :---: | :--- |
| `engine-render-core` | [`crates/engine-render-core/build.rs`](../../crates/engine-render-core/build.rs) | 1 | `ray_skin`（与 STBN 蓝噪声烘焙并行执行） |
| `render-denoise` | [`crates/render-denoise/build.rs`](../../crates/render-denoise/build.rs) | 3 | 时空去噪计算内核 |
| `render-effects` | [`crates/render-effects/build.rs`](../../crates/render-effects/build.rs) | 14 | 体积雾、透明与粒子效果 |
| `render-geometry` | [`crates/render-geometry/build.rs`](../../crates/render-geometry/build.rs) | 20 | `cluster_soft_rast` 启用 `.precise()`；`VIS_TRI_*` 注入 `per_primitive: &[1]`；`BRICK_FRAG_FRAG` 注入 `&[0..=7]` |
| `render-lighting` | [`crates/render-lighting/build.rs`](../../crates/render-lighting/build.rs) | 66 | 天空大气、世界缓存、Radiance/Irradiance Cache、MegaLights 及 KHR/RT RayQuery 着色器 |
| `render-material` | [`crates/render-material/build.rs`](../../crates/render-material/build.rs) | 11 | VisBuffer 材质分箱、SVT 采样与微表面着色 |
| `render-post` | [`crates/render-post/build.rs`](../../crates/render-post/build.rs) | 8 | 自动曝光直方图、色调映射、TAA/锐化与展示合成 |
| `render-shadow` | [`crates/render-shadow/build.rs`](../../crates/render-shadow/build.rs) | 20 | VSM 页面管理、光追阴影、`BRICK_SHADOW_FRAG`/`VSM_BRICK_FRAG` 注入 `per_primitive: &[0..=5]` |

---

## 3. 核心算法原理与数学公式

### 3.1 传递 `#include`/`import` 依赖图 DFS 收敛与精确增量重建

设工作区 `shaders/` 目录构成有向依赖图 $G = (V, E)$，其中节点集 $V$ 为规范化后的 `.slang` 文件路径，有向边 $(u, v) \in E$ 由文件 $u$ 的源码行决定：

1. **C 风格包含边**：若行首匹配 `#include "p"`，解析目标路径
   $$
   v = \begin{cases}
   \operatorname{clean}(\operatorname{dir}(u) / p), & \text{if } (\operatorname{dir}(u) / p) \text{ exists} \\
   \operatorname{clean}(\text{shader\_dir} / p), & \text{otherwise}
   \end{cases}
   $$
2. **Slang 模块导入边**：若行首匹配 `import m;` 且模块名 $m$ 非空不含空格，将点号替换为目录分隔符并拼接 `.slang`，仅当路径 $v = \operatorname{clean}(\text{shader\_dir} / (\operatorname{replace}(m, \text{'.'}, \text{'/'}) \mathbin{\Vert} \text{".slang"}))$ 存在时添加有向边 $(u, v)$。

给定某 Crate $c$ 的编译目标集合 $T_c$，初始根集为 $R_c = \{ \operatorname{clean}(\text{shader\_dir} / (t.\text{source} \mathbin{\Vert} \text{".slang"})) \mid t \in T_c \}$。[`emit_transitive_shader_watches`](../../crates/engine-shader-build/src/lib.rs) 维护已访问集合 $S \subseteq V$（`HashSet<PathBuf>`）与显式栈 $Q$（`Vec<PathBuf>`）执行深度优先搜索（DFS），收敛后的精确监听闭集为：

$$
W_c = \operatorname{Reach}_G(R_c) \cup \{\texttt{build.rs},\; \texttt{engine-render-core/src/layout.rs},\; \texttt{engine-assets/src/dag\_bvh/limits.rs}\}
$$

- **终止性与环路免疫**：每次出栈均执行 `if !visited.insert(clean.clone()) { continue; }`，即使着色器头文件存在互引环路（$u \leftrightarrow v$），每条路径最多被展开与打印一次，算法必在有限步内收敛。
- **时间与空间复杂度**：设从 $R_c$ 可达的子图有 $|V_c|$ 个文件、$|E_c|$ 条引用边、总源码行数为 $L_c$，则时间复杂度为 $O(|V_c| + |E_c| + L_c)$，空间复杂度为 $O(|V_c|)$。
- **增量重建收益**：当某全局着色器集合 $|V| = 162$ 中仅修改某个光照头文件 $h$ 时，只有满足 $h \in W_c$ 的 Crate 触发 `build.rs` 重编；对于 `engine-render-core`（仅依赖 `ray_skin` 子图）等无关 Crate，重编代价严格为 $0$。
- **Windows 规范化不变式**：`clean_watch_path` 在 Windows 下执行 $\operatorname{strip\_prefix}(\text{r"\\?\"})(\operatorname{canonicalize}(p))$，确保同一物理文件不会因相对路径（`../`）或 UNC 逐字前缀差异在 Cargo 指纹库中产生伪变更。

### 3.2 共享 ABI `engine_layout.slang` 自动生成

[`write_engine_layout`](../../crates/engine-shader-build/src/lib.rs) 在编译任何 `.slang` 前，先在 `OUT_DIR` 中生成 `engine_layout.slang`（并通过 `-I <OUT_DIR>` 注入 `slangc` 搜索路径）。常量集合由静态标量列表与 6 个 `shared_constants!` 宏展开表无损串联而成：

$$
\mathcal{C} = \mathcal{C}_{\text{core}}(32) \;\mathbin{\Vert}\; \mathcal{C}_{\text{CARGS}} \;\mathbin{\Vert}\; \mathcal{C}_{\text{FB}} \;\mathbin{\Vert}\; \mathcal{C}_{\text{DAG\_CULL}} \;\mathbin{\Vert}\; \mathcal{C}_{\text{draw\_flags}} \;\mathbin{\Vert}\; \mathcal{C}_{\text{SVT}} \;\mathbin{\Vert}\; \mathcal{C}_{\text{STRIDE}}
$$

每一对 `(name, value)` 格式化为：

```hlsl
static const uint <name> = <value>u;
```

并在 [`layout.rs`](../../crates/engine-render-core/src/layout.rs) 中利用 Rust 编译期 `const _: () = assert!(...)` 强验证关键内存不变式（例如 `cluster_args::BYTE_COUNT == 880`、`DAG_FANOUT * DAG_FANOUT == 64`、`svt::SLOT_SHIFT + svt::SLOT_BITS < 32`、Feedback 连续计数器槽位偏移对齐、以及 `lighting_stride::FIELD_PAGE` / `RC_PAGE` 精确字节步长）。只要 Rust 编译通过，生成的 `engine_layout.slang` 在位宽、偏移与步长上必然与主机端完全同构。

### 3.3 线程池并行 `slangc` 调度模型

在执行编译前，`compile_crate_shaders` 先用两个 `HashSet` 校验全部目标的输出文件名唯一性（$\forall i \neq j,\; t_i.\text{output} \neq t_j.\text{output}$）与导出符号名唯一性（$t_i.\text{symbol} \neq t_j.\text{symbol}$），在编译早期快速拦截重复定义错误。

随后读取 Cargo 传入的并行度环境变量 `NUM_JOBS`，计算工作线程数 $W$：

$$
W = \operatorname{clamp}\bigl(\text{parse}(\texttt{NUM\_JOBS}) \text{ or } 1,\; 1,\; 6\bigr)
$$

上限钳制为 6 是为了防止多个 Crate 的 `build.rs` 被 Cargo 并行拉起时，`slangc` 进程爆发导致 CPU 过度超订与峰值内存抖动。对长度为 $N = |\text{targets}|$ 的任务数组，工作线程 $k \in \{0, \dots, W-1\}$ 采用跨步交错划分（Round-Robin Striding）：

$$
\mathcal{T}_k = \{\, t_j \mid j \equiv k \pmod W,\; 0 \le j < N \,\}
$$

相比连续块切分，跨步划分能够自然打散连续排列的大型光照/光追着色器（如 `render-lighting` 末尾的 8 个 `*_rt` 着色器），使各线程负载方差显著降低；每个工作线程独立通过 `std::thread::scope` 借用 `targets` 与配置切片，零额外堆克隆。

每次 `slangc` 调用均锁定统一的 Vulkan 1.3 / SPIR-V 1.6 ABI 参数：
- `-target spirv -profile spirv_1_6`：启用 Subgroup、Mesh Shader、Ray Query 与 64-bit 原子指令支持；
- `-matrix-layout-column-major`：与主机端 `glam::Mat4` 列主序内存布局严格一致；
- `-fvk-use-scalar-layout`：启用 `VK_EXT_scalar_block_layout`，使 Slang `struct` 与 Rust `#[repr(C)]` 紧致对齐一致，无需强制 16B `std140` 填充；
- 条件参数 `-fp-mode precise`：当 `t.precise == true` 时禁止 FMA 融合与代数重排，确保软件光栅化（`cluster_soft_rast` / `cluster_soft_rast_audit`）与硬件光栅化在边缘判定上严格水密。

### 3.4 SPIR-V 二进制流 `PerPrimitiveEXT` 合法性保持注入算法

在 Vulkan `VK_EXT_mesh_shader` 规范中，若 Mesh Shader 通过 `out primitives` 向 Fragment Shader 传递每图元属性（例如 `VIS_TRI_FRAG` 的 `Location 1` 或 `BRICK_FRAG_FRAG` 的 `Location 0..7`），Fragment SPIR-V 模块必须显式声明三项内容：
1. `OpCapability MeshShadingEXT`（Capability 枚举值 `5283`）；
2. `OpExtension "SPV_EXT_mesh_shader"`；
3. 对每个落在目标 Location 集合 $L_{\text{target}}$ 内的输入变量 `%id`，附加 `OpDecorate %id PerPrimitiveEXT`（Decoration 枚举值 `5271`）。

[`inject_per_primitive_ext`](../../crates/engine-shader-build/src/lib.rs) 直接在编译后的 32-bit 小端 SPIR-V 字流 $W = [w_0, w_1, \dots, w_{M-1}]$ 上执行双趟线性解析与重写（总时间复杂度 $O(M)$，其中 $M = \text{bytes.len()} / 4$）：

**前置校验**：
$$
\text{bytes.len()} \ge 20 \;\land\; \text{bytes.len()} \equiv 0 \pmod 4 \;\land\; w_0 = \texttt{0x0723\_0203}
$$

**第一趟：指令扫描与目标集合提取**（从第 5 个字，即 20 字节 Header 之后开始）：
每条 SPIR-V 指令首字编码为 $w_i = (\text{wc} \ll 16) \mid \text{op}$，解码字长 $\text{wc} = w_i \gg 16$ 与操作码 $\text{op} = w_i \land \texttt{0xFFFF}$（检查 $\text{wc} > 0 \land i + \text{wc} \le M$），提取：
- `has_cap`：是否存在 `OpCapability(17)` 且参数 `args[0] == 5283`；
- `has_ext`：是否存在 `OpExtension(10)` 且零终止 ASCII 字符串等于 `"SPV_EXT_mesh_shader"`；
- 输入变量集 $V_{\text{in}} = \{ \text{args}[1] \mid \text{op} = \text{OpVariable}(59) \land \text{args}[2] = \text{Input}(1) \}$；
- 位置映射 $\text{loc}(\text{args}[0]) = \text{args}[2]$（来自 `OpDecorate(71)` 且 `args[1] = Location(30)`）；
- 已有装饰集 $V_{\text{done}} = \{ \text{args}[0] \mid \text{op} = \text{OpDecorate}(71) \land \text{args}[1] = \text{PerPrimitiveEXT}(5271) \}$。

计算待注入并按 ID 升序排列的变量集（保证输出字节码确定性）：

$$
V_{\text{patch}} = \operatorname{sort}\bigl(\{\, id \in V_{\text{in}} \mid \text{loc}(id) \in L_{\text{target}} \;\land\; id \notin V_{\text{done}} \,\}\bigr)
$$

若 $V_{\text{patch}} = \varnothing$，直接返回原字节切片（**严格幂等**）。

**第二趟：遵守 SPIR-V 逻辑分节顺序的流式插入**：
SPIR-V 规范第 2.4 节强制模块逻辑顺序为 `Header -> OpCapability -> OpExtension -> OpExtInstImport -> OpMemoryModel -> ... -> OpDecorate -> Types/Functions`。算法精确卡点注入：
- 在遇到第一条非 `OpCapability` 指令前（若 `!has_cap`）：插入 2 字指令 `[(2 << 16) | 17, 5283]`；
- 在遇到首条 `OpExtInstImport(11)` 或 `OpMemoryModel(14)` 前（若 `!has_ext`）：插入字长为 $1 + \lceil 20 / 4 \rceil = 6$ 字的 `OpExtension "SPV_EXT_mesh_shader\0"`；
- 在遇到首条 `OpDecorate(71)` 指令前：为每个 $id \in V_{\text{patch}}$ 插入 3 字指令 `[(3 << 16) | 71, id, 5271]`。

插入完毕后将 `Vec<u32>` 按小端重新打包回 `.spv` 文件，且不改变任何既有指令的 SSA `%id` 编号或 `Bound` 上界，无需重编号即可通过 Vulkan Validation Layers 的 `spirv-val` 严格检验。

---

## 4. 运行时逻辑与执行流程

`engine-shader-build` 仅在 **Cargo 构建期（`build.rs`）** 运行，零运行时开销；生成的 SPIR-V 字节码通过 `include_bytes!` 静态嵌入各渲染 Crate 的只读数据段（`.rodata`），运行期交由 `engine-render-core::PipelineRegistry` 经由 `engine-rhi-vulkan` 创建 `VkShaderModule` 与管线。完整构建期数据流如下：

```mermaid
flowchart TD
    Cargo["Cargo Build Script (build.rs)"] --> Watch["emit_transitive_shader_watches (DFS 监听闭集)"]
    Watch --> Layout["write_engine_layout -> OUT_DIR/engine_layout.slang"]
    Layout --> Check["唯一性校验 (output & symbol HashSet)"]
    Check --> Pool["std::thread::scope 线程池 (W = clamp(NUM_JOBS, 1, 6))"]

    subgraph Worker["工作线程 k (Round-Robin Striding)"]
        Slangc["调用 slangc (-target spirv -profile spirv_1_6 -fvk-use-scalar-layout)"]
        NeedPatch{"per_primitive 非空?"}
        Patch["inject_per_primitive_ext (双趟 SPIR-V 字节码重写)"]
        WriteSpv["写入 OUT_DIR/*.spv"]
        Slangc --> NeedPatch
        NeedPatch -->|"是"| Patch --> WriteSpv
        NeedPatch -->|"否"| WriteSpv
    end

    Pool --> Worker
    Worker --> Codegen["生成 OUT_DIR/compiled_shaders.rs (include_bytes!)"]
    Codegen --> Crate["消费 Crate include!(compiled_shaders.rs)"]
```

在 [`crates/engine-render-core/build.rs`](../../crates/engine-render-core/build.rs) 中，还展示了构建期并发优化：`std::thread::scope` 同时拉起两条流水线——一条负责带源码哈希校验的 STBN 时空蓝噪声图集烘焙（`stbn.rgba8` + `stbn.source`），另一条调用 `engine_shader_build::compile_crate_shaders` 编译 `ray_skin`，修改着色器不会误触发 STBN 重烘。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上下游契约

- **上游真源输入**：
  - [`crates/engine-render-core/src/layout.rs`](../../crates/engine-render-core/src/layout.rs)（通过 `#[path]` 共享 Rust 常量定义）；
  - [`crates/engine-assets/src/dag_bvh/limits.rs`](../../crates/engine-assets/src/dag_bvh/limits.rs)（虚拟几何 Meshlet/BVH 硬件极限）；
  - 工作区 `shaders/*.slang` 源码树与系统 `slangc`（或环境变量 `SLANGC` 指定的编译器路径）。
- **下游消费方（`[build-dependencies]`）**：
  - `engine-render-core`、`render-denoise`、`render-effects`、`render-geometry`、`render-lighting`、`render-material`、`render-post`、`render-shadow` 共 8 个渲染包的 `build.rs`。
  - 生成产物：`OUT_DIR/engine_layout.slang`、`OUT_DIR/*.spv`、`OUT_DIR/compiled_shaders.rs`。

### 5.2 CI 依赖边界

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)：
1. `engine-shader-build` 仅以 `[build-dependencies]` 形态被各渲染包引用，不进入任何运行时二进制链接图，也绝不依赖 `ash`、`engine-rhi` 或 `render-*`。
2. 各 `render-*` 包各自独立拥有其着色器集合并调用 `engine-shader-build`，保持 **`render-*` 之间零互依赖**，且与 `engine-render-core` 的 ABI 同步完全通过编译期生成的 `engine_layout.slang` 完成。
3. 严禁 `engine-shader-build` 反向依赖任何 `scene-*` 包。

---

## 6. 验证命令与测试覆盖

### 6.1 构建与增量编译验证命令

```powershell
# 独立编译检查 engine-shader-build
cargo check -p engine-shader-build

# 触发所有消费 Crate 的 Slang -> SPIR-V 1.6 编译与 PerPrimitiveEXT 注入验证
cargo check -p engine-render-core -p render-geometry -p render-material -p render-shadow -p render-lighting -p render-denoise -p render-effects -p render-post

# 指定自定义 slangc 路径并验证编译
$env:SLANGC = "slangc"; cargo build -p render-geometry

# 验证工作区模块边界
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 SPIR-V 正确性与真机基线

全部 143 个编译目标（含经 `inject_per_primitive_ext` 二进制修补的 7 个 Mesh/Fragment 配对着色器：`VIS_TRI_FRAG`、`VIS_TRI_AUDIT_FRAG`、`VIS_OPAQUE_FRAG`、`VIS_OPAQUE_AUDIT_FRAG`、`BRICK_FRAG_FRAG`、`BRICK_SHADOW_FRAG`、`VSM_BRICK_FRAG`）均在 Vulkan Validation Layers 与 NVIDIA RTX 5070 真机上全量通过管线创建与运行验证：

| 测试场景 | 平均帧率 | GPU 故障 / SPIR-V 校验错误 | 备注 |
| :--- | :---: | :---: | :--- |
| `scene-afterlight`（Afterlight） | **92.2 FPS** | `faults: 0` | 全量 Mesh Shader + `PerPrimitiveEXT` + RT RayQuery 着色器在线运行 |
| `scene-kovir`（Kovir） | **126.5 FPS** | `faults: 0` | 全部 8 个渲染包生成的 SPIR-V 1.6 管线零报错 |
