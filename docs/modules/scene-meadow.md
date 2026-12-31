# `scene-meadow` — 草甸季节变化、地形与足迹

- **所属层级**　Layer 5
- **Crate 路径**　`scenes/meadow`
- **实现入口**　[lib.rs](../../scenes/meadow/src/lib.rs) · [terrain.rs](../../scenes/meadow/src/terrain.rs) · [higen.rs](../../scenes/meadow/src/higen.rs) · [materials.rs](../../scenes/meadow/src/materials.rs)

## 职责与边界

草甸包负责地形、季节参数、植被分布和场景交互。通用散布算法、虚拟纹理、细分与 GPU 调度由引擎处理。

- **工作区依赖**　仅 `engine-sim` 与 `engine-render-api`（通过 `engine_sim::authoring` 访问构建类型，渲染参数与 RVT 印记来自 `engine_render_api`；依赖边界见 [契约与接口](../contracts-and-interfaces.md)）。

## 数据流与生命周期

载入时建立地形与共享材质，运行时按游戏时间改变季节并随视野更新生成区域。路径与足迹影响材质及几何表现。区域清退时移除旧的生成内容，重访应可重建。

### 场景构建与季节控制

`scene-meadow`（`scenes/meadow/scene.json`）在 18 秒循环中演绎**盛夏 $\to$ 金秋 $\to$ 寒冬**三季流转，集中驱动风格化渲染、运行时虚拟纹理（RVT）与 Nanite 曲面细分三条管线：

1. **起伏丘陵、RVT 与 3D 立体雪印**　$64\times 64$ 地形基底含 8,192 个三角形；`SurfaceAndHeight` RVT 卷覆盖 $256\text{ m}\times 256\text{ m}$、虚拟分辨率 $8192^2$（每纹素 3.125 cm）。泥土步道作为 `ColorDecal` 静态印记烘焙至干地底层；入冬后角色每奔跑 $0.48\text{ m}$ 写入 `GpuRvtStamp::snow_footprint`，由 `ClusterTessRast` 与 `TessPatchSplit` 细分为约 2 px 微三角形形成凹坑与隆起雪堤，Niagara 同步发射踏雪烟尘。
2. **球面法线传递叶簇与三级渐进落叶**　交叉叶簇从树冠外包球体解析传递光滑法线，配合九瓣 SDF 纹理裁剪轮廓。各树冠按局部序号每十簇分配 3 簇内层、3 簇中层、4 簇外层，入秋后由外至内依次凋落。
3. **风格化材质与零实体散布最佳实践**
   - 岩石采用 4D 无缝位移曲面细分，后处理叠加高饱和明暗交界线（`M_PP_SaturatedPenumbra`）；
   - 641 株草丛压缩至单个 `FastGeoPage` 并挂载至 Data Layer `MEADOW_GRASS_LAYER = DataLayerId(1)`（`"MeadowGrass"`），CPU 零逐帧草丛变换更新；
   - 潜水钟本体、告示牌、栅栏与灌木枝干等静止地标以无 `MOVABLE` 标记的 `spawn_prop(..., false)` 挂载；远景丘陵碎石微散布由 `engine-procgen` + `HiGenRuntime` 按相机增量挂载零实体 `FastGeoPage`；
   - `MeshAcc::finish` 为程序化网格请求 `MeshCpuRetention::ReleaseAfterGpuUpload`（仅带匹配磁盘归档且完成上传/光追构建的静态非体素 DAG 网格回收 CPU 几何，风动蒙皮与 RVT 基底保留 CPU 数据）；季节道具统一使用 `World::set_visible` 切换可见性。

### 计算方法与适用条件

#### 程序化几何与叶簇纹理

[潜水钟外壳](../../scenes/meadow/src/assets/diving_bell.rs)的各层共用 41 个经线采样。UV 接缝两端分别求值，保留原始位置、法线、三角形顺序和贴图坐标。[叶簇纹理](../../scenes/meadow/src/textures.rs)在遍历像素前一次求出九瓣各自的旋转正弦和余弦。椭圆半径仍按原式相除，距离相同则先声明的花瓣决定着色，避免改变纹理指纹。

