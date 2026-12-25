# `scene-kovir` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`scene-kovir`（仓库路径 `scenes/kovir/`，清单标题 **`Kovir | Valdrest Fjord`**）是 `NewRustEngine` 位于 **场景内容层（Scene Package Layer）** 的自然地貌与中世纪海港综合展示场景，灵感源自 *The Witcher 4* UE 5.6 技术演示。与偏重极端城市高密度多灯压测的 `scene-afterlight` 互补，`scene-kovir` 聚焦验证引擎在自然生态与异构骨骼动画上的核心渲染与仿真特性：

- **高纬度峡湾自然与聚落资产规模**：由 Blender 离线管线生成 11 个 GLB 原型库（`terrain` / `peaks` / `geology` / `forest` / `water` / `town` / `market` / `harbor` / `props` / `kelpie` / `villagers`），包含 **76 个唯一模型（188,706 个唯一三角形）**，经 8 组递归装配体展开为 **2,210 个场景实例（464 万源三角形）**、**34 盏局部火盆/炉灶光源**，分布于 **21 个 $48\text{ m} \times 48\text{ m}$ 空间分区单元**。
- **1,393 株 12 骨层次化风动与体素植被**：全场景针叶松林与灌木统一通过包围盒绑定 12 骨层次化蒙皮，共享 32 组空间去同步骨骼风场变体与双帧骨骼速度（零 WPO），并在远景无缝切换至 SGGX 体素植被回退。
- **双骨架 65 名 UAF 角色并行演进**：同一场景同时运行两种完全独立的骨架与动作库——1 名骑乘战马的 26 骨主角 **`KelpieRider`**（根据坐标自动在林间疾驰与港镇小跑间切换）以及 64 名 13 骨 **`NordicVillager` / `NordicMerchant`** 村民与商贩。
- **4 层三平面山地材质、系统性 RVT 缓存与林间马道车辙**：通过 `GpuWorldSurfaceParams` 配置三平面玄武岩峭壁、苔藓松针地表、18–36 m 高程积雪与海岸微湿反光，并接入 UE6 风格 **系统性 RVT（`KovirFjordRvt`：`512 m × 512 m` · `8192²` · `6.25 cm/texel`）**，将 48 块 `KovirTerrain` 地块（`RVT_WRITER | RVT_SAMPLE_SURFACE | RVT_SAMPLE_HEIGHT`）缓存为 O(1) 查表并在凯尔皮骑行林间马道（`doc.rides`）上以零 Overdraw `GpuRvtStamp::track_groove` 烘焙泥泞车辙与路肩（详见 [系统性 RVT 手册](../rvt.md)）。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../scenes/kovir/Cargo.toml) | crate 清单 (`scene-kovir`) | 仅依赖 `engine-runtime`、`engine-world`、`engine-assets`、`engine-mover`、`engine-physics`、`engine-uaf` 等公共接口 |
| [scene.json](../../scenes/kovir/scene.json) | 场景清单 (`version: 1`, `builder: "kovir"`, `npcs: 64`) | 定义 48 m 分区流式半径、3 级 HLOD 代理配置、高空地平线扩展与 12 关键帧 90 s 五幕巡游相机轨道 |
| [src/lib.rs](../../scenes/kovir/src/lib.rs) | `register`、`build`、`Manifest`、`Pose`、`Lamp`、`expand`、`Inventory` | 解析 `assets/kovir/kovir.json`，执行 Blender Z-Up $\to$ Y-Up 变换、递归装配展开、光源缩放与分区装桶，并注册 `KovirFjordRvt` 系统性 RVT 体积与沿 `doc.rides` 的 `TrackGroove` 林间马道车辙 |
| [src/library.rs](../../scenes/kovir/src/library.rs) | `load`、`Source`、`Surface`、`TerrainLayers`、`Model`、`Part` | 导入 11 个 GLB 库，装配 4 层三平面 `TERRAIN` 材质（含 `RVT_WRITER | RVT_SAMPLE_SURFACE | RVT_SAMPLE_HEIGHT`）、`TOP_COAT` 积雪、`WATER` 波浪与浪花、12 骨风动植被蒙皮及 `CLUSTER_LOD` / `TRADITIONAL_MESH` 分流 |
| [src/actors.rs](../../scenes/kovir/src/actors.rs) | `install`、`HorseRide`、`MarketWalker`、`static_strip`、`spawn_skinned_actor` | 生成 1 名 26 骨 `KelpieRider` + 64 名 13 骨村民/商贩、绑定双独立 `MotionBank` 并铺设马道、广场与双码头静态碰撞甲板 |
| [src/sky.rs](../../scenes/kovir/src/sky.rs) | `install`、`sample`、`KovirSky` | 写入 4 层山地/积雪/微湿 `GpuWorldSurfaceParams`、配置峡湾谷雾与云层参数、注册高纬度暖金太阳/冷月切换系统与 5 组审计机位 |
| [blender/build.py](../../scenes/kovir/blender/build.py) | Blender 5.3.1 离线生成脚本 | 调度 `surfaces` / `nature` / `architecture` / `characters` / `world` / `geometry` / `catalog` 导出全部 GLB、贴图与 `kovir.json` |
| [assets/kovir/inventory.csv](../../assets/kovir/inventory.csv) | 资产清点表 | 精确记录 76 个唯一模型的顶点数、188,706 个唯一三角形与材质统计 |

