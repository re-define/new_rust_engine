# 场景包架构、双旗舰场景对比与实测基准（Scene Packages & Benchmarks）

> **覆盖层级**：[`engine-runtime`](./modules/engine-runtime.md)（`SceneRegistry` / `ScenePackage` / `SceneBuilder`）$\to$ [`scene-afterlight`](./modules/scene-afterlight.md)（Port Meridian）& [`scene-kovir`](./modules/scene-kovir.md)（Valdrest Fjord）& [`scene-meadow`](./modules/scene-meadow.md)（Stylized Diving Bell Meadow）$\to$ [`citadel-studio`](./modules/citadel-studio.md)（顶层装配根）  
> **关联专题**：[渲染管线全景](./rendering.md) · [系统性运行时虚拟纹理（RVT）手册](./rvt.md) · [风格化渲染管线与潜水钟草甸手册](./stylized-meadow.md) · [连续 LOD（CLOD）](./clod.md) · [GPU 显存与瞬态别名](./gpu-memory.md) · [运维与诊断手册](./operations.md)

`NewRustEngine` 将场景内容完全解耦为独立的 `scene-*` 插件包：底层全部 `engine-*` 与 `render-*` crate 对任何具体场景**零感知、零依赖**，仅在顶层应用 [`apps/citadel-studio/src/packages.rs`](../apps/citadel-studio/src/packages.rs) 中向 `SceneRegistry<SceneClock>` 注册可用场景包。当前工作区内置三座定位互补的验证场景——极端城市高密度多灯压测场 **`scene-afterlight`（Port Meridian）**、自然生态双骨架开放峡湾展示场 **`scene-kovir`（Valdrest Fjord）**，以及全流程风格化四季与交互场景 **`scene-meadow`（Stylized Diving Bell Meadow）**。

---

## 1. 场景包契约与数据流（`ScenePackage` / `SceneBuilder`）

核心场景装载契约定义于 [`crates/engine-runtime/src/scene.rs`](../crates/engine-runtime/src/scene.rs) 与 [`crates/engine-runtime/src/scene/clock.rs`](../crates/engine-runtime/src/scene/clock.rs)：

| 契约类型 | 核心职责与不变式 |
| :--- | :--- |
| **`Manifest` (`scene.json`)** | `version: 1` 强校验场景清单（`#[serde(deny_unknown_fields)]`）：声明 `builder`、`title`、`npcs`、分区流送配置 `streaming`（含 3 级 HLOD 代理配置）、可选外部区块 `chunks`、可选预烘焙静态目录 `render_blocks`（`static.rpack`）与 `CameraPath` 巡游轨道 |
| **`SceneRegistry<S>`** | 按 `builder` 名称映射工厂函数 `fn(&mut SceneBuilder<'_>, &Path, usize) -> Result<S>` 与可选视点校正回调，支持无 GPU 检查清单与列出全部已发现场景 |
| **`ScenePackage<S>`** | 持有校验后的 `Manifest` 与目录上下文，驱动 `load()`（初始化运行时与场景）或 `cook_cells()`（离线导出二进制 `static.rpack` + `cell_*.wcell`） |
| **`SceneBuilder<'a>`** | 向场景包暴露严格受控的内容构建 API：`world()`、`assets()`、`render_config()`、`register_physics_body()`、`world_graph()`、`add_agent()`、`set_locomotion_for_skeleton()`、`needs_source_cells()` 与 `publish_cells()`；渲染线程、物理线程与工作池对场景包严格私有 |
| **`CellBatch`** | 按源单元格坐标 `(z, x, y)` 确定性去重收集静态蓝图并在构建尾统一调用 `static_scene::install_cells`；外部 `.wcell` 覆盖所有同坐标源行；若已挂载 `static.rpack`，`needs_source_cells()` 返回 `false`，场景构建器直接跳过源实例递归展开 |
| **`SceneClock` / `CelestialFrame` / `AuditShot`** | 与仿真共享 `FrameInput` 的昼夜时钟、天体光照广播资源以及用于 `--shots` / `--flicker-audit` 的标准审计机位契约 |

