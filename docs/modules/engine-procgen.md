# `engine-procgen` — 高精度程序化植被、地质岩体、生态分布与多尺度 `HiGen` 运行时生成

## 1. 模块定位与核心职责

`engine-procgen` 位于引擎内容合成与离线/运行时程序化生成层（Procedural Authoring & Runtime Generation Layer），仅依赖 `engine-assets`、`glam` 与 `serde`，不依赖 ECS 世界存储、物理求解器或 Vulkan 渲染器。它以确定性种子驱动纯 Rust 几何、纹理与生态摆放合成，产出可直接进入 `AssetRegistry`、`.ndag` v12 虚拟几何管线以及 `engine-world` 零实体 `FastGeoPage` 覆盖层的标准化资产。

其五大核心职责为：
1. **高精度 3D 植物与 Nanite Assembly 生成（`foliage.rs`）**：生成带弯曲凹槽树干、黄金角（$\approx 137.508^\circ$）轮生主枝、向光上翘曲线及 3 翼 V 形折叠 3D 针叶簇（零 Alpha 卡片），自动在 `uv.xy` 烘焙体积 AO 与树皮/针叶/积雪材质类别，并绑定 12 骨骼植物风场蒙皮；同时支持 1 树干 + 3 复用枝簇的模块化 `GeneratedFoliageAssembly`（达成 $5\times\text{–}12\times$ 几何压缩）。
2. **地质岩体与无缝 PBR 纹理合成（`geology.rs`、`pbr.rs`）**：基于细分二十面体（最高 20,480 三角形）施加 3D Voronoi 脆性解理面平滑截切、倾角沉积岩层与多八度脊线分形噪声，同时利用共享的中心差分与拉普拉斯曲率管线（`pbr.rs`）合成无缝 `Albedo`/`NormalGL`/`ORM` 纹理与 16 位高度置换图。
3. **规则驱动生态生物群系分布（`biome.rs`）**：支持海拔、坡度法线、连续陡坡密度渐变、海岸线净空、可插拔采样模式（`Scatter` / `Grid`）及基于 $O(1)$ 2D 空间哈希网格的层内/跨层泊松盘树冠排斥。
4. **多尺度运行时 `HiGen` 调度与 `FastGeo` 挂载契约（`higen.rs`）**：按多层网格分辨率（如 128 m / 64 m / 32 m）围绕相机以“距离 + 朝向加权”优先生成单元格，受每层单帧单元上限与全局毫秒预算约束，带迟滞半径清理，并经 `splitmix64` 生成 `0x2000_0000..=0x3FFF_FFFF` 区间的确定性 `FastGeoPage::page_tag`。
5. **统一虚拟几何烘焙入口（`baker.rs`）**：直接复用 `engine_assets::dag_paging`，将程序化生成的网格烘焙或缓存加载为标准 `.ndag` v12 统一三角 + SGGX 体素 `PagedDagMetadata`。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-procgen/
├── Cargo.toml
└── src/
    ├── lib.rs       # 模块导出（foliage / geology / biome / higen / baker）
    ├── rng.rs       # 内部共享 64 位 Knuth LCG 确定性伪随机数发生器
    ├── pbr.rs       # 内部共享周期高度图 -> Albedo / NormalGL / ORM 合成器
    ├── foliage.rs   # 3D 植物网格、树皮 PBR 与 Nanite Assembly 模块化针叶树生成
    ├── geology.rs   # 3D Voronoi 脆性解理岩体、ridged_fbm3 与岩石 PBR / 16 位置换图
    ├── biome.rs     # 声明式生态规则求值器、PointPattern 与 O(1) 泊松排斥哈希网格
    ├── higen.rs     # 多尺度 HiGenScheduler、朝向加权优先级、迟滞清理与 FastGeo page_tag
    └── baker.rs     # BakedVirtualGeometry 与 bake_cluster_lod_and_voxels (委托 engine-assets)
