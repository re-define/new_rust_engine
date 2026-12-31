# `engine-gpu-abi` — CPU 与 GPU 共用的布局常量

- **Crate 路径**　[`crates/engine-gpu-abi`](../../crates/engine-gpu-abi/Cargo.toml)
- **实现入口**　[lib.rs](../../crates/engine-gpu-abi/src/lib.rs)

## 职责与边界

Rust 分配器、命令录制器和 Slang 生成器从这里取同一组容量和布局约束。这个包保持零生产依赖，方便构建脚本与运行时共用。

## 数据流与生命周期

常量先参与 Rust 的大小和偏移计算，再由构建端导出供着色器引用。运行中的缓冲区按构建时的值分配，更新常量需要重新生成并编译所有使用者。

### 常量导出与使用方

- [bindless](../../crates/engine-gpu-abi/src/bindless.rs) 记录全局描述符种类、内置采样器的名字与顺序及推送上限。新增绑定须在构建器和 [Vulkan 后端](engine-rhi-vulkan.md)补齐类型映射。采样器的过滤和寻址策略归后端，着色器用 `SAMPLER_*` 名称引用。
- `engine-assets` 通过 `dag_bvh` 重导出 `dag_limits`，每个网格簇最多 128 个顶点和 128 个三角形，BVH 分支数上限为 8。`engine-world` 使用 `GPU_MAX_MESHES` 控制合并资源数量。
- `engine-render-api` 和 `engine-render-core` 将本包重导出为 `layout`。渲染特性通过这些接口访问常量。渲染内核的构建脚本也直接使用噪声尺寸生成 1024 × 1024 的 STBN 图集，其中有 8 × 8 张 128 × 128 的切片。
- [write_engine_layout](../../crates/engine-shader-build/src/lib.rs) 按 `ALL_SLANG_TABLES` 顺序读取顶层 `TOP_LEVEL_SLANG` 和各领域 `SLANG` 表，拒绝重复符号，将常量写入 `OUT_DIR/engine_layout.slang`。`layout_word` 和 `shared_constants!` 在编译期检查数值能否用 32 位无符号数表示。[结构生成器](../../crates/engine-shader-build/src/structs.rs) 从这些表解析 `VSM_LEVELS`、`RVT_MAX_VOLUMES` 等命名数组长度，同步计算 Rust 字段偏移。

### 关键布局契约

`GI_BIN_COUNT` 是屏幕探针射线的排序桶数，由 Rust 导出到 Slang。清零范围、索引偏移和扫描线程的覆盖范围必须一致，见[探针布局](../data-structures-and-abi.md#35-方向与辐照度探针队列)。

| 数据 | 约束与使用方式 |
| --- | --- |
| GPU 场景 | `GPU_MAX_INSTANCES` 为 131,072。动态实例从低端增长，静态实例从高端增长。 |
| 可见性 | [传统网格编码](../../shaders/core/visbuf.slang)中直接命中用 30 位存实例与图元。宽索引另留 1 位给遍次，剩余位存可见槽与图元低位。[剔除阶段](../../shaders/geometry/cull_frustum.slang)把实例和分段号合写到一个 `u32`，由[材质解码](../../shaders/core/ndag_abi.slang)还原。 |
| 地表参数 | `WORLD_SURFACE_BYTES` 为 168 B，供 `engine-assets` 和 `engine-shader-build` 共同校验 `GpuWorldSurfaceParams`（8 组四分量参数、3 行线性 RGB 调色矩阵与 1 个混合权重）。 |
| 几何流送 | 根页每组 512 页，流送页每组 256 页，最多 2,048 个流送页。 |
| 光照与材质 | 光源网格为 16 × 10 × 24，光源索引使用 11 位，最多 2,048 盏灯。材质按 6 个模型桶与 1 个扩展桶分箱。 |
| `cluster_args` | 间接参数占 324 个 `u32`，共 1,296 B。两次光栅阶段各有独立的 PatchSplit 参数区。每区含 6 级分裂和 1 条终止记录，每条记录包含分派维度 XYZ、数量和起始位置，共 35 个字。 |
| HUD 与二维派发 | `HUD_TILE_SIZE = 16` 同时决定 [CPU 分块](../../crates/engine-hud/src/batch.rs) 与 [GPU 线程组](../../shaders/post/hud.slang)的边长。`DISPATCH_ROW_GROUPS = 65535` 同时决定 [工作组排布](../../crates/engine-render-core/src/dispatch.rs) 和 [线性索引还原](../../shaders/sampling/dispatch_queue.slang)的行宽。 |
| `feedback` | [GpuFeedbackPacket](../../crates/engine-render-api/src/abi.rs) 读取 142 个计数字，共 568 B。`SHADOW_DEMAND` 与 `RESAMPLE_REFLECTION` 各占连续 4 个字。流送请求单独使用 [paging.rs](../../crates/engine-render-api/src/paging.rs) 定义的 32,776 B 哈希表。 |

`draw_flags` 统一重导出相机、世界光源、世界缓存、辐射缓存、辐照度场和实例标志。独立的 `culling`、`svt`、`rvt`、`tess` 和 `lighting_stride` 负责剔除、纹理、细分及照明记录步长。

相机标志中的 `CAMERA_FLAG_REFLECTION_SSR`（bit 9）控制混合反射的屏幕预查，与 GI 和透射使用的 `CAMERA_FLAG_HARDWARE_TRACE`（bit 4）独立。两位可以同时置位。

`feedback` 在编译期逐项检查槽位连续、无重叠且末尾等于 `WORD_COUNT`。间接参数允许保留空槽，按 [GPU 遍历测试](../../crates/engine-render-core/src/gpu_scene/traversal/tests.rs)核对每条记录的实际宽度，覆盖全部 BVH 层、材质桶和两个阶段的 PatchSplit 终止记录。

## 修改与扩展

修改 `VIS_DIRECT_PRIM_BITS` 或 `VIS_INDEXED_PRIM_BITS` 时，检查[实例分批和宽槽容量](../../crates/engine-render-core/src/gpu_scene/batches.rs)与编码、解码两端。直接图元位数不能大于宽索引图元位数，实例和分段号合计不能超过 32 位。体素砖的任务槽另用 19 位，受 `DAG_BRICK_LIMIT` 限制。

修改网格簇上限时，从 [compute_paged_dag_hash](../../crates/engine-assets/src/dag_paging/archive.rs) 追到分页校验、GPU 分配和着色器读写。顶点数和三角形数上限已进入归档缓存键。若更改 BVH 分支规则或磁盘含义，仍需评估格式版本、缓存键和旧归档的拒绝或迁移策略。生成头只由构建脚本写入。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-gpu-abi -p engine-shader-build -p engine-render-api` 验证编译期约束、共享布局生成和 CPU 消费端。再运行 `cargo test --locked -p engine-render-core --lib gpu_scene::traversal::tests`，确认间接派发范围与反馈数据读回通过。

先查反射跨度、`size_of` 和字段偏移，再检查单位与哨兵值。仅编译常量包无法发现着色器消费端语义错误，需重建引用管线并执行真机检查。

### 关联文档

- [HUD 图元、分块及像素坐标](engine-hud.md)
- [着色器构建与结构体生成](engine-shader-build.md)
- [数据结构与跨语言 ABI 字典](../data-structures-and-abi.md)
