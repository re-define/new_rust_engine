# `engine-baker` — 离线几何与纹理烘焙

- **Crate 路径**　[`crates/engine-baker`](../../crates/engine-baker/Cargo.toml)
- **实现入口**　[lib.rs](../../crates/engine-baker/src/lib.rs) · [tests.rs](../../crates/engine-baker/src/tests.rs)

## 职责与边界

烘焙器消费 CPU 资产和工作池，按内容键生成几何与纹理归档。场景构建由调用者完成，设备上传和运行时驻留另有所有者。

## 数据流与生命周期

[离线烘焙器](../../crates/engine-baker/src/lib.rs)向资产加载器提供明确的可写目标。发布时只认目标目录内复读成功的文件，不能将用户机器上的命中或内存回退算入交付物。

烘焙已有 `.rpack` 的场景前，发布者必须把未进入活动机位的聚合网格装入 CPU 注册表。[Studio 离线烘焙](../../apps/citadel-studio/src/bake.rs)与[游戏发布](../../crates/engine-player/src/package.rs)共用此步骤。游戏以暂存目录重建后的注册表为准，避免收录构建过程的临时网格。

跨场景汇总候选并去重，分派烘焙工作，检查持久产物与流送页，再把成功结果计入命中集合。失败项必须保留重试路径。输出统计分别记录新建与复用。

### 产物和重试

[OfflineBaker](../../crates/engine-baker/src/lib.rs)在一次离线任务中跨场景复用成功集合。单批 `BakeSceneReport` 区分新烘焙与命中，`finish_inventory` 输出整次任务的成本清单。失败批次不得把未验证的键发布为成功。修复依赖后可用同一实例重试。

### 烘焙流水线

1. **依赖与候选**　先解析材质槽并生成纹理任务。任一纹理缺失时整批返回错误。网格由 `AssetRegistry` 提供 `Arc<MeshAsset>` 快照，先过滤不参与 DAG 的网格，再按 `(mesh.name, AssetId)` 升序排列。
2. **并行计算网格键**　后台工作池为每个候选构造 [MeshBake](../../crates/engine-assets/src/dag_paging/archive.rs)。结果按输入次序汇集，按 `key()` 去重后保留字典序最小的别名。每个候选只扫描一次源网格计算内容键，同一批次共用目标目录配置。稳定 ID 下的热替换须重新计算内容键。
3. `MeshBake::load_or_bake` 与运行时共用元数据和根页校验。离线额外要求有效磁盘路径，`audit_streaming_pages` 按目录顺序校验每个流送页 CRC32，失败时定位路径和偏移。成本报告分列根页、磁盘流送量和解码量。
4. 通过 `MaterialAsset::texture_slots()` 收集纹理，注册表内按 `(AssetId, TextureUsage)` 去重，跨场景按 `TextureBake` 的内容键复用。不得把色彩空间或用途不同的引用当成同一份压缩结果。

## 修改与扩展

新增资产语义要同时改收集器、内容键和归档读写。输出格式变更时提供新版本并定义旧缓存的拒绝方式，复用路径与首次写出执行同一套校验。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-baker`。

[包级回归](../../crates/engine-baker/src/tests.rs)用多别名和同一 ID 的网格热替换核对 CSV、实际文件及运行时命中结果。几何或体素策略变化应生成新归档。故意损坏一个流送页时，错误应指出来源，恢复文件后允许用同一烘焙器重试。

参阅 [engine-assets](engine-assets.md) · [citadel-studio](citadel-studio.md)。
