# `engine-baker` 模块技术文档

> **架构层级**：Layer 4 — 纯 CPU 无头离线虚拟几何（`.ndag`）与虚拟纹理（`.vtex`）烘焙工具层  
> **物理路径**：[`crates/engine-baker/`](../../crates/engine-baker/)

---

## 1. 模块定位与核心职责

`engine-baker` 是完全剥离 Vulkan RHI、窗口系统、UI（`gpui`）与音视频编码器的**纯 CPU 离线资产烘焙库**。它消费任意 `AssetRegistry` 与 `WorkerPool`，在磁盘缓存目录中跨场景去重生成并校验运行时所需的全部派生二进制归档（Phase 2 起静态网格与 HLOD 代理统一由 GPU 直接从 `.ndag` 物理页编译 Per-Page CLAS，不再离线烘焙或持久化独立 `RT01` `.rtpl` 模板）：

1. **内容寻址 `.ndag` v13 虚拟几何并行烘焙**：对符合 `DAG_ELIGIBLE` 的网格按 64 位内容哈希跨场景去重，在 `WorkerPool` 后台优先级并行烘焙统一三角 + $4\times 4\times 4$ SGGX 体素分页簇层级，并**强制验证磁盘持久化与 CRC32 完整性**（严禁静默退化为内存临时态）。
2. **语义槽位去重 `.vtex` v5 稀疏虚拟纹理烘焙**：按归档内容键和材质纹理槽的真实采样语义（BC7_sRGB / BC5 法线 / BC7 线性 / Alpha 截断族 / 1D 调色板）去重压缩并持久化物理瓦片金字塔。
3. **可复现的成本统计**：输出字典序稳定的网格烘焙成本指标与缓存目录磁盘占用统计。

> **CI 边界红线**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-baker` 严禁依赖 `engine-ui`、`gpui`、`mp4`、`openh264`、`engine-runtime`、`engine-render-core`、`engine-rhi-vulkan` 或 `ash`。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：仅 `anyhow`、`engine-assets`、`engine-jobs`（`[dev-dependencies]`：`tempfile`）。
- **源码文件**：[`src/lib.rs`](../../crates/engine-baker/src/lib.rs)（导出 `BakeSceneReport`、`OfflineBaker`、`write_mesh_cost_inventory`、`count_cached_ext`）。
- [`src/tests.rs`](../../crates/engine-baker/src/tests.rs) 覆盖跨注册表内容去重、纹理语义、位移槽、整批失败后的重试、流送页损坏与 CSV 报告一致性。

---

## 3. 核心数据结构与接口契约

### 3.1 `BakeSceneReport`

汇总单次注册表烘焙的精确计数：`unique_dags`、`baked_dags`（新烘焙）、`hit_dags`（磁盘命中）、`voxel_dags`（启用体素砖层级的资产数）、`root_pages`、`stream_pages`、`vtex_total`、`vtex_baked`、`vtex_hits` 以及 18 列审计记录 `csv_rows: Vec<String>`。

### 3.2 公开接口契约

- `OfflineBaker::bake_registry(&mut self, assets, workers) -> Result<BakeSceneReport>` 通过 `WorkerPool::try_map_mut_with_priority` 在后台优先级处理任务，按输入顺序汇集结果。材质引用不存在的纹理时返回错误。
- `seen_dags: HashSet<u64>` 和 `seen_vtex: HashSet<u128>` 在同一批网格、纹理全部处理成功后才更新，累计计数与清单也在这时发布。失败后可用同一烘焙器重试，已写好的文件会重新校验。
- 单次报告与 `finish_inventory` 汇总的清单分别保留各自的审计行。清单排序后经 `BufWriter` 逐行写入并显式刷新。`count_cached_ext` 仅用于 CLI 汇总缓存占用，扫描异常时向标准错误流报告统计不完整。

---

## 4. 核心算法与烘焙流水线

1. **名称字典序预排序消除 HashMap 非确定性**：
   从 `AssetRegistry` 收集全部 `Arc<MeshAsset>` 后先按 `mesh.name` 升序排列，确保同几何体被多个材质别名引用时始终选出确定性的代表名称，名称相同则按 `AssetId` 排序，再以 `compute_paged_dag_hash(&mesh, allow_vox)` 去重。
2. **后台优先级并行 `.ndag` 构建与字节审计**：
   `load_or_bake_paged_dag_metadata` 校验目录连续性、元数据和根页。`bake_mesh` 要求有实际磁盘路径，随后 `audit_streaming_pages` 定位首个流送页，按目录顺序读取全部流送页，用可复用的单页缓冲区核对每页在盘字节的 CRC32。损坏命中会返回路径和偏移，失败批次不计入完成清单。每个归档汇总根簇数与三类存储体积。

$$
N_{\text{root\_clusters}} = \sum_{g \in \text{groups}[\text{root\_start}..+\text{root\_count}]} \bigl(g.\text{count\_and\_page} \mathbin{\&} \text{0xFFFF}\bigr)
$$

$$
B_{\text{root\_disk}} = \sum_{p \in \text{RootPages}} p.\text{bulk\_size}, \qquad
B_{\text{stream\_disk}} = \sum_{p \in \text{StreamPages}} p.\text{bulk\_size}, \qquad
B_{\text{decoded}} = \sum_{p} \bigl(p.\text{page\_size} + p.\text{fixup\_size}\bigr)
$$

3. **全 8 槽纹理的两次去重**

   `MaterialAsset::texture_slots()` 依次提供 `albedo_tex`、`normal_tex`、`orm_tex`、`uv_lut_tex`、`detail_tex_a/b/c` 和 `displacement_tex`。在单个注册表内先按 `(AssetId, TextureUsage)` 去重，避免重复计算同一绑定的内容键。随后并行构造 `TextureBake::new(tex, usage, true)`，使用 `TextureBake::key()` 对应的 128 位磁盘归档键在批内及跨场景去重。相同内容、相同语义的不同名称共享归档，同名却更换了像素的纹理会重新烘焙。不同采样语义和裁切阈值保持独立。`TextureBake::bake(dir)` 对命中执行完整块校验，损坏时重建，无法落盘时返回错误。