```

| 源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-procgen/Cargo.toml`](../../crates/engine-procgen/Cargo.toml) | crate 清单 | 依赖 `engine-assets`、`glam`、`serde` |
| [`crates/engine-procgen/src/lib.rs`](../../crates/engine-procgen/src/lib.rs) | 顶层重导出 | 公开 5 个子模块的核心配方、生成产物与调度器 API |
| [`crates/engine-procgen/src/rng.rs`](../../crates/engine-procgen/src/rng.rs) | `Rng`（crate 私有） | 64 位 LCG（`with_salt`、`next_f32`、`range`、`unit_dir`），保证跨平台确定性 |
| [`crates/engine-procgen/src/pbr.rs`](../../crates/engine-procgen/src/pbr.rs) | `PbrSample`、`synthesize_heightmap_pbr` | 周期边界高度图的中心差分法线、4 邻域拉普拉斯曲率与线性转 sRGB PBR 打包 |
| [`crates/engine-procgen/src/geology.rs`](../../crates/engine-procgen/src/geology.rs) | `GeologyRecipe`、`RockKind`、`GeneratedRockAsset`、`ridged_fbm3`、`generate_high_precision_rock`、`generate_rock_pbr_textures` | 二十面体细分、Voronoi 解理面、倾角岩层、脊线噪声与 16 位高度置换图 |
| [`crates/engine-procgen/src/foliage.rs`](../../crates/engine-procgen/src/foliage.rs) | `FoliageRecipe`、`TreeSpecies`、`GeneratedFoliageAsset`、`GeneratedFoliageAssembly`、`generate_high_precision_tree`、`generate_conifer_assembly`、`generate_bark_pbr_textures` | 树干/主枝/V 形 3D 针叶几何参数化、体积 AO 编码、12 骨骼自动蒙皮与装配体复用 |
| [`crates/engine-procgen/src/biome.rs`](../../crates/engine-procgen/src/biome.rs) | `BiomeLayerRule`、`BiomeEvaluationOptions`、`PcgChunk`、`PcgPlacement`、`PointPattern`（`Scatter`/`Grid`）、`evaluate_pcg_chunk_ex` | 地形/海岸/陡坡密度筛选与 $O(1)$ 层内及跨层泊松盘树冠竞争 |
| [`crates/engine-procgen/src/higen.rs`](../../crates/engine-procgen/src/higen.rs) | `HiGenCellKey`、`HiGenTier`、`HiGenConfig`、`HiGenBatch`、`HiGenDelta`、`HiGenStats`、`HiGenScheduler` | 多尺度单元格调度、相机朝向加权、帧预算限流、迟滞清理与确定性 `page_tag` |
| [`crates/engine-procgen/src/baker.rs`](../../crates/engine-procgen/src/baker.rs) | `BakedVirtualGeometry`、`bake_cluster_lod_and_voxels` | 统一转发至 `engine_assets::load_or_bake_paged_dag_metadata` |

### 关键配置与数据契约摘要

| 类型 | 关键参数 / 尺寸约束 | 说明 |
| --- | --- | --- |
| `GeologyRecipe` | `subdivision` 截断上限 $5$（$20 \cdot 4^5 = 20480$ 三角）；`fracture_cells` $\in [8, 64]$ | 默认悬崖 `subdivision = 4`（5,120 三角）、巨石 `3`（1,280 三角）；附 `Box` 碰撞体与 $256^2$ `displacement_u16` |
| `FoliageRecipe` | `whorl_count` $\in [4, 28]$；`GOLDEN_ANGLE = 2.3999631` rad | 树干根部下探 $-1.4\text{ m}$ 防止陡坡悬空；统一置位 `DAG_ELIGIBLE \| ALLOW_VOXEL_FALLBACK \| UV_BAKED_VERTEX_ATTRS` |
| `GeneratedFoliageAssembly` | 固定 4 个唯一零件网格（`[0]` 树干，`[1..=3]` 低/中/顶层枝簇） | 仅对 4 个零件各烘焙一次 `.ndag`，通过 30–65 个 `AssemblyPartPlacement` 复用实现 $\ge 5\times$ 压缩 |
| `HiGenCellKey` | `tier: u8` + `coord: [i32; 2]`（`Copy + Ord + Hash`） | `fast_geo_page_tag()` 稳定映射到 `0x2000_0000..=0x3FFF_FFFF` 专用标签段 |

---

## 3. 核心算法原理与数学公式