```mermaid
flowchart TD
    Json["scenes/<name>/scene.json (Manifest v1 校验)"] --> Reg["SceneRegistry::load (仅在 citadel-studio 注册)"]
    Reg --> Build["scene_xxx::build(&mut SceneBuilder, assets_dir, npcs)"]
    Build --> Lib["导入 GLB 库 -> 分流 CLUSTER_LOD vs TRADITIONAL_MESH -> 烘焙风动/材质/覆盖对"]
    Lib --> Dynamic["注册持久实体 / 物理碰撞体 / UAF 角色 / 多骨架 MotionBank / 自定义 WorldSystem"]
    Dynamic --> Check{"builder.needs_source_cells() ?"}
    Check -- "是 (无预烘焙 static.rpack)" --> Expand["Z-Up -> Y-Up 递归装配展开 & 光源物理缩放 -> 48m 单元分桶"]
    Expand --> Pub["builder.publish_cells -> CellBatch 去重安装静态目录 + 3级 HLOD"]
    Check -- "否 (已烘焙 static.rpack)" --> Cooked["零展开直接挂载 static.rpack + cell_*.wcell"]
    Pub --> Ready["EngineRuntime 进入 60 Hz 固定步长仿真与全管线渲染"]
    Cooked --> Ready
```

**CI 依赖防线（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）**：强制断言全工作区所有 `engine-*` 与 `render-*` crate 的生产依赖中**绝不出现任何 `scene-*` crate**，确保引擎架构保持纯粹领域无关。

---

## 2. `scene-afterlight` vs `scene-kovir` 全维度对比

