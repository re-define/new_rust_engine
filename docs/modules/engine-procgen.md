# `engine-procgen` — 程序化植物、地质岩体与多尺度生态生成

- **所属层级**：Layer 1 — 资产与模拟领域层（Procedural Asset Synthesis & Hierarchical Biome Layer）
- **Crate 路径**：`crates/engine-procgen`
- **工作区依赖**：仅 `engine-assets`（及 `glam`、`serde`），**零 Vulkan / RHI / ECS 依赖**。

---

## 1. 模块职责与系统定位

`engine-procgen` 负责引擎内纯几何程序化资产合成与大世界多尺度生态散布规划：

1. **零 Alpha Card 纯三维植物合成（`foliage`）**：基于黄金角叶序学（Phyllotaxis）、三维 V 折立体针叶簇、凹槽根部扩张树干与 12 骨骼无 WPO 层级风场蒙皮，生成独立高精度树木网格及 6×–12× 显存压缩的 `NaniteAssembly` 模块化树木。
2. **3D Voronoi 脆性劈理岩体与无缝 PBR/16-bit 位移贴图（`geology` & `pbr`）**：在二十面体细分网格上结合多项式平滑最小值 Voronoi 半空间切削、倾斜沉积岩层与双频 3D 脊状分形噪声生成岩体，并通过 4D 环面周期投影合成 100% 无缝平铺的 PBR 贴图与 16-bit 高度位移图。
3. **声明式生物群落散布（`biome`）**：结合海拔、坡度连续概率衰减、海岸距离与跨层二维空间哈希 Poisson 排斥求解区块内植物/岩石落位；P3 起以逐候选确定性 RNG + 3×3 邻域三级边界分解在区块全域 `[0, L)` 采样，彻底消除旧版硬编码 `1.0 m` 边缘死区走廊且跨缝零 Poisson 违例。
4. **多层级运行时生成调度器（`HiGenScheduler`）**：按相机视线前向加权评分、每帧毫秒预算与向外滞回半径增量产出 `HiGenDelta::{Generated, Cleaned}`，由 `engine-runtime::HiGenRuntime` 桥接挂载为零 ECS 实体的 `FastGeoPage`。

---

## 2. 真实源码目录结构

```text
crates/engine-procgen/src/
├── lib.rs       # 公共符号重导出
├── rng.rs       # 确定性 64 位 LCG 伪随机数生成器 Rng (乘数 6364136223846793005)
├── pbr.rs       # synthesize_heightmap_pbr 周期环绕中央差分法线 + 五点拉普拉斯曲率粗糙度/反照率合成
├── foliage.rs   # TreeSpecies, FoliageRecipe, 纯 3D 树木网格、NaniteAssembly 针叶树与树皮 PBR 生成
├── geology.rs   # RockKind, GeologyRecipe, 3D Voronoi 劈理岩体与 4D 环面无缝岩石 PBR/16-bit 位移贴图
├── baker.rs     # BakedVirtualGeometry 虚拟几何分页 DAG 烘焙辅助包装器
├── biome.rs     # BiomeLayerRule, PointPattern(Scatter/Grid), PoissonHashGrid 与 evaluate_pcg_chunk[_ex]
└── higen.rs     # HiGenCellKey, HiGenTier, HiGenConfig, HiGenDelta, HiGenScheduler 多尺度增量生成调度器
```

---

## 3. 核心数据结构与跨模块编码契约

- **植物顶点属性编码（配合 `MeshFlags::UV_BAKED_VERTEX_ATTRS` 与 `MaterialFlags::VERTEX_PALETTE`）**：
  - `uv.x` $\in [0.24, 1.0]$：3D 树冠体积环境光遮蔽（树干根部与内膛暗，外冠亮）；
  - `uv.y`：表面类别与积雪混合权重（`0.0` = 树皮，`0.50` = 针叶主色，`0.50..=0.98` = 朝天枝叶顶部积雪覆盖度）。
- **`GeneratedFoliageAssembly`**：由 4 个唯一几何部件（`[0]` 树干+顶梢、`[1]` 下层垂枝、`[2]` 中层枝、`[3]` 上层仰枝）与 45–65 个 `AssemblyPartPlacement { part_index, local_transform, bone_index, tint }` 微实例构成，仅烘焙 1 份部件 DAG/BVH。
- **`HiGenCellKey::fast_geo_page_tag()` 命名空间隔离契约**：
  - 对 `(tier, coord)` 做 `splitmix64` 哈希后掩码至 **`0x2000_0000..=0x3fff_ffff`**：
    ```rust
    0x2000_0000 | ((h as u32) & 0x1fff_ffff)
    ```
  - 与 `.wcell` 区块主静态页（`page_tag == 0`）及 `DataLayerManager` 动态图层页（`0x4000_0000 | id`）在位空间上完全正交，可安全在同一 `World` 区块内独立挂载与卸载。

---

## 4. 核心算法与数学公式

### 4.1 黄金角叶序三维树木与 12 骨骼风场蒙皮（`foliage.rs`）
1. **凹槽根部扩张树干**：树干基底深入地下 `-1.4 m` 防止陡坡悬空，沿归一化高度 $f \in [0, 1]$ 按半径曲线 $r(f) = r_0(1 - 0.90 f)^{1.15}$ 挤出 9 边形管体，底部叠加 `1.48× / 1.15×` 根部扩张与 5 瓣竖向正弦凹槽 $1 + A_{\text{flute}}\sin(5\theta + 0.4 i)(1 - y_n)$。
2. **黄金角轮生枝与三维立体针叶簇**：每轮主枝方位角递增黄金角 $\Phi = 2.3999631\text{ rad} \approx 137.508^\circ$，枝条沿重力下垂再向阳微翘抛物线 $y(s) = d_y s + 0.22 s^2$ 延伸；末端与两侧实例化由 3 片互成 $120^\circ$ 的 V 折立体三角形鳍片组成的针叶束（每簇 6 个实心三角形，完全消除半透明 Overdraw）。
3. **12 骨骼层级蒙皮**：骨骼 `0..=4` 构成树干脊柱链（`TrunkBase` 单位阵锁死最低 6% 根部顶点），`5..=8` 与 `9..=11` 分别为下/上层径向大枝；顶点按高度 `smoothstep` 与方位角余弦 $\cos(\text{az} - \theta_b)$ 分配最多 4 路骨骼权重并量化至精确和 `255`。