### 3.1 确定性 LCG、多八度脊线分形噪声与 3D Voronoi 脆性解理

1. **64 位确定性 LCG**（[`rng.rs`](../../crates/engine-procgen/src/rng.rs)）：采用 Knuth MMIX 乘加常数，在 $\mathbb{Z}_{2^{64}}$ 上推进并抽取高 24 位（避免低位短周期缺陷）构造 $[0, 1)$ 均匀浮点数：

$$
s_{n+1} = (6364136223846793005 \cdot s_n + 1442695040888963407) \bmod 2^{64}, \qquad u_n = \frac{s_{n+1} \gg 40}{2^{24}}
$$

2. **多八度脊线分形噪声 `ridged_fbm3`**（[`geology.rs`](../../crates/engine-procgen/src/geology.rs)）：基础噪声 $n(\mathbf{p}) \in [0, 1]$ 为 3D 格点值噪声（格点哈希经三线性 Hermite 曲线 $\mathbf{u} = \mathbf{f}^2(3 - 2\mathbf{f})$ 插值）。第 $k$ 个八度通过绝对值折叠并平方锐化山脊峰线，采用非整数间隙度（lacunarity）$2.07$ 与无理偏移向量 $\mathbf{o} = (13.1, 7.7, 19.3)$ 消除跨八度网格对齐伪影，振幅衰减率 $\gamma = 0.48$（初始 $a_0 = 0.55$）：

$$
r_k(\mathbf{p}_k) = 1 - \bigl|2\, n(\mathbf{p}_k) - 1\bigr|, \qquad \mathbf{p}_{k+1} = 2.07\,\mathbf{p}_k + \mathbf{o}, \qquad a_k = 0.55 \cdot 0.48^k
$$

$$
f_{\text{ridged}}(\mathbf{x}) = \frac{\sum_{k=0}^{O-1} a_k \cdot r_k(\mathbf{p}_k)^2}{\sum_{k=0}^{O-1} a_k} \in [0, 1]
$$

3. **3D Voronoi 解理面平滑截切与倾角岩层位移**（[`geology.rs`](../../crates/engine-procgen/src/geology.rs)）：从单位二十面体细分出的球面方向 $\mathbf{u} \in \mathbb{S}^2$ 出发，对 $N_p$ 个随机解理平面 $(\mathbf{p}_i, d_i)$（满足 $\mathbf{u}\cdot\mathbf{p}_i > 0.12$），射线至平面的径向距离为 $r_i = d_i / (\mathbf{u}\cdot\mathbf{p}_i)$。为保留尖锐岩棱同时避免奇异尖刺，采用高锐度（$k = 18$）多项式平滑最小值（Polynomial Smooth-Min）迭代截切：

$$
h = \operatorname{clamp}\!\bigl(0.5 - 9.0 \cdot \operatorname{clamp}(r_{\text{vor}} - r_i,\; -0.5,\; 0.5),\; 0,\; 1\bigr)
$$

$$
r_{\text{vor}}' = r_i + (r_{\text{vor}} - r_i) h - 0.015\, h(1 - h)
$$

随后叠加倾角为 $\theta = \text{strata\_dip\_rad}$ 的沉积层理台阶与双尺度脊线裂隙：

$$
s_{\text{strata}}(\mathbf{u}) = \left[\left(\frac{1 + \sin(2\pi (6.5(u_y\cos\theta + u_x\sin\theta) + \phi_y))}{2}\right)^{2.4} - 0.35\right] \cdot 0.22\, \lambda_{\text{strata}}
$$

$$
\mathbf{P}(\mathbf{u}) = \mathbf{u} \cdot \bigl(r_{\text{vor}} + s_{\text{strata}}(\mathbf{u}) + c_{\text{macro}}(\mathbf{u}) + c_{\text{micro}}(\mathbf{u})\bigr) \odot \mathbf{e}_{\text{extents}}
$$

### 3.2 周期高度图中心差分法线与拉普拉斯曲率 PBR 合成