| 对比维度 | **`scene-afterlight`（Afterlight \| Port Meridian）** | **`scene-kovir`（Kovir \| Valdrest Fjord）** |
| :--- | :--- | :--- |
| **仓库路径与手册** | [`scenes/afterlight/`](../scenes/afterlight/) · [模块手册](./modules/scene-afterlight.md) | [`scenes/kovir/`](../scenes/kovir/) · [模块手册](./modules/scene-kovir.md) |
| **设计定位与压测重点** | 赛博港湾高密度霓虹都市：极限几何实例密度、万级局部灯 MegaLights、297 m 高空流式视野、3 级 HLOD 与多部件角色动作审查 | 北欧峡湾中世纪海港（灵感源自 *The Witcher 4* UE 5.6 演示）：自然地貌、4 层三平面山地积雪、千株 12 骨风动松林与 SGGX 体素、双骨架异构 UAF 人群 |
| **Blender 离线资产管线** | [`scenes/afterlight/blender/build.py`](../scenes/afterlight/blender/build.py)（20+ 模块）$\to$ 17 GLB 库 + `district.json` + `inventory.csv` | [`scenes/kovir/blender/build.py`](../scenes/kovir/blender/build.py)（Blender 5.3.1）$\to$ 11 GLB 库 + `kovir.json` + `inventory.csv` |
| **唯一模型 / 唯一三角形** | **84 模型** · **4,748,726 唯一三角形**（单模型 `GlassOrchid` 1.276M） | **76 模型** · **188,706 唯一三角形** |
| **场景总实例 / 源三角形** | **175,481 实例** · **1,442,905,830（14.43 亿）源三角形** | **2,210 实例** · **4,641,602（4.64M）源三角形** |
| **局部光源规模** | **13,992 盏**（含 **7,398** 投影灯：点光/聚光/管状面光，功率按 $P_0 s^2$ 物理缩放） | **34 盏**（含 **21** 投影火盆/铁匠炉暖光） |
| **空间分区与 3 级 HLOD** | **2,390 个 $48\text{ m}$ 单元**；`active=80m`、`prefetch=152m`、`leaf=128m`、`max_error=0.85px` | **21 个 $48\text{ m}$ 单元**；`active=96m`、`prefetch=180m`、`leaf=144m`、`max_error=0.85px` |
| **高空动态代理地平线** | $R_{\text{proxy}}(y) = \min\bigl(310 + 3.2\max(y - 16, 0),\; 716\bigr)\text{ m}$ | $R_{\text{proxy}}(y) = \min\bigl(420 + 4.0\max(y - 16, 0),\; 820\bigr)\text{ m}$ |
| **风动与体素植被** | 庭院/街道风动绿化 + 成对几何体离线 `bake_coverage_pair` 滤除远距莫尔条纹 | **1,393 株 12 骨层次化风动针叶松与灌木**（32 组双帧风场变体 + SGGX 体素回退） |
| **角色与骨架体系** | **48 名** 7 材质部件共享骨架 `Pico` 快递员（136,548 三角/人）+ 可选 Tick 寻址 `Performer` 动作审查 | **双独立骨架 65 人**：1 名 26 骨骑马主角 `KelpieRider`（林间 `gallop` / 集市 `trot` 自动切步态）+ 64 名 13 骨村民/商贩 |
| **自定义世界系统** | `AfterlightTransit`（解析折返三角波高架列车）$\parallel$ `AfterlightSky`（并发波次，单 VSM 主光太阳/月光切换） | `KovirSky`（高纬度 $27^\circ$ 暖金斜阳 / 冷月单 VSM 主光切换 + 4 层山地/积雪/微湿参数） |
| **默认时段与曝光曲线** | $h_0 = 20.65\text{ h}$（海港蓝调夜幕），$\text{EV}(h) \in [-0.70, -0.20]$ | $h_0 = 15.25\text{ h}$（北欧午后黄金斜阳），$\text{EV}(h) \in [-0.35, +0.20]$ |
| **主巡游与审计机位** | 44 关键帧 / 100 s（1.17 m 夜市 $\to$ 297 m 高空 $\to$ 锦鲤庭院）+ 7 专项镜头 + 5 审计机位（`market`/`bar`/`rooftops`/`koi`/`garden`） | 12 关键帧 / 90 s 五幕环路（松林 $\to$ 石桥 $\to$ 铁匠铺 $\to$ 码头 $\to$ 40 m 峡湾雪峰）+ 5 审计机位（`forest_ride`/`bridge_approach`/`market_forge`/`harbor_pier`/`fjord_overview`） |

### 关键场景数学契约速览

1. **Blender Z-Up $\to$ 引擎 Y-Up 递归装配展开**（两场景共用）：

$$
\operatorname{yup}(x, y, z) = (x,\; z,\; -y), \qquad
\mathbf{p}' = \mathbf{p}_p + \mathbf{q}_p \cdot \bigl(\mathbf{s}_p \odot \operatorname{yup}(\Delta\mathbf{p})\bigr), \qquad
I = P_0 \cdot s^2
$$

强制校验旋转子装配不存在水平非均匀剪切（$\psi = 0 \lor |s_x - s_z| < 10^{-4}$），递归深度 $\le 12$。
2. **高架列车零漂移解析三角波**（`scene-afterlight`）：

$$
u(t) = (x_0 + L + v \cdot t) \bmod (4L), \qquad
\Delta x(t) = L - |u(t) - 2L| - x_0
$$

3. **黄金比例低差异人群相位分布**：以 $\varphi^{-1} \approx 0.61803398875$ 打散所有 NPC 初始位置与步速（Afterlight $v_i \in [0.89, 1.21]\text{ m/s}$，Kovir $v_i \in [1.05, 1.43]\text{ m/s}$），彻底消除人群同步踏步。

### 2.1 新增风格化全流程场景：`scene-meadow`（Stylized Diving Bell Meadow）

