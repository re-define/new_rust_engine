# `engine-procgen` — 声明式生物群落散布与多尺度运行时生成调度（`HiGen`）

- **所属层级**：Layer 1 — 资产与模拟领域层（Procedural World Scatter & Hierarchical Runtime Generation）
- **Crate 路径**：`crates/engine-procgen`
- **工作区依赖**：仅 `engine-core`（及 `glam`、`serde`），**零 `engine-assets` / Vulkan / RHI / ECS 依赖**。

---

## 1. 模块职责与系统定位

`engine-procgen` 负责大世界声明式生态散布与多层级运行时程序化生成调度：

1. **声明式生物群落散布（`biome`）**：结合海拔、坡度连续概率衰减、海岸距离与跨层二维空间哈希 Poisson 排斥求解区块内植物/岩石落位；通过逐候选确定性 RNG 与 3×3 邻域三级边界分解在区块全域 `[0, L)` 无缝采样，彻底消除区块接缝死区走廊且跨缝零 Poisson 违例。
2. **多层级运行时生成调度器（`HiGenScheduler`）**：对标 UE 5.10 PCG `HiGen` / `RuntimeGen`，按相机视线前向加权评分、每帧 Cell 数与毫秒双预算以及向外滞回半径增量产出 `HiGenDelta::{Generated, Cleaned}`，由运行时 `HiGenRuntime` 桥接挂载为零 ECS 实体的 `FastGeoPage`。

---

## 2. 真实源码目录结构

```text
crates/engine-procgen/src/
├── lib.rs       # 公共符号重导出
├── rng.rs       # 确定性 64 位 LCG 伪随机数生成器 Rng (乘数 6364136223846793005)
├── biome.rs     # BiomeLayerRule, PointPattern(Scatter/Grid), PoissonHashGrid 与 evaluate_pcg_chunk[_ex]
└── higen.rs     # HiGenCellKey, HiGenTier, HiGenConfig, HiGenDelta, HiGenScheduler 多尺度增量生成调度器
```

---

## 3. 核心数据结构与跨模块编码契约

- **`HiGenCellKey::fast_geo_page_tag()` 命名空间隔离契约**：
  - 对 `(tier, coord)` 做 `engine_core::splitmix64` 哈希后掩码至 **`0x2000_0000..=0x3fff_ffff`**：
    ```rust
    0x2000_0000 | ((h as u32) & 0x1fff_ffff)
    ```
  - 与 `.wcell` 区块主静态页（`page_tag == 0`）及 `DataLayerManager` 动态图层页（`0x4000_0000 | id`）在位空间上完全正交，可安全在同一 `World` 区块内独立挂载与卸载。

---

## 4. 核心算法与数学公式

### 4.1 连续坡度密度、Poisson 空间哈希排斥与 3×3 无缝边界分解（`biome.rs`）
- **坡度连续概率剔除**：令 $t = \operatorname{clamp}\!\left(\frac{n_y - n_{y,\min}}{w_s},\ 0,\ 1\right)$，以三次 Hermite 密度 $\rho = t^2(3 - 2t)$ 接受采样点；二维空间哈希网格上对任意两实例强制对称最大冠幅排斥 $\|\mathbf{x}_1 - \mathbf{x}_2\|_2 \ge \max(r_1, r_2)$。
- **逐候选确定性 RNG**：候选 $k$ 的抖动、坡度接受、偏航与缩放全部由 `biome_candidate_rng(seed, cx, cz, rule, k)` 独立派生，与求值顺序及是否被裁剪无关，相邻区块对同一候选的计算逐比特一致。
- **3×3 无缝三级边界分解**：令最大竞争半径 $h = \max r$、$c = 1.75h$，区块边长 $L \ge 4.5h$（不满足时退化为单块求值）。按候选到所属区块边缘的距离 $(d_x, d_z)$ 分层：
  - Tier 0（内部）：$d_x \ge h \wedge d_z \ge h$，不同区块内部间距 $\ge 2h > r$，互不干扰；
  - Tier 1（边带）：仅靠近一条缝，任意 X 边带与 Z 边带间距 $\ge \sqrt{0.75^2+0.75^2}\,h \approx 1.06h > h$，彼此独立且只依赖 Tier 0；
  - Tier 2（角块）：$d_x < c \wedge d_z < c$，相邻角块间距 $L - 2c \ge h$，只依赖相邻 Tier 0/1。
  按 Tier 0 → 1 → 2 顺序向同一 Poisson 网格插入 3×3 邻域候选并仅输出本区块候选，全局点集与区块划分无关，跨缝无重叠、无死区。

### 4.2 `HiGenScheduler` 视线加权评分与滞回卸载（`higen.rs`）
$$\text{score} = \|\boldsymbol{\Delta}_{xz}\|_2 \cdot \Big(1 - w_{\text{dir}}\max\!\big(0,\ \widehat{\boldsymbol{\Delta}_{xz}} \cdot \widehat{\mathbf{f}_{xz}}\big)\Big), \qquad w_{\text{dir}} \in [0.0, 0.9]$$
同一 Tier 下所有 Cell 共享一致的 `tier_seed`（不混入 Cell 坐标），确保 `biome.rs` 3×3 邻域分解在跨 Cell 边界处生成完全相同的候选点与零违例 Poisson 间距；按 `score` 升序在 `max_cells_per_frame` 与 `max_budget_ms` 双预算内增量生成；当已驻留 Cell 距相机超过 $\max(r_{\text{cleanup}}, r_{\text{gen}}) + 0.75 s$ 时发出 `HiGenDelta::Cleaned`。

---

## 5. 相关文档

- 世界分区与 `FastGeoPage` 挂载：[engine-world.md](engine-world.md)
- 运行时 `HiGenRuntime` 桥接：[engine-runtime.md](engine-runtime.md)
- 风格化场景 `HiGen` 实机接入：[scene-meadow.md](scene-meadow.md)