`pbr.rs::synthesize_heightmap_pbr`（[`pbr.rs`](../../crates/engine-procgen/src/pbr.rs)）将 $S\times S$ 无缝周期高度场 $h(x, y) \in [0, 1]$（其中岩石纹理通过在 4D 环面嵌入 $\mathbf{p}(u,v) = (2.2\cos 2\pi u + \phi,\; 2.2\sin 2\pi v,\; 2.2\sin 2\pi u + 2.2\cos 2\pi v)$ 上采样确保首尾严格连续）转化为切线空间法线与曲率特征。令周期邻居为 $h_L = h((x-1)\bmod S, y)$、$h_R = h((x+1)\bmod S, y)$、$h_U = h(x, (y-1)\bmod S)$、$h_D = h(x, (y+1)\bmod S)$：

1. **中心差分切线空间法线**：高度面 $z(x, y) = k \cdot h(x, y)$（强度系数 $k = \text{normal\_strength}$，岩石为 $4.2$，树皮为 $3.2$）的两个切向量为 $\mathbf{t}_x = (2, 0, k(h_R - h_L))$ 与 $\mathbf{t}_y = (0, 2, k(h_D - h_U))$，叉积 $\mathbf{t}_x \times \mathbf{t}_y$ 归一化后等价于：

$$
\mathbf{n} = \operatorname{normalize}\bigl((h_L - h_R)k,\; (h_U - h_D)k,\; 1\bigr) \equiv \operatorname{normalize}\!\left(h_L - h_R,\; h_U - h_D,\; \frac{1}{k}\right)
$$

   写入 `NormalGL` 时按 $\lfloor \operatorname{clamp}((\mathbf{n}\cdot 0.5 + 0.5)\cdot 255,\; 0,\; 255) \rfloor$ 打包为无符号 8 位。

2. **离散 4 邻域拉普拉斯曲率**：

$$
\Delta h(x, y) = \operatorname{clamp}\!\left(h(x, y) - \frac{h_L + h_R + h_U + h_D}{4},\; -0.25,\; 0.25\right)
$$

   正值代表凸出岩棱（用于驱动岩石氧化边缘磨损高亮 $\text{edge\_wear} = \operatorname{clamp}(4.5\,\Delta h + 0.5, 0, 1)$ 与更低粗糙度），负值代表凹陷裂缝（更暗反照率与更低 AO）。

### 3.3 植物分支几何参数化与黄金角叶序

`foliage.rs`（[`foliage.rs`](../../crates/engine-procgen/src/foliage.rs)）采用确定性植物形态学参数方程构建全 3D 树木几何：

1. **弯曲凹槽树干**：沿归一化高度 $f \in [0, 1]$（实际高度 $y = -1.4 + f(H + 1.4)$，下探 1.4 m 防止斜坡悬空），中心线叠加二次风弯与低频正弦有机摆动，截面半径带指数锥度、底部根基外扩（第 0 环 $1.48\times$、第 1 环 $1.15\times$）与 5 棱柱状凹槽：

$$
r(f, \alpha) = \max\!\left(r_0 (1 - 0.9 f)^{1.15},\; 0.025\right) \cdot \text{flare}(i) \cdot \Bigl(1 + A_{\text{flute}} \sin(5\alpha + 0.4 i)(1 - y_n)\Bigr)
$$

2. **黄金角轮生主枝与向光上翘曲线**：第 $w$ 层树轮（归一化 $w_f \in [0, 1]$）的基准方位角按黄金角递推 $\phi_w = \phi_0 + w \cdot \phi_G$（$\phi_G = 2\pi(1 - \varphi^{-1}) \approx 2.3999631\text{ rad}$），最大化各级枝叶采光且避免垂直遮挡重叠。每根主枝沿水平单位向量 $\mathbf{h}(\text{az})$ 伸展长度 $L = R_{\text{crown}}\cdot P_{\text{species}}(w_f)\cdot \eta$，在纵向参数 $s \in [0, 1]$ 上沿抛物线先受重力下垂后向天空微翘：

$$
\mathbf{p}(s) = \mathbf{p}_{\text{attach}} + (L s)\,\mathbf{h} + L\bigl(d_y s + 0.22\, s^2\bigr)\,\hat{\mathbf{y}}, \qquad d_y = -\text{droop}\cdot(1 - 0.72 w_f) + 0.28 w_f
$$

