# `engine-gpu-abi` — CPU 与 GPU 共用的布局常量

- **所属层级**　Layer 0
- **Crate 路径**　`crates/engine-gpu-abi`
- **实现入口**　[lib.rs](../../crates/engine-gpu-abi/src/lib.rs)

## 职责与边界

Rust 分配器、命令录制器和 Slang 生成器从这里取同一组容量和布局约束。这个包保持零生产依赖，方便构建脚本与运行时共用。

## 数据流与生命周期

常量先参与 Rust 的大小和偏移计算，再由构建端导出供着色器引用。运行中的缓冲区按构建时的值分配，更新常量需要重新生成并编译所有使用者。

### 常量导出与使用方

- `engine-assets` 通过 `dag_bvh` 重导出 `dag_limits`，每个网格簇最多 128 个顶点和 128 个三角形，BVH 分支数上限为 8。`engine-world` 使用 `GPU_MAX_MESHES` 控制合并资源数量。
- `engine-render-api` 和 `engine-render-core` 将本包重导出为 `layout`。渲染特性通过这些接口访问常量。渲染内核的构建脚本也直接使用噪声尺寸生成 1024 × 1024 的 STBN 图集，其中有 8 × 8 张 128 × 128 的切片。
- [engine-shader-build 的 write_engine_layout](../../crates/engine-shader-build/src/lib.rs) 按 `ALL_SLANG_TABLES` 的顺序遍历顶层 `TOP_LEVEL_SLANG` 和各领域 `SLANG` 表（共 14 张表），将数值常量写入 `OUT_DIR/engine_layout.slang`。`layout_word` 和 `shared_constants!` 在编译期检查主机常量能否用 32 位无符号数表示。共享结构定义与布局断言由 [structs.rs](../../crates/engine-shader-build/src/structs.rs) 生成。

### 关键布局契约

| 数据 | 约束与使用方式 |
| --- | --- |
| GPU 场景 | `GPU_MAX_INSTANCES` 为 131,072。动态实例从低端增长，静态实例从高端增长。 |
| 地表参数 | `WORLD_SURFACE_BYTES` 为 168 B，供 `engine-assets` 和 `engine-shader-build` 共同校验 `GpuWorldSurfaceParams`（8 组四分量参数、3 行线性 RGB 调色矩阵与 1 个混合权重）。 |
| 几何流送 | 根页每组 512 页，流送页每组 256 页，最多 2,048 个流送页。 |
| 光照与材质 | 光源网格为 16 × 10 × 24，光源索引使用 11 位，最多 2,048 盏灯。材质按 6 个模型桶与 1 个扩展桶分箱。 |
| `cluster_args` | 间接参数占 324 个 `u32`，共 1,296 B。两次光栅阶段各有独立的 PatchSplit 参数区。每区含 6 级分裂和 1 条终止记录，每条记录包含分派维度 XYZ、数量和起始位置，共 35 个字。 |
| HUD 与二维派发 | `HUD_TILE_SIZE = 16` 同时决定 [CPU 分块](../../crates/engine-hud/src/batch.rs) 与 [GPU 线程组](../../shaders/post/hud.slang)的边长。`DISPATCH_ROW_GROUPS = 65535` 同时决定 [工作组排布](../../crates/engine-render-core/src/dispatch.rs) 和 [线性索引还原](../../shaders/sampling/dispatch_queue.slang)的行宽。 |
| `feedback` | [GpuFeedbackPacket](../../crates/engine-render-api/src/abi.rs) 读取 142 个计数字，共 568 B。`SHADOW_DEMAND` 与 `RESAMPLE_REFLECTION` 各占连续 4 个字。流送请求单独使用 [paging.rs](../../crates/engine-render-api/src/paging.rs) 定义的 32,776 B 哈希表。 |

`draw_flags` 统一重导出相机、世界光源、世界缓存、辐射缓存、辐照度场和实例标志。独立的 `culling`、`svt`、`rvt`、`tess` 和 `lighting_stride` 负责剔除、纹理、细分及照明记录步长。

相机标志中的 `CAMERA_FLAG_REFLECTION_SSR`（bit 9）控制混合反射的屏幕预查，与 GI 和透射使用的 `CAMERA_FLAG_HARDWARE_TRACE`（bit 4）独立。两位可以同时置位。

修改间接参数和计数器时，应同步核对 [GPU 遍历的范围重叠检查](../../crates/engine-render-core/src/gpu_scene/traversal/tests.rs) 与着色器实际读写范围。检查覆盖所有 BVH 层、材质桶和两个阶段的 PatchSplit 终止记录。

## 修改与扩展

修改簇上限时沿烘焙器、分页归档、GPU 缓冲分配、推送常量和着色器轮询一遍。磁盘含义发生变化就更新格式版本和缓存键。不要编辑生成头。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-shader-build -p engine-render-api`。

先查反射跨度、`size_of` 和字段偏移，再检查单位与哨兵值。仅编译常量包无法发现着色器消费端语义错误，需重建引用管线并执行真机检查。

### 关联文档

- [HUD 图元、分块及像素坐标](engine-hud.md)
- [着色器构建与结构体生成](engine-shader-build.md)
- [数据结构与跨语言 ABI 字典](../data-structures-and-abi.md)