- **仓库路径与手册**：[`scenes/meadow/`](../scenes/meadow/) · [模块手册](./modules/scene-meadow.md) · [**全技术专题手册**](./stylized-meadow.md) · [**系统性 RVT 手册**](./rvt.md)
- **定位与验证特性**：全程序化吉卜力绘本风倾斜潜水钟草甸；驱动通用引擎扩展 `GpuStylizedParams`、`SHADING_TOON` 软明暗 BRDF、后处理高饱和半影 `M_PP_SaturatedPenumbra`、7 塔 SDF + `CA_Ramp` 积云天空、统一球顶法线与三级渐进落叶、760 簇交互草地实时压倒，以及系统性 UE6 风格 **RVT（`256 m × 256 m` · `8192²` · `3.125 cm/texel`）** 统一支撑 O(1) 地形缓存、零 Overdraw 土路贴花、草地 RVT 融地、巨岩高度接触混合与冬季 3D 雪地足迹 GPU 顶点位移，配合 4 套 UE6 Niagara GPU 天气粒子。
- **RTX 5070 实测（1280×720）**：`--benchmark 60 --validate-resources` 达 **214.0 FPS（4.67 ms/frame）**，`RVT Physical` 256/256 物理池与 LRU 淘汰正常运行，`--validate-resources` **`faults: 0`**；18 s 三季完整实录平均 `GT 0.26 ms / RT 1.10 ms / RHI 4.17 ms`、`Avg dLuma = 0.167/255`。

---

## 3. RTX 5070 真机基准与遥测对比（1280×720）

以下基准均在 **NVIDIA GeForce RTX 5070（1280×720、`--benchmark 240 --validate-resources` 零回读四级流水线）** 上由当前重构分支实测采得：

| 实测指标 | **Afterlight（Port Meridian）** | **Kovir（Valdrest Fjord）** | **Meadow（Stylized Meadow）** |
| :--- | :---: | :---: | :---: |
| **平均帧率 / 平均帧耗时** | **99.5 FPS / 10.05 ms** | **167.7 FPS / 5.96 ms** | **214.0 FPS / 4.67 ms** |
| **系统性 RVT 物理缓存** | **0 体积 / +0 MiB**（零开销） | **1 体积 (`512 m` · `8192²`) / 48 Writers / 256 槽** | **1 体积 (`256 m` · `8192²`) / 1 Writer / 256 槽** |
| **TexturePool 显存** | **44.88 MiB** | **117.15 MiB**（含 3 层 `2176²` RVT 物理图集） | **117.15 MiB**（含 3 层 `2176²` RVT 物理图集） |
| **资源与屏障合法性 (`faults`)** | **`0`** (`343,963 refs`) | **`0`** (`85,944 refs`) | **`0`** (`34,141 refs`) |

---

## 4. 场景运行与离线烘焙命令

```powershell
# 1. 列出工作区已注册与发现的场景包
cargo run --release -p citadel-studio -- --list-scenes

# 2. 运行双旗舰场景 240 帧零回读基准与资源合法性验证
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources

# 3. 离线导出二进制场景分块包（static.rpack + cell_*.wcell + scene.json）
cargo run --release -p citadel-studio -- --scene scenes/afterlight --cook-cells target/cooked/afterlight

# 4. 导出双场景标准 5 机位静帧与 16 帧视觉闪烁回归审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shots target/shots/afterlight
cargo run --release -p citadel-studio -- --scene scenes/kovir --flicker-audit target/audit/kovir

# 5. 运行 scene-afterlight 单元测试与 CI 依赖边界守卫
cargo test -p scene-afterlight --offline --locked
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 6. 运行风格化四季交互场景（交互 / 资源校验 / 18 秒三季录屏）
cargo run --release -p citadel-studio -- --scene meadow
cargo run --release -p citadel-studio -- --scene meadow --validate-resources
cargo run --release -p citadel-studio -- --scene meadow --record-video captures/stylized_meadow_showcase.mp4 --fps 30 --seconds 18
```