3. **3 翼 V 形折叠 3D 针叶簇**：沿主枝两侧与枝梢实例化 3 组相隔 $120^\circ$（$\frac{2\pi}{3}$）的 V 形立体翼片（每簇 6 个三角形），彻底摒弃 Alpha-Tested 纸片。每个顶点将体积冠层遮蔽与材质类别直接编码在 `uv` 中：

$$
\text{uv}_x = \operatorname{clamp}(0.30 + 0.36\,\text{trunk}_f + 0.34\, s_f,\; 0.26,\; 1.0), \qquad \text{uv}_y = \begin{cases} 0.0, & \text{树皮} \\ 0.50, & \text{针叶} \\ 0.50 + 0.48\,s_{\text{snow}}, & \text{冠顶积雪} \end{cases}
$$

4. **Nanite Assembly 复用（`generate_conifer_assembly`）**：仅构建 1 个树干与 3 个单位长度（沿局部 `+X`）的复用枝簇（`bough_low` / `bough_mid` / `bough_top`），枝基（$x=0$）锚定骨骼 0 以便挂接至主干槽骨骼 `pl.bone_index`，枝梢按二次权重 $w_{\text{tip}} = \operatorname{clamp}(0.45 (x/x_{\max})^2, 0, 0.45)$ 混合次级枝骨实现独立梢部抖动。

### 3.4 生态生物群系陡坡密度与 $O(1)$ 跨层泊松排斥

在 [`biome.rs`](../../crates/engine-procgen/src/biome.rs) 中，每个规则层按候选数 $N_c$ 划出 $G \times G$ 抖动网格（$G = \max(\lceil\sqrt{N_c}\rceil, 2)$），通过可插拔 `PointPattern`（`Scatter` 或 `Grid`）在单元格内取点并依次过滤排除区、海岸距离、海拔与法线区间。当开启连续陡坡衰减（$\delta = \text{steepness\_falloff} > 10^{-4}$）时，按三次 Hermite 平滑步函数计算生态适宜度并进行伯努利拒绝采样：

$$
t = \operatorname{clamp}\!\left(\frac{n_y - n_{y,\min}}{\delta},\; 0,\; 1\right), \qquad \rho = t^2(3 - 2t)
$$

树冠竞争由 `PoissonHashGrid` 以 $O(1)$ 摊还复杂度判定：对跨层共享网格（`cross_layer_exclusion = true`），单元边长取全规则最大半径 $r_{\max}$，任意新点 $(\mathbf{x}, r)$ 只需扫描覆盖范围 $\pm\max(r, r_{\text{seen}})$ 内的有限网格桶，并检验对称排斥条件 $\|\mathbf{x} - \mathbf{p}_j\|_2^2 \ge \max(r, r_j)^2$，从而令高层乔木自动排斥下层灌木/岩块。

### 3.5 `HiGen` 多尺度视向加权调度与确定性 `FastGeo` 标签哈希

`HiGenScheduler`（[`higen.rs`](../../crates/engine-procgen/src/higen.rs)）将程序化散播组织为多级不同网格尺寸 $S_t$ 的层（Tier）：

1. **生成/清理迟滞环**：设相机平面位置为 $\mathbf{c}_{\text{cam}}$、单元格中心为 $\mathbf{c}_{t,i,j} = ((i+0.5)S_t, (j+0.5)S_t)$，距离 $d = \|\mathbf{c}_{t,i,j} - \mathbf{c}_{\text{cam}}\|_2$：
   - **生成准入**：$d \le R_{\text{gen}, t} + 0.5 S_t$；
   - **滞回清理**：$d > \max(R_{\text{clean}, t}, R_{\text{gen}, t}) + 0.75 S_t$。
   两阈值间的缓冲带防止相机在边界附近往复微动引发高频销毁/重建抖动。

2. **相机前向优先得分**：对未驻留的候选单元，计算其相对相机的单位方向与水平视线 $\hat{\mathbf{f}}_{\text{cam},xz}$ 的正对齐度 $\text{align} = \max\bigl(0,\; \frac{\mathbf{c} - \mathbf{c}_{\text{cam}}}{d} \cdot \hat{\mathbf{f}}_{\text{cam},xz}\bigr)$，优先得分（越小越优先）为：