---

## 3. 核心算法原理与数学公式

### 3.1 高纬度北欧太阳/月亮轨道与色温功率方程（`sky.rs`）

`Kovir` 默认设定在午后黄金时段 $h_0 = 15.25\text{ h}$（昼夜完整周期 $T_{\text{day}} = 2400\text{ s}$，视频周期倍数为 36）。以早晨 6 时为零相位的太阳时角 $\theta(h) = \frac{2\pi(h - 6)}{24}$，太阳与月亮方向向量针对北欧高纬度倾角建模，在 $h \approx 15.4\text{ h}$ 时从西南偏南峡湾口以约 $27^\circ$ 低仰角斜射入松林山谷与港口集市：

$$
\hat{\mathbf{d}}_{\text{sun}}(h) = \operatorname{normalize}\!\Bigl(-0.72\cos\theta + 0.16,\; 0.68\sin\theta,\; 0.56 - 0.22\cos\theta\Bigr)
$$

$$
\hat{\mathbf{d}}_{\text{moon}}(h) = \operatorname{normalize}\!\Bigl(-d_{\text{sun}, x},\; \max(-d_{\text{sun}, y},\; 0.32),\; 0.52\Bigr)
$$

晨昏曝光曲线采用三次 Smoothstep 映射，令 $u = \operatorname{clamp}(2.8\,d_{\text{sun}, y} + 0.25,\; 0,\; 1)$：

$$
\text{EV}(h) = -0.35 + 0.55\,u^2(3 - 2u) \in [-0.35,\; +0.20]\text{ EV}, \qquad \text{wind\_strength} = 0.76
$$

自定义世界系统 `KovirSky`（`StreamingCommit -> PreSimulation`）以日间阈值 $h_y = d_{\text{sun}, y} \ge 0.02$ 切换单 VSM 方向主光（角半径 `0.58`），并引入非线性低仰角暖度因子 $w = \bigl(1 - \operatorname{clamp}(1.9\,h_y, 0, 1)\bigr)^{1.2}$ 模拟北欧斜阳的琥珀色移：

$$
(\mathbf{c}_{\text{key}},\; P_{\text{key}}) = \begin{cases}
\bigl([1.00,\; 0.90 - 0.16\,w,\; 0.78 - 0.28\,w],\; 6.80\sqrt{\max(h_y, 0.08)}\bigr), & h_y \ge 0.02 \\
\bigl([0.44,\; 0.64,\; 0.98],\; 0.56\sqrt{\max(d_{\text{moon}, y}, 0.10)}\bigr), & h_y < 0.02
\end{cases}
$$

