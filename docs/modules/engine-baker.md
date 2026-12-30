# `engine-baker` — 离线几何与纹理烘焙

- **所属层级**　Layer 4
- **Crate 路径**　`crates/engine-baker`
- **实现入口**　[lib.rs](../../crates/engine-baker/src/lib.rs) · [tests.rs](../../crates/engine-baker/src/tests.rs)

## 职责与边界

烘焙器消费 CPU 资产和工作池，按内容键生成几何与纹理归档。场景构建由调用者完成，设备上传和运行时驻留另有所有者。

- **工作区依赖**　仅 `engine-assets`、`engine-jobs`（依赖隔离边界见 [契约与接口](../contracts-and-interfaces.md)）。

## 数据流与生命周期

[离线烘焙器](../../crates/engine-baker/src/lib.rs)向资产加载器提供明确的可写目标。发布时只认目标目录内复读成功的文件，不能将用户机器上的命中或内存回退算入交付物。

烘焙已有 `.rpack` 的场景前，发布者必须把未进入活动机位的聚合网格装入 CPU 注册表。[Studio 离线烘焙](../../apps/citadel-studio/src/bake.rs)与[游戏发布](../../crates/engine-player/src/package.rs)共用此步骤。游戏以暂存目录重建后的注册表为准，避免收录构建过程的临时网格。

跨场景汇总候选并去重，分派烘焙工作，检查持久产物与流送页，再把成功结果计入命中集合。失败项必须保留重试路径。输出统计分别记录新建与复用。

### 产物与输入条件

`engine-baker` 是无 Vulkan、无窗口/UI、无视频编码器依赖的纯 CPU 离线资产烘焙库，消费 `AssetRegistry` 与 `WorkerPool`，在磁盘缓存目录中跨场景去重生成并校验运行时所需的派生二进制归档：

1. **内容寻址 `.ndag` v13 虚拟几何并行烘焙**　对满足 `DAG_ELIGIBLE` 的网格按 64 位内容哈希跨场景去重，在 `WorkerPool` 后台优先级并行烘焙统一三角 + $4\times 4\times 4$ SGGX 体素分页簇层级，并强制校验磁盘持久化与全流送页 CRC32（禁止静默退化为内存态）。
2. **语义槽位去重 `.vtex` v5 稀疏虚拟纹理烘焙**　按内容键与材质槽采样语义（BC7_sRGB / BC5 法线 / BC7 线性 / Alpha 截断族 / 1D 调色板）去重压缩并持久化物理瓦片金字塔。
3. **确定性成本统计**　输出字典序稳定的 18 列 `mesh_costs.csv` 审计清单与缓存目录占用统计。

源码位于 [`src/lib.rs`](../../crates/engine-baker/src/lib.rs)（导出 `BakeSceneReport`、`OfflineBaker`、`write_mesh_cost_inventory`、`count_cached_ext`），单测位于 [`src/tests.rs`](../../crates/engine-baker/src/tests.rs)，覆盖跨注册表去重、纹理语义、位移槽、失败后重试、流送页损坏检测与 CSV 一致性。

### 核心接口与事务契约

- **`BakeSceneReport`**　汇总单次注册表烘焙计数：`unique_dags`、`baked_dags`、`hit_dags`、`voxel_dags`、`root_pages`、`stream_pages`、`vtex_total`、`vtex_baked`、`vtex_hits` 及 18 列审计记录 `csv_rows: Vec<String>`。
- **`OfflineBaker::bake_registry(&mut self, assets, workers) -> Result<BakeSceneReport>`**　经 `WorkerPool::try_map_mut_with_priority` 在 `JobPriority::Background` 并行执行并按输入顺序汇集结果。材质引用缺失纹理时返回错误。
- **失败可重试语义**　`seen_dags: HashSet<u64>`、`seen_vtex: HashSet<u128>`、累计计数与审计清单仅在整批网格与纹理全部成功后才提交。失败后可用同一 `OfflineBaker` 重试，已写盘文件会作为缓存命中重新校验。
- **清单与统计**　单次报告与 `finish_inventory` 各自独立保存审计行，后者排序后经 `BufWriter` 写出并显式刷新。`count_cached_ext` 用于 CLI 汇总缓存占用，扫描异常时向 `stderr` 明确报告统计不完整。

### 烘焙流水线

1. **确定性代表名排序与去重**　从 `AssetRegistry` 收集 `Arc<MeshAsset>` 后先按 `(mesh.name, AssetId)` 升序排列，确保多别名共享几何体始终选出确定性代表名称，再以 `compute_paged_dag_hash(&mesh, allow_vox)` 去重。
2. **后台并行 `.ndag` 构建与流送页 CRC32 审计**　`load_or_bake_paged_dag_metadata` 校验目录连续性、元数据与根页；`bake_mesh` 要求存在有效磁盘路径，随后 `audit_streaming_pages` 定位首个流送页，按目录顺序复用单页缓冲逐页校验盘上字节 CRC32（损坏时返回路径与字节偏移），并计算根簇数与三类存储体积：

$$
N_{\text{root\_clusters}} = \sum_{g \in \text{groups}[\text{root\_start}..+\text{root\_count}]} \bigl(g.\text{count\_and\_page} \mathbin{\&} \text{0xFFFF}\bigr)
$$

$$
B_{\text{root\_disk}} = \sum_{p \in \text{RootPages}} p.\text{bulk\_size}, \qquad
B_{\text{stream\_disk}} = \sum_{p \in \text{StreamPages}} p.\text{bulk\_size}, \qquad
B_{\text{decoded}} = \sum_{p} \bigl(p.\text{page\_size} + p.\text{fixup\_size}\bigr)
$$

3. **8 槽纹理两级去重**　遍历 `MaterialAsset::texture_slots()`（`albedo_tex`、`normal_tex`、`orm_tex`、`uv_lut_tex`、`detail_tex_a/b/c`、`displacement_tex`），先在单个注册表内按 `(AssetId, TextureUsage)` 去重，再并行构造 `TextureBake::new(tex, usage, true)` 并按 128 位内容归档键 `TextureBake::key()` 执行批内与跨场景去重。内容与语义相同的不同纹理共享归档，像素变更或采样语义/裁切阈值不同则保持独立；`TextureBake::bake(dir)` 对命中执行完整块校验，损坏时自动重建，无法落盘时返回错误。

## 修改与扩展

新增资产语义要同时改收集器、内容键和归档读写。输出格式变更时提供新版本并定义旧缓存的拒绝方式，复用路径与首次写出执行同一套校验。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-baker`。

用两份引用同一源文件的场景连续烘焙。首轮看实际创建数，第二轮看缓存命中。故意损坏某一页后确认失败能指明来源，修复后可重试。

### 关联文档

- 虚拟几何与虚拟纹理格式规范：[engine-assets.md](engine-assets.md)
- CLI 离线烘焙入口（`--bake-dags`）：[citadel-studio.md](citadel-studio.md)
- 依赖边界：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