$$
\operatorname{score}(t, i, j) = d \cdot \bigl(1 - w_{\text{dir}} \cdot \text{align}\bigr), \qquad w_{\text{dir}} \in [0.0,\; 0.9]
$$

   所有候选按 `(score ASC, key ASC)` 排序后，严格受限于每层单帧上限 `tier.max_cells_per_frame` 与跨层全局耗时上限 `config.max_budget_ms`（每帧至少完成 1 个单元保证推进）。

3. **确定性细胞种子与零冲突 `FastGeo` 挂载标签**：每个单元格由世界种子与三维键 `(tier, cx, cz)` 混合生成独立种子：

$$
\text{seed}_{\text{cell}} = \bigl(\text{world\_seed} \cdot \text{0x9E3779B97F4A7C15}\bigr) \oplus (\text{tier} \ll 56) \oplus (c_x \ll 24) \oplus c_z
$$

   其用于直接挂载零 ECS 实体静态页（`engine-world::FastGeoPage`）的 `page_tag` 通过 `engine_assets::splitmix64`（即 `engine-core::splitmix64`）映射到专属 29 位命名空间：

$$
\text{page\_tag} = \text{0x2000\_0000} \;\big|\; \Bigl(\operatorname{splitmix64}\bigl((c_x \bmod 2^{32}) \oplus ((c_z \bmod 2^{32}) \ll 32) \oplus (\text{tier} \cdot \text{0x9E3779B9})\bigr) \mathbin{\&} \text{0x1FFF\_FFFF}\Bigr)
$$

   标签严格位于 `[0x2000_0000, 0x3FFF_FFFF]`，与 `.wcell` 主静态页（`page_tag = 0`）及动态 `DataLayer` 覆盖层（`0x4000_0000+`）完全正交。

---

## 4. 运行时逻辑与执行流程

### 4.1 离线程序化资产合成与烘焙流

```mermaid
flowchart LR
    FR["FoliageRecipe"] --> TreeGen["generate_high_precision_tree / generate_conifer_assembly"]
    TreeGen --> Skin["engine_assets::skin_foliage_mesh (12 骨骼风场蒙皮)"]
    TreeGen --> BarkPbr["pbr::synthesize_heightmap_pbr (256² 树皮 Albedo/Normal/ORM)"]

    GR["GeologyRecipe"] --> RockGen["generate_high_precision_rock (二十面体 + Voronoi + ridged_fbm3)"]
    RockGen --> RockPbr["pbr::synthesize_heightmap_pbr (256² 岩石 PBR + 16-bit Displacement)"]

    Skin --> Baker["baker::bake_cluster_lod_and_voxels()"]
    RockGen --> Baker
    Baker --> NDAG["engine-assets::PagedDagMetadata (.ndag v12 缓存)"]
```

### 4.2 `HiGenScheduler::tick` 每帧增量调度与 `FastGeo` 挂载流