### 3.2 四层三平面山地、高程积雪、峡湾水体与大气雾云参数化

`library.rs` 与 `sky.rs` 共同驱动面向自然地貌的着色参数矩阵：

| 子系统 | 关键配置结构体 / 字段 | 真实参数值与物理含义 |
| :--- | :--- | :--- |
| **4 层三平面地形 (`TERRAIN`)** | `detail_tex_{a,b,c}` + `MaterialFlags::TRIPLANAR_LAYERS` | 分别绑定 `coat`（雪层）、`strata`（分层玄武岩）、`ground`（苔藓松针腐殖土）三套贴图，主纹理为基岩 |
| **三平面采样尺度** | `triplanar_scales` | `[0.055, 0.085, 0.065, 0.048]`（每层独立世界空间 UV 缩放频率，消除陡坡拉伸） |
| **高程积雪 (`coat_altitude`)** | `[18.0, 36.0, 0.92, 1.15]` | 18 m 起积薄雪，34–36 m 以上形成致密高山雪原；色泽/粗糙度 `[0.92, 0.95, 1.0, 0.38]` |
| **峭壁玄武岩 (`strata_*`)** | `tint_strength=[0.68,0.72,0.78,0.82]`、`mask=[1.5,10.0,0.36,0.72]` | 在陡峭法线区间凸显深色科维尔分层玄武岩 |
| **谷底林地与海岸微湿** | `ground_mask=[18.0,32.0,0.62,0.86]`、`weather=[0.18,28.0,0.0,1/60]` | 低坡覆盖苔藓松针土；`0.18` 海岸微湿为港镇鹅卵石提供细微高光反射 |
| **峡湾水体 (`WATER`)** | `water_wave_params`、`water_foam_{color,strength}` | 标记 `ShadingModel::WATER` 与 `MeshFlags::WATER`，默认岸边浪花强度 `0.18` |
| **峡湾谷雾与体积云** | `fog_height_params=[0.0024,0.0046,2.2,0.052]`、`fog_extent=[72,0.024,520,0.56]`、`mist_band=[14,12,14,110]`、`cloud_layer=[920,340,0.54,1.45]` | 低空 14 m 谷雾承接斜阳丁达尔神光与集市铁匠炉暖光；54% 覆盖率高空积云随 `[7.5, -2.4]` 风矢量漂移 |

### 3.3 1,393 株 12 骨层次化风动植被与 SGGX 体素回退

对于 `source.wind == true` 的全部针叶松与林下灌木，`library.rs` 先跨模型全部图元求解统一树体包围盒 $(y_{\min}, y_{\max}, r_{\max})$，随后调用 `engine_assets::skin_foliage_mesh_in_bounds` 为每个顶点写入 12 骨层次化蒙皮权重（树干分节 + 4 根低层主枝 + 3 根高层主枝 + 树梢），同时打标 `WIND_ANIMATED | VOXEL_FOLIAGE` 与 `MeshFlags::ALLOW_VOXEL_FALLBACK`：

- 运行时每帧仅评估 $V = 32$ 组空间去同步风场变体（`FOLIAGE_WIND_VARIANTS = 32`、$32 \times 12 = 384$ 块矩阵 $= 24\text{ KiB}$ / 帧槽），由多频阵风正弦波叠加生成当前帧与上一帧双调色板；
- 1,393 株植物依据自身世界坐标哈希至对应变体切片，实现千株级多级树枝真实摇曳与**精确双帧骨骼运动向量（零 WPO）**，且在远距自动平滑退化为各向异性 SGGX 体素表达，消除 Alpha-Test 针叶闪烁。

### 3.4 双骨架 65 名 UAF 角色行为与多幕流式视野模型