为消除交叉植物面片的几何折痕，叶簇顶点 $\mathbf{p}_i$ 的法线由树冠外包球心 $\mathbf{c}_{\text{dome}}$ 向上偏置解析导出：
$$\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max\!\big(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|,\ 0.05\big)} + (0,\ 0.22,\ 0)\right)$$

#### 三季时间线、无重烘调色/积雪与 GPU 草地交互（`src/season/mod.rs`）

- **三季平滑权重**（$t \in [0, 18)\text{ s}$）：
  $$w_{\text{aut}} = \operatorname{smoothstep}(5.4,\ 6.8,\ t), \qquad w_{\text{win}} = \operatorname{smoothstep}(11.2,\ 12.6,\ t)$$
  `GpuStylizedParams` 驱动天空、云层与半影；物理大气仅在装配时初始化一次（夜间地平线辉光强度为 0），避免逐帧变更大气版本号导致显示与间接光历史重置。夏花粉、秋落叶、冬飞雪分别由 Niagara 发射器生成；原生 TAA 在同抖动位置对齐照明与材质，明暗交界着色纳入时域积累。
- **夏秋线性调色与入冬覆雪**　[调色器](../../scenes/meadow/src/season/palette.rs)以夏季主色、副色与步道色构成列矩阵 $S$，秋季主色、副色与同一步道色构成列矩阵 $A$，装配时将 $A S^{-1}$ 三行写入 `GpuWorldSurfaceParams`。满遮罩下地色平滑映射至秋色，步道色保持不变，草叶同步继承。积雪覆盖率 `coat_altitude.z` 为 $w_{\text{win}}^2$，五枚固定步道贴花在积雪下淡出，回到盛夏时两项权重归零。
- **变更通知与提取**　仅在 `palette_weight` 或积雪覆盖率变化时借用可写地表资源，一帧合并发布一次变更。仅调色权重变化时重写树冠与灌木的 `TintComponent`，中性基色 $255/300$ 让每个 8 位色阶代表 $1/300$ 线性亮度。稳定帧仍由 [EnvironmentConfigExtractor](../../crates/engine-sim/src/extractor.rs) 读取现值填充渲染配置。
- **零重烘分页预算**　Meadow RVT 含 $16^2 = 256$ 物理页（常规每帧烘焙上限 16 页，脏页积压时 32 页）。通过每帧 `GpuWorldSurfaceParams` 统一驱动地表/草叶/岩石接触带调色与积雪，无需重烘页池或重置时域历史。脚印、踩踏与印记清理仍按世界空间脏区增量刷新。
- **GPU 草丛风浪**　草丛经 `engine_sim::authoring::skin_foliage_mesh` 绑定 12 骨植物骨架，`FastGeoInstance` 携带 `EntityTags::WIND_ANIMATED`，由共享 32 变体风场调色板在 GPU 蒙皮摆动（零 WPO、精确运动矢量）。
- **GPU RVT 踩踏倒伏**　夏秋两季角色每移动 $0.32\text{ m}$ 写入 `GpuRvtStamp::grass_trample`（复用 `HeightSculpt`，`disp_delta = 0`，仅降低 `HeightDisp.z` cavity AO，强度 $0.62$、半径 $0.95\text{ m}$）。草材质启用 `RVT_SAMPLE_HEIGHT | VERTEX_PALETTE` 且非 `RVT_WRITER`，顶点阶段 `rvtSampleFoliageTrample` 读取踩踏量 $\tau = \operatorname{saturate}(1.45(1 - \text{ao}))$ 与 AO 四邻差分梯度方向 $\hat{\mathbf{g}}$，按叶片高度 $v = \text{uv}.y$ 令 $b = \tau v$：
  $$y' = y\,(1 - 0.72\,b), \qquad \mathbf{p}' = \mathbf{p} + 0.28\,b\,\mathbf{M}^{-1}(\hat g_x, 0, \hat g_z)$$
  `shaders/geometry/cluster_mesh.slang`、`shaders/geometry/cluster_soft_rast.slang`、`shaders/geometry/geometry_vis.slang` 与 `shaders/material/material_resolve.slang` 共用同一公式（`applyClusterRvtFoliageTrample` / `rvtSampleFoliageTrample`，前后帧同偏移），全场景所有道具、角色与 641 株草丛统一运行在 Cluster DAG 下保持可见性与材质重建一致。夏秋踩踏与冬季雪印切换时清空动态图章。
