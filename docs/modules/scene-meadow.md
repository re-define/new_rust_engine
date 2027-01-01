# `scene-meadow` — 草甸季节变化、地形与白昼森林

- **Crate 路径**　[`scenes/meadow`](../../scenes/meadow/Cargo.toml)
- **实现入口**　[lib.rs](../../scenes/meadow/src/lib.rs) · [terrain.rs](../../scenes/meadow/src/terrain.rs) · [higen.rs](../../scenes/meadow/src/higen.rs) · [materials.rs](../../scenes/meadow/src/materials.rs)

## 职责与边界

同一注册入口提供 `meadow` 和 `forest`。场景包负责地形、季节参数、植被分布和场景交互。通用散布算法、虚拟纹理、细分与 GPU 调度由引擎处理。

构建类型从 `engine_sim::authoring` 导入，渲染参数与 RVT 印记通过 `engine_render_api` 交给渲染端。

## 数据流与生命周期

载入时建立地形与共享材质，运行时按游戏时间改变季节并随视野更新生成区域。路径与足迹影响材质及几何表现。区域清退时移除旧的生成内容，重访应可重建。

### 白昼森林

[场景清单](../../scenes/forest/scene.json)定义 54 秒巡游和分区范围。[构建器](../../scenes/meadow/src/forest/mod.rs)固定白天光照，在边长 2.56 公里的林区布置 20 × 20 个区块。每块边长 128 米，从抖动网格中排除步道和两片空地后选取 750 个树根。全图共 300,000 棵树，开场只激活附近区块。

[云杉、冷杉、白桦和橡树](../../scenes/meadow/src/forest/trees.rs)的树干和树冠共享落点、旋转和缩放。[连续截面](../../scenes/meadow/src/forest/botany.rs)沿树根、树干和分叉展开。[枝梢生成器](../../scenes/meadow/src/forest/shoot.rs)生成独立针叶、叶柄和沿中脉折起的阔叶。树冠的三角形和体素来自同一份网格，沿途不切换树木资产。草、蕨、灌木和花穗也使用完整几何。只有光追查询使用从同一批枝叶投影得到的简化几何。区块沿用原资产标识，已有包无需重导。

森林把主视图每遍和虚拟阴影贴图每个视域的硬件体素任务容量从 524,288 提到 2,097,152。树冠沿树轴附近保持原始细节，远处按分辨率和视场角平滑调整投影误差。用 `--scene forest --debug-view voxels` 查看巡游，洋红和橙色分别表示硬件和软件绘制的体素。

同一棵树的两份网格用相同的高度和半径绑定 12 根骨骼。两份 FastGeo 实例都带 `WIND_ANIMATED`，提取时按根部世界坐标选择同一风相位。最低 6% 保持锚定，树干上部、粗枝和树冠随风运动。[光追](engine-render-core.md#数据流与生命周期)和[虚拟阴影图](render-shadow.md#数据流与生命周期)都让驻留高树按同一骨骼投影。相机后退经过 14 到 22 米的地被衰减区时，树干和树冠保持完整风幅。树木与地形一起进入每块的 FastGeo 主页面。

[地被](../../scenes/meadow/src/forest/undergrowth.rs)由 HiGen 随视点生成和回收。草、蕨类、灌木和花穗也绑定风骨骼，石块保持静止。地被与树根共用[地形三角形](../../scenes/meadow/src/forest/terrain.rs)的高度。实例统计还包括地形、草、蕨类、灌木、野花和苔石。

显式区块通过 `SceneBuilder::needs_source_cell` 跳过同坐标的种植，仍注册网格和材质。调整种植种子、地形、树种布局或实例标签后应重新烘焙。旧区块中的树干缺少风标记，需从源码场景执行 `--scene forest --cook-cells <新目录>`，仅更新网格无法替换原有区块标签。巡游和自由飞行使用观察相机，林地未配置角色碰撞。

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
  [RVT 位移](../../shaders/core/rvt.slang)的 `applyClusterRvtFoliageTrampleCtx` 与 `applyClusterRvtFoliageTrampleUnchecked` 分别复用预计算上下文或直接采样。修改踩踏时要对照软硬光栅、材质重建和运动矢量，确保前后帧使用相同位移约定。切换踩踏和雪印时清空动态图章。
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
    ├── forest/      # 白昼森林的地形、混交林、树冠纹理、林下植被和流送回归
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

[森林回归](../../scenes/meadow/src/forest/tests.rs)逐块检查树根唯一性、落地高度、树干与树冠的姿态和风标记、根部锚定、权重和卸载重访。用 `cargo run --release --locked -p citadel-studio -- --scene forest --shots target/tmp/forest-shots --at 0 --at 0.41 --at 0.91 --validate-resources` 核对小径、山脊树海和林下阴影。用 `--scene forest --flicker-audit <目录> --validate-resources` 对照林下、空地与树顶，比较冻结时钟、持续抖动和正常风动画下的亮度反转。远景出现空洞时，先比对相机位置、激活半径和烘焙清单中的区块坐标。

CPU 回归检查潜水钟底层接缝两端的顶点与绕序、逐像素比较叶簇纹理，还会沿盛夏、秋色、积雪和回环调用实际的环境提取器。若稳定帧仍产生地表变更，先查可变借用，再比对世界变更序号与提取后的权重。

同一路径跨季节往返检查边界、色彩和雪印位置。用 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu` 验证远景切换和资产预览窗口，保留路线及季节时间。

参阅 [engine-sim](engine-sim.md) · [engine-render-api](engine-render-api.md) · [render-geometry](render-geometry.md) · [render-material](render-material.md) · [render-effects](render-effects.md) · [render-post](render-post.md)。
