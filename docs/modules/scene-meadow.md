# `scene-meadow` — 吉卜力风格化四季流转、RVT 步道与 3D 曲面细分雪印场景包

- **所属层级**：Layer 5 — 场景包与宿主应用层（Stylized 3-Season Transition, Unified-Normal Foliage, RVT & Nanite Tessellation Showcase Scene Crate）
- **Crate 路径**：`scenes/meadow`
- **工作区依赖**：`engine-core`、`engine-assets`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-render-core`、`engine-runtime`。

---

## 1. 模块职责与艺术技术亮点

`scene-meadow`（`scenes/meadow/scene.json`）在 18 秒无缝循环中演绎**盛夏 $\to$ 金秋 $\to$ 寒冬**三季流转，集中验证引擎风格化渲染、运行时虚拟纹理（RVT）与 UE6 Nanite 曲面细分三大技术链路：

1. **解析丘陵基底 + `3.125 cm/texel` RVT + Nanite 曲面细分 3D 雪地足迹**：仅用 $64\times 64$（8,192 三角形）轻量 `DAG_ELIGIBLE` 地形基底配合覆盖 $256\text{ m}\times 256\text{ m}$、虚拟分辨率 $8192^2$ 的 `SurfaceAndHeight` `RvtWorld`。夏秋两季将磨损泥土步道以 `ColorDecal` 图章零重绘烘焙进 RVT；入冬后角色每奔跑 $0.48\text{ m}$ 向 RVT 压入椭圆凹坑与正弦隆起雪堤 `GpuRvtStamp::snow_footprint`，由 GPU `ClusterTessRast` / `TessPatchSplit` 实时细分为 ~2 px 微三角形雕刻出真实立体雪印并激发 Niagara 踏雪烟尘。
2. **外包球面法线传递叶簇与三级渐进落叶**：交叉叶簇网格从外包树冠球体解析传递光滑法线并配合九瓣扇形 SDF Alpha Cutout 纹理，营造蓬松手绘团块光影；入秋至入冬分 `30% / 35% / 35%` 三批渐进凋落直至显露覆雪枯枝。
3. **岩石 4D 无缝位移曲面细分、草丛风浪踩踏倒伏与风格化高饱和明暗交界线（`M_PP_SaturatedPenumbra`）**。

---

## 2. 真实源码目录结构

```text
scenes/meadow/
├── scene.json       # 18 秒三季循环镜头与流式/仿真配置清单
└── src/
    ├── lib.rs       # register() 入口、RvtWorld 配置、岩石位移细分材质与场景实体装配
    ├── terrain.rs   # 解析起伏草坡地形高度/法线函数与 64x64 基底网格生成
    ├── assets.rs    # 潜水钟遗迹、晾衣绳织物、球面法线传递三阶段树冠叶簇与草丛几何构建
    ├── textures.rs  # 九瓣扇形叶簇 SDF、手绘笔触风化纹理与岩石连续高度位移图程序化合成
    └── season.rs    # SeasonController 四季曲线插值、草地踩踏恢复物理与冬季 RVT 3D 雪印触发器
```

---

## 3. 核心算法与数学公式

### 3.1 树冠外包球面法线传递（`src/assets.rs`）
为消除交叉植物面片的刚硬几何折痕，每个叶簇顶点 $\mathbf{p}_i$ 的法线由树冠外包球心 $\mathbf{c}_{\text{dome}}$ 向上偏置解析导出：
$$\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max\!\big(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|,\ 0.05\big)} + (0,\ 0.22,\ 0)\right)$$

### 3.2 三季平滑权重、RVT 雪印压痕与草丛踩踏恢复（`src/season.rs`）
- **四季时间驱动权重**（$t \in [0, 18)\text{ s}$）：
  $$w_{\text{aut}} = \operatorname{smoothstep}(5.4,\ 6.8,\ t), \qquad w_{\text{win}} = \operatorname{smoothstep}(11.2,\ 12.6,\ t)$$
  同步插值 `GpuStylizedParams`（天顶/地平线色阶、7 塔花椰菜积云覆盖度与冷暖半影色偏）、`GpuWorldSurfaceParams`（`MAT_FLAG_TOP_COAT` 积雪厚度）、2% 量化步长的世界材质调色板刷新以及夏花粉 / 秋落叶 / 冬飞雪三套 Niagara 粒子系统。
- **草丛动态风浪与踩踏压弯**：在行进风波摆动四元数之上，对角色周围 $R = 1.15\text{ m}$ 轨迹点内的草丛施加向外侧倒伏旋转（最大倾角 $1.28\text{ rad} \approx 73.3^\circ$），并在 $5.0\text{ s}$ 弹性恢复窗口内平滑回弹。

---

## 4. 相关文档

- GPU Nanite 曲面细分管线（`ClusterTessRast` / `TessPatchSplit`）：[render-geometry.md](render-geometry.md)
- RVT 俯视烘焙与 `GpuRvtStamp` 终态合成：[render-material.md](render-material.md)
- 风格化积云天穹与高饱和半影后处理：[render-effects.md](render-effects.md)、[render-post.md](render-post.md)