- **冬季草地切换**　$w_{\text{win}} > 0.65$ 时 `MEADOW_GRASS_LAYER` 切至 `DataLayerState::Loaded`，从世界摘下该页并保留图层内容。回到 `Activated` 时重新挂载同一页。

#### 季节系统更新契约

- `MeadowClock` 经 `OnceLock<f64>` 让跑者与季节控制器共享同一起点；`SeasonControllerDesc` 保存静态场景绑定，控制器独立维护轨迹、印记模式与五组渐显权重。
- 三组树叶、野花与冬季道具（灌木与首末两组落叶共享权重）比例稳定时跳过整组 ECS 遍历，跨越 `0.02` 阈值才切换可见性，渐显终点恢复完整基础缩放；随风摆动衣物独立更新。
- 跑者通过 `World::spatial_sample` 单次取得高精度位置与朝向；天气系统仅在存在飘落或脚步事件时借用可变特效资源。角色骨架须包含 `spine` 挂点（缺失时加载报错），晾衣绳几何与衣物锚点共用 `clothesline_point`，地标与散布系统共享排除区坐标。

## 修改与扩展

增加季节状态时同时定义过渡时刻、调色、材质和位移响应。修改植被分布要保留种子和相邻区块的一致性。调整足迹时核对世界坐标到纹理坐标的映射。

### 源码导览

```text
scenes/meadow/
├── scene.json       # 18 秒三季循环镜头与流送/仿真配置清单
└── src/
    ├── lib.rs       # 注册入口、环境与物理地面、RvtWorld、地形及季节系统安装
    ├── landmarks.rs # 潜水钟与树冠、晾衣绳、标牌、篱笆、岩石、灌木和冬季道具装配
    ├── materials.rs # 全部程序化贴图注册与 18 套风格化/RVT/细分材质构建 (MeadowMaterials)
    ├── higen.rs     # 零实体 FastGeoPage 草地 Data Layer、野花散布与远景丘陵 PCG HiGenRuntime 装配
    ├── runner.rs    # 探险者骨骼、背负式枪箱 BoneSocketAttachment 与 Mover/UAF 接线
    ├── terrain.rs   # 解析起伏草坡地形高度/法线函数与 64x64 基底网格生成
    ├── assets/      # 潜水钟遗迹、球面法线传递三阶段树冠叶簇与叙事道具网格生成 (mod.rs, diving_bell.rs, foliage.rs, props.rs)
    ├── textures.rs  # 九瓣扇形叶簇 SDF、手绘笔触风化纹理与岩石连续高度位移图合成
    └── season/      # SeasonController 三季曲线与 Data Layer 切换
        ├── mod.rs         # 气候权重、渐显、运动与天气事件
        ├── palette.rs     # 干地调色矩阵与树冠、灌木实例染色
        ├── weather_vfx.rs # 三季 Niagara 预设
        └── trail.rs       # 步态追踪与 RVT 步道
```

## 验证与排障

在仓库根目录运行 `cargo test --locked -p scene-meadow`。换季改动另跑 `cargo test --release --locked -p engine-gpu-tests --test gpu_suite meadow_ground_follows_seasons_and_returns_to_summer -- --ignored --test-threads=1 --nocapture`。该[真机回归](engine-gpu-tests.md)按游戏秒跨越完整季节周期。画质门禁中的三个作者机位仅按相机进度切换。

CPU 回归检查潜水钟底层接缝两端的顶点与绕序、逐像素比较叶簇纹理，还会沿盛夏、秋色、积雪和回环调用实际的环境提取器。若稳定帧仍产生地表变更，先查可变借用，再比对世界变更序号与提取后的权重。

同一路径跨季节往返检查边界、色彩和雪印位置。用 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu` 验证远景切换和资产预览窗口，保留路线及季节时间。

### 关联文档

- 纯 CPU 场景构建契约：[engine-sim.md](engine-sim.md)
- 零 Vulkan 渲染配置与 RVT API：[engine-render-api.md](engine-render-api.md)
- GPU 曲面细分与 RVT 烘焙管线：[render-geometry.md](render-geometry.md)、[render-material.md](render-material.md)
- 风格化天穹与高饱和半影后处理：[render-effects.md](render-effects.md)、[render-post.md](render-post.md)