1. **主角 `KelpieRider`（26 骨四足战马 + 骑手）**：绑定独立 `assets/kovir/kelpie` 动作库，胶囊参数 $r = 0.55\text{ m}$、$h/2 = 0.72\text{ m}$。`HorseRide`（`parallel_safe() == true`）沿路径点往返巡游（到达阈值 $d < 1.15\text{ m}$，两端分别停顿 $2.2\text{ s}$ / $1.8\text{ s}$），并依据进城坐标阈值 $z = -20\text{ m}$ 自适应切换步态与速度：

$$
(\text{clip},\; v) = \begin{cases}
(\text{"idle"},\; 0), & t < t_{\text{wait}} \\
(\text{"trot"},\; 3.0\text{ m/s}), & t \ge t_{\text{wait}} \land p_z > -20.0\text{ m（Valdrest 集市广场内）} \\
(\text{"gallop"},\; v_{\text{ride}}), & t \ge t_{\text{wait}} \land p_z \le -20.0\text{ m（林间松树大道）}
\end{cases}
$$

2. **64 名 Valdrest 村民与商贩（13 骨人形 IK 骨架）**：`NordicVillager` 与 `NordicMerchant` 共享 `assets/kovir/villager` 动作库（胶囊 $r = 0.34\text{ m}$、$h/2 = 0.56\text{ m}$、`DrawDistance(280 m, 380 m)`）。以黄金比例低差异序列打散出生相位与步速（折返判定投影 $< 0.24\text{ m}$，停顿 $1.8\text{ s}$）：

$$
\phi_i = \operatorname{frac}\!\bigl(0.19 + 0.61803398875\,i\bigr), \qquad
\mathbf{p}_{\text{home}, i} = \operatorname{Lerp}\!\bigl(\mathbf{a}_i,\; \mathbf{b}_i,\; 0.08 + 0.84\,\phi_i\bigr), \qquad
v_i = 1.05 + 0.38\,\phi_i\text{ m/s}
$$

3. **3 级 HLOD 与高空峡湾地平线扩展（`scene.json`）**：针对最后两幕拉升至 $40\text{ m}$ 俯瞰全峡湾与雪峰的镜头，流式参数采用 `chunk_size = 48 m`、`active = 96 m`、`prefetch = 180 m`、`proxy = 420 m`、`ring_hysteresis = 10 m` 及 3 级 HLOD（`leaf = 144 m`、`aggregate = 120 m`、`hysteresis = 18 m`、`prewarm = 64 m`、`max_error_px = 0.85`），高空代理视距扩展方程为：

$$
R_{\text{proxy}}(y) = \min\!\Bigl(420 + 4.0 \cdot \max(y - 16,\; 0),\; 820\Bigr)\text{ m}
$$

4. **五幕 12 关键帧巡游相机与 5 组标准审计机位**：总时长 $90\text{ s}$（$\text{FOV}_y = 56^\circ$、$\text{near} = 0.08\text{ m}$、默认自由飞行速度 $10\text{ m/s}$），沿松林马道 $\to$ 石桥入口 $\to$ 集市铁匠铺 $\to$ 港口木码头 $\to$ 高空雪山峡湾全景形成闭合环路，对应 `audit_shots`：`forest_ride (0.02)`、`bridge_approach (0.25)`、`market_forge (0.50)`、`harbor_pier (0.76)`、`fjord_overview (0.91, elevated)`。

---

## 4. 运行时逻辑与执行流程