### 4.2 多项式平滑最小值 Voronoi 岩体与 4D 环面无缝贴图（`geology.rs`）
- 在 $s$ 级细分二十面体（$20 \cdot 4^s$ 面）上随机生成 $N \in [8, 64]$ 个劈理半空间平面 $(\hat{\mathbf{p}}_k, d_k)$。对满足 $\hat{\mathbf{u}}\cdot\hat{\mathbf{p}}_k > 0.12$ 的单位球方向 $\hat{\mathbf{u}}$，射线截距 $d_{\text{plane}} = \frac{d_k}{\hat{\mathbf{u}}\cdot\hat{\mathbf{p}}_k}$ 通过锐度 $k = 18$ 的多项式 Soft-Min 切削出锋利岩面而避免网格自交尖刺：
  $$h = \operatorname{clamp}\!\left(0.5 - 9.0(r_{\text{vor}} - d_{\text{plane}}),\ 0,\ 1\right), \qquad r_{\text{vor}} \leftarrow d_{\text{plane}} + (r_{\text{vor}} - d_{\text{plane}})h - 0.015\,h(1 - h)$$
- 叠加倾角 $\alpha_{\text{dip}}$ 的沉积层理台阶与双频脊状分形噪声 `ridged_fbm3`（每倍频 $r = 1 - |2\,\text{vnoise3}(\mathbf{p}) - 1|$，累加 $r^2 \cdot \text{amp}$，频率 $\times 2.07$，振幅 $\times 0.48$）。
- 岩石 PBR 与 16-bit 位移贴图在 4D 环面周期嵌入坐标 $\mathbf{p}(u, v) = (2.2\cos 2\pi u + \phi,\ 2.2\sin 2\pi v,\ 2.2\sin 2\pi u + 2.2\cos 2\pi v)$ 上采样 3D 噪声，结合五点拉普拉斯曲率 $\Delta h = h - \frac{1}{4}(h_L + h_R + h_U + h_D)$ 驱动棱线风化粗糙度。

### 4.3 连续坡度密度、Poisson 空间哈希排斥与 `HiGen` 视线加权评分（`biome.rs`, `higen.rs`）
- **坡度连续概率剔除**：令 $t = \operatorname{clamp}\!\left(\frac{n_y - n_{y,\min}}{w_s},\ 0,\ 1\right)$，以三次 Hermite 密度 $\rho = t^2(3 - 2t)$ 接受采样点；二维空间哈希网格上对任意两实例强制对称最大冠幅排斥 $\|\mathbf{x}_1 - \mathbf{x}_2\|_2 \ge \max(r_1, r_2)$。
- **逐候选确定性 RNG（P3）**：候选 $k$ 的抖动、坡度接受、偏航与缩放全部由 `biome_candidate_rng(seed, cx, cz, rule, k)` 独立派生，与求值顺序及是否被裁剪无关，因此相邻区块对同一候选的计算逐比特一致。
- **3×3 无缝三级边界分解（P3）**：令最大竞争半径 $h = \max r$、$c = 1.75h$，区块边长 $L \ge 4.5h$（不满足时退化为单块求值）。按候选到所属区块边缘的距离 $(d_x, d_z)$ 分层：
  - Tier 0（内部）：$d_x \ge h \wedge d_z \ge h$，不同区块内部间距 $\ge 2h > r$，互不干扰；
  - Tier 1（边带）：仅靠近一条缝，任意 X 边带与 Z 边带间距 $\ge \sqrt{0.75^2+0.75^2}\,h \approx 1.06h > h$，彼此独立且只依赖 Tier 0；
  - Tier 2（角块）：$d_x < c \wedge d_z < c$，相邻角块间距 $L - 2c \ge h$，只依赖相邻 Tier 0/1。
  按 Tier 0 → 1 → 2 顺序向同一 Poisson 网格插入 3×3 邻域候选（只保留与本区块四缝/四角相关者），仅输出本区块候选。由于每一层的接受结果只依赖更低层且各区块计算相同，全局点集与区块划分无关，跨缝无重叠、无死区。
- **`HiGenScheduler` 评分与滞回卸载**：
  $$\text{score} = \|\boldsymbol{\Delta}_{xz}\|_2 \cdot \Big(1 - w_{\text{dir}}\max\!\big(0,\ \widehat{\boldsymbol{\Delta}_{xz}} \cdot \widehat{\mathbf{f}_{xz}}\big)\Big), \qquad w_{\text{dir}} \in [0.0, 0.9]$$
  按 `score` 升序在 `max_cells_per_frame` 与 `max_budget_ms` 双预算内增量生成；当已驻留 Cell 距相机超过 $\max(r_{\text{cleanup}}, r_{\text{gen}}) + 0.75 s$ 时发出 `HiGenDelta::Cleaned`。

---

## 5. 相关文档

- 资产与 `.ndag`/`.vtex` 格式：[engine-assets.md](engine-assets.md)
- 世界分区与 `FastGeoPage` 挂载：[engine-world.md](engine-world.md)
- 运行时 `HiGenRuntime` 桥接：[engine-runtime.md](engine-runtime.md)
