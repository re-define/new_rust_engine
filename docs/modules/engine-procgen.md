# `engine-procgen` — 生物群落散布与分层生成调度

- **所属层级**　Layer 1
- **Crate 路径**　`crates/engine-procgen`
- **实现入口**　[biome.rs](../../crates/engine-procgen/src/biome.rs) · [higen.rs](../../crates/engine-procgen/src/higen.rs) · [rng.rs](../../crates/engine-procgen/src/rng.rs)

## 职责与边界

生成器把环境采样和种子转换成确定性的候选点及增删请求。世界实体、静态页和资产属于调用方，生成器不直接改变世界。

- **工作区依赖**　`engine-core`（及 `glam`、`serde`），无 `engine-assets` / Vulkan / RHI / ECS 依赖。

## 数据流与生命周期

按区域与层级派生随机序列，使用邻域候选完成边界排斥。`HiGenScheduler` 在预算内选择要生成和清退的区域。`engine-sim` 把已接受的结果转换为可挂载的几何页。

### 跨模块编码契约

- `HiGenCellKey::fast_geo_page_tag()` 范围为 `0x2000_0000..=0x3fff_ffff`，与主静态页 `0` 和 DataLayer 的 `0x4000_0000+` 分离。低 29 位从高到低依次为层级 4 位、X 12 位、Z 13 位。`HiGenScheduler::new` 拒绝超过 16 层的配置，防止同坐标不同层互相覆盖。
- 坐标在 `[-2048, 2047] × [-4096, 4095]` 内唯一，越界后按 X 4096、Z 8192 个网格循环。[世界页表](../../crates/engine-world/src/fast_geo/registry.rs)以世界区块坐标和标签共同寻址。[HiGenRuntime](../../crates/engine-sim/src/higen.rs)按完整生成网格键保存页的弱引用，清退时核对挂载实例，避免误删同键替换页。每帧先按 `(tier, x, z)` 升序发送 `Cleaned`，再发送 `Generated`。
- 相机搜索窗口在 `i32` 两端截断，散布跳过越界的邻区，防止回绕或重复枚举边缘格。坐标和距离在求值时仍为 `f32`，极远坐标下相邻采样点可能失去精度。

### 计算方法与适用条件

#### 连续坡度密度、Poisson 空间哈希排斥与 3×3 无缝边界分解（`biome.rs`）
- **坡度连续概率剔除**　令 $t = \operatorname{clamp}\!\left(\frac{n_y - n_{y,\min}}{w_s},\ 0,\ 1\right)$，以三次 Hermite 密度 $\rho = t^2(3 - 2t)$ 接受采样点。通过排斥检查的实例满足对称最大冠幅间距 $\|\mathbf{x}_1 - \mathbf{x}_2\|_2 \ge \max(r_1, r_2)$。
- 单次求值复用一个方形网格与三组候选缓冲。默认按规则重置网格，`cross_layer_exclusion` 开启时所有规则共用网格。半径超过 `0.1 m` 才启动排斥检查；共享时，即使早期规则半径为零，也登记落点供后续有半径的规则查询。
- `PoissonGrid` 按候选数限制桶头表。计数包含实际参与的 1 或 9 个区块，共享模式还会汇总各层候选。含边界的桶头最多为 1024 × 1024 个 `u32`。稀疏大区块扩大桶宽，同一桶内仍按实际半径逐点检查，候选顺序与数量不受表大小限制。该上限仅约束桶头表，点列表与输出另计。
- **逐候选确定性 RNG**　候选 $k$ 的抖动、坡度接受、偏航与缩放全部由 `biome_candidate_rng(seed, cx, cz, rule, k)` 独立派生，与求值顺序及裁剪无关，相邻区块对同一候选计算逐比特一致。
- **3×3 无缝三级边界分解**　令最大竞争半径 $h = \max r$、$c = 1.75h$，要求 $h > 0.1$ 且区块边长 $L \ge 4.5h$（不满足时退化为单块求值）。按候选到所属区块边缘的距离 $(d_x, d_z)$ 分层：
  - Tier 0（内部）：$d_x \ge h \wedge d_z \ge h$，不同区块内部间距 $\ge 2h > r$，互不干扰；
  - Tier 1（边带）：仅靠近一条缝，任意 X 边带与 Z 边带间距 $\ge \sqrt{0.75^2+0.75^2}\,h \approx 1.06h > h$，彼此独立且只依赖 Tier 0；
  - Tier 2（角块）：$d_x < c \wedge d_z < c$，相邻角块间距 $L - 2c \ge h$，只依赖相邻 Tier 0/1。
  按 Tier 0 → 1 → 2 顺序向同一 Poisson 网格插入 3×3 邻域候选并仅输出本区块候选。

