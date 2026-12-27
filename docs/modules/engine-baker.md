# `engine-baker` 模块技术文档

> **架构层级**：Layer 4 — 纯 CPU 无头离线虚拟几何（`.ndag`）与虚拟纹理（`.vtex`）烘焙工具层  
> **物理路径**：[`crates/engine-baker/`](../../crates/engine-baker/)

---

## 1. 模块定位与核心职责

`engine-baker` 是完全剥离 Vulkan RHI、窗口系统、UI（`gpui`）与音视频编码器的**纯 CPU 离线资产烘焙库**。它消费任意 `AssetRegistry` 与 `WorkerPool`，在磁盘缓存目录中跨场景去重生成并校验运行时所需的全部派生二进制归档（Phase 2 起静态网格与 HLOD 代理统一由 GPU 直接从 `.ndag` 物理页编译 Per-Page CLAS，不再离线烘焙或持久化独立 `RT01` `.rtpl` 模板）：

1. **内容寻址 `.ndag` v13 虚拟几何并行烘焙**：对符合 `DAG_ELIGIBLE` 的网格按 64 位内容哈希跨场景去重，在 `WorkerPool` 后台优先级并行烘焙统一三角 + $4\times 4\times 4$ SGGX 体素分页簇层级，并**强制验证磁盘持久化与 CRC32 完整性**（严禁静默退化为内存临时态）。
2. **语义槽位去重 `.vtex` v5 稀疏虚拟纹理烘焙**：按材质纹理槽绑定的真实采样语义 `(AssetId, TextureUsage)`（BC7_sRGB / BC5 法线 / BC7 线性 / Alpha 截断族 / 1D 调色板）去重压缩并持久化物理瓦片金字塔。
3. **确定性成本清单统计**：输出字典序稳定的网格烘焙成本指标与缓存目录磁盘占用统计。

> **CI 边界红线**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-baker` 严禁依赖 `engine-ui`、`gpui`、`mp4`、`openh264`、`engine-runtime`、`engine-render-core`、`engine-rhi-vulkan` 或 `ash`。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：仅 `anyhow`、`engine-assets`、`engine-jobs`（`[dev-dependencies]`：`tempfile`）。
- **源码文件**：[`src/lib.rs`](../../crates/engine-baker/src/lib.rs)（导出 `BakeSceneReport`、`OfflineBaker`、`bake_assets_for_registry`、`write_mesh_cost_inventory`、`count_cached_ext`）。

---

## 3. 核心数据结构与接口契约

### 3.1 `BakeSceneReport`

汇总单次注册表烘焙的精确计数：`unique_dags`、`baked_dags`（新烘焙）、`hit_dags`（磁盘命中）、`voxel_dags`（启用体素砖层级的资产数）、`root_pages`、`stream_pages`、`vtex_total`、`vtex_baked`、`vtex_hits` 以及 18 列审计记录 `csv_rows: Vec<String>`。

### 3.2 公开接口契约

- `OfflineBaker` / `bake_assets_for_registry(assets, workers, baked_dir, vtex_dir, seen_hashes) -> Result<BakeSceneReport>`：
  - `OfflineBaker` 跨多场景同时持有 `.ndag` 与 `.vtex` 双去重集（`seen_dags` + `seen_vtex`），保证多场景共享的相同几何体与纹理贴图均仅烘焙一次；材质纹理槽统一通过单源真值 `MaterialAsset::texture_slots()` 枚举。
  - **离线落盘强保证**：不同于交互式运行时允许缓存写盘失败时回退至内存，`bake_mesh` 强断言 `dag.file_path.is_some()`，任何磁盘写入或校验失败均立刻中断报错。

---

## 4. 核心算法与烘焙流水线

1. **名称字典序预排序消除 HashMap 非确定性**：
   从 `AssetRegistry` 收集全部 `Arc<MeshAsset>` 后先按 `mesh.name` 升序排列，确保同几何体被多个材质别名引用时始终选出确定性的代表名称，再计算 `hash = compute_paged_dag_hash(&mesh, allow_vox)` 经 `seen_hashes.insert(hash)` 去重。
2. **后台优先级并行 `.ndag` 构建与字节审计**：
   通过 `workers.parallel_for_with_priority(JobPriority::Background, work.len(), 1, ...)` 并行调用 `load_or_bake_paged_dag_metadata(mesh, voxels, Some(baked_dir))`，并对每个归档精确聚合根簇数与三级存储体积：

$$
N_{\text{root\_clusters}} = \sum_{g \in \text{groups}[\text{root\_start}..+\text{root\_count}]} \bigl(g.\text{count\_and\_page} \mathbin{\&} \text{0xFFFF}\bigr)
$$

$$
B_{\text{root\_disk}} = \sum_{p \in \text{RootPages}} p.\text{bulk\_size}, \qquad
B_{\text{stream\_disk}} = \sum_{p \in \text{StreamPages}} p.\text{bulk\_size}, \qquad
B_{\text{decoded}} = \sum_{p} \bigl(p.\text{page\_size} + p.\text{fixup\_size}\bigr)
$$

3. **全 8 槽材质语义二元组 `(AssetId, TextureUsage)` 并行纹理烘焙**：
   扫描所有 `MaterialAsset` 的全部 **8 个纹理槽**（`albedo_tex`、`uv_lut_tex`、`normal_tex`、`orm_tex`、`detail_tex_a/b/c` 以及 `displacement_tex [LinearData]`）及各自对应的 `TextureUsage`（同一张贴图若同时作为普通颜色与特定阈值 `Cutout(threshold)` 使用会拥有独立校准 Mip 链），去重后通过 `workers.parallel_for_with_priority(JobPriority::Background, ...)` 并行调用 `bake_texture(tex, usage, /*force_persist*/ true, vtex_dir)` 写入 `.vtex` 缓存。