```mermaid
sequenceDiagram
    participant Caller as "宿主 / 场景流式系统"
    participant HiGen as "HiGenScheduler"
    participant Biome as "evaluate_pcg_chunk_ex (PoissonHashGrid)"
    participant FastGeo as "FastGeoPage (engine-world 零 ECS 静态页)"

    Caller->>HiGen: "tick(camera_pos: DVec3, camera_forward, height/normal/shore/exclude 回调)"
    HiGen->>HiGen: "阶段 1: 遍历 resident，清理 dist > cleanup_radius + 0.75*S 的旧单元"
    loop "阶段 2: 遍历每个 HiGenTier"
        HiGen->>HiGen: "收集 generation_radius + 0.5*S 内未驻留单元，按 d*(1 - w_dir*align) 排序"
        loop "未达 max_cells_per_frame 且未超 max_budget_ms"
            HiGen->>Biome: "使用 cell_seed 求值多层 BiomeLayerRule 与跨层树冠排斥"
            Biome-->>HiGen: "Vec<PcgPlacement>"
            HiGen->>HiGen: "标记 resident，打包 HiGenBatch (page_tag in 0x2000_0000..0x3FFF_FFFF)"
        end
    end
    HiGen-->>Caller: "Vec<HiGenDelta> (先 Cleaned 后 Generated)"
    Caller->>FastGeo: "按 page_tag 卸载旧页 / 挂载新静态实例批 (零 ECS 实体开销)"
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：仅依赖 `engine-assets`（使用 `MeshAsset`、`TextureAsset`、`ColliderShape`、`AssemblyPartPlacement`、`MeshFlags`、`skin_foliage_mesh`、`linear_to_srgb_u8`、`splitmix64`、`PagedDagMetadata`、`compute_paged_dag_hash`、`load_or_bake_paged_dag_metadata`），以及外部数学/序列化库 `glam`、`serde`。
- **当前工作空间装配关系**：`engine-procgen` 通过 [`engine-runtime::higen`](../../crates/engine-runtime/src/higen.rs)（`HiGenRuntime` / `HiGenSurface` / `HiGenAssetSpec` / `SceneBuilder::install_higen`）以单向依赖直接接入世界流式加载管线，并在 [`scenes/kovir/src/procgen.rs`](../../scenes/kovir/src/procgen.rs) 实时生效：运行时每帧推进 `HiGenScheduler::tick`，将程序化地质体（`generate_high_precision_rock`）与模块化 Nanite Assembly 树种（`generate_conifer_assembly`）按 `0x2000_0000..=0x3FFF_FFFF` 命名空间直接挂载/卸载为零实体 `engine-world::FastGeoPage` 与 `FastGeoCollider`（同时供渲染提取与物理查询/求解消费）。

### 线程归属与并发安全

- 所有资产生成函数（`generate_high_precision_tree`、`generate_conifer_assembly`、`generate_high_precision_rock`、`evaluate_pcg_chunk_ex`）均为无全局可变状态的纯确定性函数，可在 `WorkerPool` 或 `std::thread::scope` 上安全并行调用，且同种子必得位级一致结果。
- `HiGenScheduler` 持有 `resident: HashSet<HiGenCellKey>` 状态，由单调度线程每帧独占调用 `tick()`（耗时由 `max_budget_ms` 软上限控制，默认 `1.5 ms`）。

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

- 作为 `engine-*` crate，`engine-procgen` 严禁依赖任何 `scene-*`（防止场景资产规则反向污染通用程序化内核）。
- 不引入 `engine-world`、`engine-rhi*` 或 `engine-render-core` 依赖，通过纯值输出（`MeshAsset`、`TextureAsset`、`PcgPlacement`、`HiGenDelta`）保持模块边界完全正交。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 运行 engine-procgen 全部单元测试（涵盖植物、岩体、NDAG 烘焙、PCG 规则与 HiGen 调度）
cargo test -p engine-procgen

# 检查工作空间依赖边界
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 测试用例 | 验证目标 |
| --- | --- | --- |
| [`biome.rs`](../../crates/engine-procgen/src/biome.rs) | `patterns_keep_terrain_constraints_and_world_seed` | `Grid` 与 `Scatter` 采样模式遵守排除区/地形约束、同种子确定性与异种子分化 |
| [`biome.rs`](../../crates/engine-procgen/src/biome.rs) | `cross_layer_hash_exclusion_and_steepness_density_work` | 跨层 $O(1)$ 泊松哈希排斥（灌木不侵入 8 m 乔木半径）与连续陡坡密度渐变 |
| [`biome.rs`](../../crates/engine-procgen/src/biome.rs) | `procgen_foliage_geology_baker_and_pcg_all_work` | 全链路端到端验证：3D 针叶树与 12 骨骼蒙皮、5,120 三角赤铁矿岩体与 $256^2$ 16 位置换图、`.ndag` v12 混合三角+体素烘焙、生态分布与 $\ge 5\times$ Nanite Assembly 压缩比 |
| [`higen.rs`](../../crates/engine-procgen/src/higen.rs) | `higen_prioritizes_forward_cells_respects_budget_and_cleans_up_with_hysteresis` | `max_cells_per_frame` 帧预算、相机前向 `+X` 单元 `[1,0]` 优先于后向 `[-1,0]`、150 m 迟滞区保留与 2 km 远距清理 |