```mermaid
flowchart TD
    M["scene.json (12 关键帧 90s 轨道 + 3 级 HLOD + 64 村民配额)"] --> Build["scene_kovir::build"]
    Build --> Json["解析 assets/kovir/kovir.json (11 GLB / 8 装配体 / 1 马道 / 64 步径)"]
    Json --> Lib["library::load (76 模型 / 188,706 唯一三角)"]
    Lib --> Surf["装配 4 层三平面 TERRAIN + TOP_COAT 雪层 + WATER 水体 + 12 骨风动蒙皮"]
    Surf --> Actors["actors::install"]
    Actors --> Hero["1 名 26 骨 KelpieRider + 马道静态碰撞带 (half_width=2.2m)"]
    Actors --> Crowd["64 名 13 骨 Villager/Merchant + 广场与双码头静态碰撞甲板"]
    Hero --> Cells{"needs_source_cells?"}
    Crowd --> Cells
    Cells -- "是" --> Exp["expand 展开 2,210 实例 (含 1,393 株风动植被) & 34 局部灯 -> 21 个 48m 单元"]
    Exp --> Pub["publish_cells -> 静态目录与 3 级 HLOD"]
    Cells -- "否" --> RPack["挂载预烘焙 static.rpack / .wcell"]
    Pub --> Sky["sky::install (GpuWorldSurfaceParams + 谷雾/云层 + 注册 KovirSky)"]
    RPack --> Sky
    Sky --> Loop["每帧 WorldSystemGraph: KovirSky -> 65 UAF 角色并行 NpcMover/UAF -> 32 变体 12 骨风场评估"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **最小暴露接口**：对外仅导出 `scene_kovir::register(&mut SceneRegistry<SceneClock>)` 与 `Inventory` 统计资源；不暴露任何内部模型、动作或天空状态细节。
- **单向依赖与 CI 审计**：与 `scene-afterlight` 相同，受 [crates/engine-runtime/tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) 强制约束，底层 `engine-*` 与 `render-*` 包绝对禁止引用 `scene-kovir`，唯有 `apps/citadel-studio` 在顶层注册该场景。
- **双骨架隔离契约**：通过 `SceneBuilder::set_locomotion_for_skeleton` 分别为 26 骨 `KelpieRider` 与 13 骨 `NordicVillager/NordicMerchant` 注册独立 `MotionBank`，利用 `engine-runtime` 内部的 `RigCache` 邻接批处理与 `RigConsumers` 按骨架独立裁剪骨骼，避免多骨架间相互干扰。

---

## 6. 验证命令与实测基准数据

### 6.1 基准测试与多机位视觉审计命令

```powershell
# 零回读 240 帧基准测试 + Vulkan 完整资源与 Sync2 屏障合法性校验
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources

# 导出 5 个内置审计机位（forest_ride / bridge_approach / market_forge / harbor_pier / fjord_overview）静帧 PNG 或 16 帧闪烁回归审计
cargo run --release -p citadel-studio -- --scene scenes/kovir --shots target/shots/kovir
cargo run --release -p citadel-studio -- --scene scenes/kovir --flicker-audit target/audit/kovir

# 启动交互式 GPUI Studio 漫游 Valdrest Fjord（支持实时调节积雪时段、谷雾、云覆盖与风力）
cargo run --release -p citadel-studio -- --scene scenes/kovir

# 离线录制 60 FPS OpenH264 MP4 巡游视频
cargo run --release -p citadel-studio -- --scene scenes/kovir --record-video target/kovir_tour.mp4 --fps 60 --seconds 20
```

### 6.2 实测基准数据（RTX 5070 · 1280×720 · `--benchmark 60 --validate-resources`）

| 指标维度 | 实测数值 |
| :--- | :--- |
| **场景几何规模** | 76 模型 · 188,706 唯一三角 · 2,218 实例（4.65M 源三角） |
| **灯光、动态实体与风动植被** | 34 局部灯 · 65 名 UAF 角色（1 骑手 + 64 村民/商贩）· 1,455 株 12 骨风动植被 |
| **平均帧率 / 平均帧时** | **167.7 FPS / 5.96 ms**（`GT 0.40 ms \| RT 1.62 ms \| RHI submit 0.38 ms`） |
| **系统性 RVT 物理缓存 (`RVT Physical`)** | `Volumes 1 \| Writers 48 \| Resident 256/256 \| Baked 16/f \| Dirty 96 \| Invalidations 691`（`TexturePool = 117.15 MiB`） |
| **资源与屏障合法性 (`--validate-resources`)** | **`faults: 0`**（`created: 2159, live: 0, destroyed: 2159, checked_references: 85944`） |
