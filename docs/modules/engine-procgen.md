# `engine-procgen` — 声明式生物群落散布与多尺度运行时生成调度（`HiGen`）

- **所属层级**：Layer 1 — 资产与模拟领域层（Procedural World Scatter & Hierarchical Runtime Generation）
- **Crate 路径**：`crates/engine-procgen`
- **工作区依赖**：仅 `engine-core`（及 `glam`、`serde`），**零 `engine-assets` / Vulkan / RHI / ECS 依赖**。

---

## 1. 模块职责与系统定位

`engine-procgen` 负责大世界声明式生态散布与多层级运行时程序化生成调度：

1. **声明式生物群落散布（`biome`）**：结合海拔、坡度连续概率衰减、海岸距离与跨层二维空间哈希 Poisson 排斥求解区块内植物/岩石落位；通过逐候选确定性 RNG 与 3×3 邻域三级边界分解在区块全域 `[0, L)` 无缝采样，在满足邻域条件时减少接缝处的重叠与空带。
2. **多层级运行时生成调度器（`HiGenScheduler`）**：对标 UE 5.10 PCG `HiGen` / `RuntimeGen`，按相机视线前向加权评分、每帧 Cell 数与毫秒双预算以及向外滞回半径增量产出 `HiGenDelta::{Generated, Cleaned}`，由 `engine_sim::higen::HiGenRuntime` 桥接挂载为零 ECS 实体的 `FastGeoPage`。

---

## 2. 真实源码目录结构

```text
crates/engine-procgen/src/
├── lib.rs       # 公共符号重导出与共享 TerrainSurface 高度/法线查询契约
├── rng.rs       # 确定性 64 位 LCG 伪随机数生成器 Rng (乘数 6364136223846793005)
├── biome.rs & biome/ # BiomeLayerRule, PointPattern(Scatter/Grid), SurfaceSamplers, 扁平侵入式链表 PoissonGrid (零 HashMap) 与 evaluate_pcg_chunk[_ex] (含 tests.rs)
└── higen.rs & higen/tests.rs # HiGenCellKey, HiGenTier, HiGenConfig, HiGenDelta, HiGenScheduler 多尺度增量生成调度器
```

---

## 3. 核心数据结构与跨模块编码契约

- `HiGenCellKey::fast_geo_page_tag()` 的范围为 `0x2000_0000..=0x3fff_ffff`，与主静态页 `0` 和 DataLayer 的 `0x4000_0000+` 分开。低 29 位从高到低分别为层级 4 位、X 12 位、Z 13 位。`HiGenScheduler::new` 拒绝超过 16 层的配置，避免同坐标的不同层互相覆盖。
- 坐标在 `[-2048, 2047] × [-4096, 4095]` 内唯一，越界后按 X 4096、Z 8192 个网格循环。`engine-sim` 用页标签索引当前挂载坐标，因此同层同时驻留的网格不能相差一个编码周期。每帧先按 `(tier, x, z)` 升序发送 `Cleaned`，再发送 `Generated`，传送到远方时可以安全复用已卸载的标签。

---

## 4. 核心算法与数学公式

### 4.1 连续坡度密度、Poisson 空间哈希排斥与 3×3 无缝边界分解（`biome.rs`）
- **坡度连续概率剔除**：令 $t = \operatorname{clamp}\!\left(\frac{n_y - n_{y,\min}}{w_s},\ 0,\ 1\right)$，以三次 Hermite 密度 $\rho = t^2(3 - 2t)$ 接受采样点；网格中通过排斥检查的实例满足对称最大冠幅间距 $\|\mathbf{x}_1 - \mathbf{x}_2\|_2 \ge \max(r_1, r_2)$。
- 单次求值复用一个方形网格与三组候选缓冲。默认按规则重置网格，`cross_layer_exclusion` 开启时所有规则共用网格。半径超过 0.1 m 才启动排斥检查。共享时，即使早期规则半径为零，也要登记落点供后续有半径的规则查询。
- **逐候选确定性 RNG**：候选 $k$ 的抖动、坡度接受、偏航与缩放全部由 `biome_candidate_rng(seed, cx, cz, rule, k)` 独立派生，与求值顺序及是否被裁剪无关，相邻区块对同一候选的计算逐比特一致。
- **3×3 无缝三级边界分解**：令最大竞争半径 $h = \max r$、$c = 1.75h$，要求 $h > 0.1$ 且区块边长 $L \ge 4.5h$（不满足时退化为单块求值）。按候选到所属区块边缘的距离 $(d_x, d_z)$ 分层：
  - Tier 0（内部）：$d_x \ge h \wedge d_z \ge h$，不同区块内部间距 $\ge 2h > r$，互不干扰；
  - Tier 1（边带）：仅靠近一条缝，任意 X 边带与 Z 边带间距 $\ge \sqrt{0.75^2+0.75^2}\,h \approx 1.06h > h$，彼此独立且只依赖 Tier 0；
  - Tier 2（角块）：$d_x < c \wedge d_z < c$，相邻角块间距 $L - 2c \ge h$，只依赖相邻 Tier 0/1。
  按 Tier 0 → 1 → 2 顺序向同一 Poisson 网格插入 3×3 邻域候选并仅输出本区块候选。区块大小、原点与种子共同决定落点。

### 4.2 `HiGenScheduler` 视线加权评分与滞回卸载（`higen.rs`）
$$\text{score} = \|\boldsymbol{\Delta}_{xz}\|_2 \cdot \Big(1 - w_{\text{dir}}\max\!\big(0,\ \widehat{\boldsymbol{\Delta}_{xz}} \cdot \widehat{\mathbf{f}_{xz}}\big)\Big), \qquad w_{\text{dir}} \in [0.0, 0.9]$$
同一层使用相同的 `tier_seed`，相邻网格由此复算相同的邻域候选。调度器按配置顺序处理各层，复用候选数组，按 `(score, HiGenCellKey)` 选出前 `max_cells_per_frame` 个并仅对入选部分排序。层预算为零时直接跳过。全局 `max_budget_ms` 是软预算，有可生成的候选时先保证一格的进度，此后在每次生成前检查耗时，超时就停止剩余层的生成。

当驻留网格中心到相机的距离超过 $\max(r_{\mathrm{cleanup}}, r_{\mathrm{gen}}) + 0.75s$ 时触发卸载，其中 $s$ 是网格边长。

---

## 5. 相关文档

- 世界分区与 `FastGeoPage` 挂载：[engine-world.md](engine-world.md)
- 运行时 `HiGenRuntime` 桥接：[engine-sim.md](engine-sim.md)
- 风格化场景 `HiGen` 实机接入：[scene-meadow.md](scene-meadow.md)