#### `HiGenScheduler` 视线加权评分与滞回卸载（`higen.rs`）
$$\text{score} = \|\boldsymbol{\Delta}_{xz}\|_2 \cdot \Big(1 - w_{\text{dir}}\max\!\big(0,\ \widehat{\boldsymbol{\Delta}_{xz}} \cdot \widehat{\mathbf{f}_{xz}}\big)\Big), \qquad w_{\text{dir}} \in [0.0, 0.9]$$
同一层使用相同的 `tier_seed`，使相邻网格复算相同邻域候选。调度器按配置顺序处理各层，复用候选数组，按 `(score, HiGenCellKey)` 选出前 `max_cells_per_frame` 个并仅对入选部分排序；层预算为零时跳过。全局 `max_budget_ms` 为软预算，存在可生成候选时先保证一格进度，此后在每次生成前检查耗时，超时则停止剩余层生成。

当驻留网格中心到相机的距离超过 $\max(r_{\mathrm{cleanup}}, r_{\mathrm{gen}}) + 0.75s$ 时触发卸载（$s$ 为网格边长）。

## 修改与扩展

新增散布规则需要同时定义局部过滤与相邻区域的冲突顺序。保持种子和区域身份稳定。调整调度评分时保留远离相机后的清退路径，避免重访叠加旧实例。

### 源码布局

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-procgen/src/lib.rs) | `TerrainSurface` | 顶层导出与共享地形高度/法线查询契约 |
| [`src/rng.rs`](../../crates/engine-procgen/src/rng.rs) | `Rng` | 确定性 64 位 LCG 伪随机数生成器（乘数 `6364136223846793005`） |
| [`src/biome.rs`](../../crates/engine-procgen/src/biome.rs) | `BiomeLayerRule`、`PointPattern`、`SurfaceSamplers`、`evaluate_pcg_chunk[_ex]` | 扁平链表 `PoissonGrid` 与 3×3 无缝生物群落散布（单测见 [`src/biome/tests.rs`](../../crates/engine-procgen/src/biome/tests.rs)） |
| [`src/higen.rs`](../../crates/engine-procgen/src/higen.rs) | `HiGenCellKey`、`HiGenTier`、`HiGenConfig`、`HiGenDelta`、`HiGenScheduler` | 多尺度增量生成与滞回清理调度器（单测见 [`src/higen/tests.rs`](../../crates/engine-procgen/src/higen/tests.rs)） |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-procgen`。

稀疏区块回归用 128 m 地块和两层候选，在共享与独立排斥之间反复切换，检查重叠点、保留顺序和桶数。远距相机回归覆盖正负坐标边界、原页清退及返回时的种子重放。若重访出现缺口，先查调度层的视线权重、预算和清退顺序，再查同一世界区块内的页标签是否冲突。

### 关联文档

- 世界分区与 `FastGeoPage` 挂载：[engine-world.md](engine-world.md)
- 运行时 `HiGenRuntime` 桥接：[engine-sim.md](engine-sim.md)
- 风格化场景 `HiGen` 实机接入：[scene-meadow.md](scene-meadow.md)
