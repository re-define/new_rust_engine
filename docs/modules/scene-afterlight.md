# `scene-afterlight` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`scene-afterlight`（仓库路径 `scenes/afterlight/`，清单标题 **`Afterlight | Port Meridian`**）是 `NewRustEngine` 位于 **场景内容层（Scene Package Layer）** 的旗舰级赛博港湾大规模城市渲染与仿真压测场。它验证全引擎在超高几何实例密度、万级局部光源、千米级高空流式视野、3 级 HLOD 聚合与多部件角色动画混合负载下的极限吞吐与数值稳健性：

- **超大规模城市资产规模**：由 Blender 离线管线构建 17 个 GLB 原型库（**84 个唯一模型**、**4,748,726 个唯一三角形** / 约 4.75M，其中温室穹顶 `GlassOrchid` 单个模型达 1.276M 三角形），经递归装配体展开后在世界空间形成 **175,481 个网格实例（14.43 亿源三角形）**、**13,992 盏局部灯**（含点光、聚光与管状面光源）并散列至 **2,390 个 $48\text{ m} \times 48\text{ m}$ 空间分区单元**。
- **高空与街景全跨度流式覆盖**：结合 44 关键帧、100 秒完整环游轨道（从 1.17 m 贴地夜市穿行、直攀 297 m 高空俯瞰全城、再降落至锦鲤庭院），驱动 3 级 HLOD 代理聚合网格与高空动态地平线半径扩展。
- **动态轨道交通与 48 名多部件 Pico 角色**：内置解析无漂移双向穿梭列车系统（`AfterlightTransit`）、48 名 7 材质部件共享骨架的 `Pico` 快递员 NPC（单角色 136,548 三角形），以及基于仿真 Tick 绝对寻址的 `Performer` 确定性动作审查机制。
- **零反向污染的纯净场景包**：完全通过 `engine-runtime` 的 `SceneRegistry<SceneClock>` / `SceneBuilder` / `WorldSystemGraph` 公开契约注册自身，不被任何底层 `engine-*` 或 `render-*` crate 依赖。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../scenes/afterlight/Cargo.toml) | crate 清单 (`scene-afterlight`) | 依赖 `engine-runtime`、`engine-world`、`engine-assets`、`engine-mover`、`engine-physics`、`engine-uaf` 等公共契约 |
| [scene.json](../../scenes/afterlight/scene.json) | 场景清单 (`version: 1`, `builder: "afterlight"`, `npcs: 48`) | 定义 48 m 分区流式参数、高空地平线扩展、3 级 HLOD 配置、视锥前瞻覆盖及 44 关键帧 100 s 主巡游相机轨道 |
| [src/lib.rs](../../scenes/afterlight/src/lib.rs) | `register`、`build`、`District`、`Pose`、`Lamp`、`Shuttle`、`expand`、`run_transit`、`Inventory` | 解析 `assets/afterlight/district.json`，执行 Z-Up $\to$ Y-Up 变换与递归装配展开、光源物理缩放、48 m 单元格分桶及高架列车系统注册 |
| [src/library.rs](../../scenes/afterlight/src/library.rs) | `load`、`Source`、`Surface`、`Model`、`Part`、`filter_pair` | 一次性导入 17 个 GLB 库，去重注册 PBR/自发光/水体/光学多层/材质图与三图集，自动划分 `CLUSTER_LOD` vs `TRADITIONAL_MESH`，烘焙植被风动蒙皮与刚性覆盖对（Coverage Pair） |
| [src/sky.rs](../../scenes/afterlight/src/sky.rs) | `install`、`sample`、`AfterlightSky` | 配置海港蓝调夜雾与云层大气参数，注册单 VSM 方向主光动态切换系统与 5 组标准视觉审计机位 |
| [src/dispatch.rs](../../scenes/afterlight/src/dispatch.rs) | `install`、`Delivery`、`pavement` | 校验 Pico 骨架与动作库一致性，按黄金比例相位生成最多 48 名 7 部件多网格 NPC、静态人行道碰撞体及并行巡逻行为 |
| [src/dispatch/review.rs](../../scenes/afterlight/src/dispatch/review.rs) | `Review`、`Performer`、`Pace`、`Cue`、`trace` | 可选 `dispatch/review.json` 舞台审查模式：加载期预验图绑定、按 1-based 仿真步号确定性触发步速切换与动画层指令并输出逐帧 JSON 轨迹 |
| [blender/build.py](../../scenes/afterlight/blender/build.py) | 离线资产生成流水线（20+ 模块） | 组织 `garden` / `lagoon` / `festival` / `streets` / `architecture` / `astrolabe` / `conservatory` / `transit` / `motors` / `skyline` / `frontage` / `izakaya` / `signage` / `market` / `longmen` / `district` / `parcel` 生成 GLB 与 `district.json` |
| [cameras/](../../scenes/afterlight/cameras/market.json) | 7 组专项镜头 JSON | 包含 [market.json](../../scenes/afterlight/cameras/market.json)、[canopy.json](../../scenes/afterlight/cameras/canopy.json)、[courier.json](../../scenes/afterlight/cameras/courier.json)、[cross-city.json](../../scenes/afterlight/cameras/cross-city.json)、[lamp-detail.json](../../scenes/afterlight/cameras/lamp-detail.json)、[neon-floor.json](../../scenes/afterlight/cameras/neon-floor.json)、[pico-preview.json](../../scenes/afterlight/cameras/pico-preview.json) |
| [review/build.py](../../scenes/afterlight/review/build.py) | 视觉与动作审查前端工具 | 配套 HTML/JS 播放器与 `pico_preview` / `pico_record` / `pico_showcase` / `reconstruction` 对比脚本 |
| [assets/afterlight/inventory.csv](../../assets/afterlight/inventory.csv) | 资产清点表 | 84 个唯一模型的顶点数（2,958,883）、三角形数（4,748,726）与材质数精确清单 |

---

## 3. 核心算法原理与数学公式

### 3.1 Blender Z-Up 到引擎 Y-Up 递归装配体展开与光源物理缩放

Blender 导出资产采用右手 Z-Up 坐标系，引擎世界采用右手 Y-Up 坐标系。`yup` 线性映射与层级位姿复合公式（`src/lib.rs`）为：

$$
\operatorname{yup}(x, y, z) = (x,\; z,\; -y), \qquad
\mathbf{s}' = \mathbf{s}_{\text{parent}} \odot (s_x,\; s_z,\; s_y)
$$

$$
\mathbf{p}' = \mathbf{p}_{\text{parent}} + \mathbf{q}_{\text{parent}} \cdot \Bigl(\mathbf{s}_{\text{parent}} \odot \operatorname{yup}(\Delta\mathbf{p})\Bigr), \qquad
\mathbf{q}' = \operatorname{normalize}\!\Bigl(\mathbf{q}_{\text{parent}} \cdot \mathbf{R}_y(\psi)\Bigr)
$$

为防止非均匀水平缩放传递至旋转子装配体引入剪切形变（Shear），代码强制校检 $\psi = 0 \lor |s_x - s_z| < 10^{-4}$，递归展开深度上限为 $\text{depth} \le 12$。

每个展开的局部光源（`Lamp::spawn`）以父级缩放最大分量 $s = \max(s_x, s_y, s_z)$ 保持物理照度守恒——作用半径与光源半径线性缩放，发光功率按平方律缩放：

$$
R_{\text{range}} = R_0 \cdot s, \qquad r_{\text{light}} = r_0 \cdot s, \qquad I = P_0 \cdot s^2
$$

聚光灯（`LightKind::Spot`）内锥角固定为外锥角的 $0.58$ 倍：$\theta_{\text{inner}} = 0.58\,\theta_{\text{outer}}$；管状面光源（`LightKind::TubeArea`）长度按 $L = L_0 \cdot s$ 缩放。所有静态实体按单元格边长 $L_{\text{cell}} = 48\text{ m}$ 归桶至 $(c_x, c_z) = (\lfloor p_x / 48 \rfloor,\; \lfloor p_z / 48 \rfloor)$，地平线地标（`horizon == true`）写入 `shared_entities` 参与远景代理聚合，细部街景写入 `detail_entities`。

### 3.2 网格路径分流、风动植被蒙皮与 3 级 HLOD 高空地平线模型

1. **网格管线自动分流（`library.rs`）**：对每个 GLB 图元（三角形数 $T$），按如下规则判定传统光栅化与 SGGX Cluster DAG（类 Nanite）管线：

$$
\text{Mode} = \begin{cases} \text{TRADITIONAL\_MESH}, & \text{indexed} \;\lor\; T < 256 \;\lor\; (\text{emitter} \land T \le 8192 \land \text{rig} = \varnothing) \\ \text{CLUSTER\_LOD}, & \text{其他高模} \end{cases}
$$

对 `wind == true` 的植物模型，跨其全部材质图元计算统一树干/冠层包围盒 $(y_{\min}, y_{\max}, r_{\max})$ 后调用 `skin_foliage_mesh_in_bounds` 生成 12 骨层次化权重，并标记 `WIND_ANIMATED | VOXEL_FOLIAGE` 与 `MeshFlags::ALLOW_VOXEL_FALLBACK`；对 `coverage` 成对几何体（细节层 + 背衬层）离线烘焙 `bake_coverage_pair` 滤除远距莫尔条纹与亚像素闪烁。

2. **3 级 HLOD 与高空动态代理地平线（`scene.json`）**：针对街景至 297 m 高空的大跨度视角，配置 3 级层次化代理表示（`leaf_m = 128 m`、`levels = 3`、`aggregate_m = 110 m`、`hysteresis_m = 18 m`、`prewarm_m = 56 m`、`max_error_px = 0.85 px`），并在相机高度 $y$ 超过 $16\text{ m}$ 时线性抬升代理视距直至 $716\text{ m}$ 上限：

$$
R_{\text{proxy}}(y) = \min\!\Bigl(310 + 3.2 \cdot \max(y - 16,\; 0),\; 716\Bigr)\text{ m}
$$

配合基础流式环（`active = 80 m`、`prefetch = 152 m`、`ring_hysteresis = 9 m`、`lookahead = 0.53 s`、`detail_ahead = 190 m`、`proxy_ahead = 166 m`、`max_transitions_per_frame = 28`、`max_spawns_per_frame = 1200`），使 2,390 单元、175,481 实例在跨城拉升与俯冲期间无掉帧且零空洞。

### 3.3 双向穿梭高架列车解析三角波轨迹（`Shuttle::offset`）

高架轨道列车以持久实体生成并由自定义世界系统 `AfterlightTransit`（锚定于 `StreamingCommit -> PreSimulation`）驱动。为确保任意时间跳转或离线 seek 时车厢间距严密保持且永不越出轨道端点 $[-L, +L]$，列车位移采用闭合解析折返三角波：

$$
u(t) = \bigl(x_0 + L + v \cdot t\bigr) \bmod (4L), \qquad
\Delta x(t) = L - \bigl|u(t) - 2L\bigr| - x_0
$$

该公式关于时间 $t$ 全局 $C^0$ 连续、无积分累积漂移，且复杂度为 $O(1)$。

### 3.4 48 名多部件 Pico 快递员与 `Performer` 确定性步进审查

1. **黄金比例低差异分布（`dispatch.rs`）**：对第 $i \in [0, 48)$ 条人行道走廊 $(\mathbf{a}_i, \mathbf{b}_i)$，以黄金比例共轭 $\varphi^{-1} \approx 0.61803398875$ 生成均匀分散的初始相位、出生点与步速，消除人群步调同步：

$$
\phi_i = \operatorname{frac}\!\bigl(0.28 + 0.61803398875\,i\bigr), \qquad
\mathbf{p}_{\text{home}, i} = \operatorname{Lerp}\!\bigl(\mathbf{a}_i,\; \mathbf{b}_i,\; 0.10 + 0.80\,\phi_i\bigr), \qquad
v_i = 0.89 + 0.32\,\phi_i\text{ m/s}
$$

每个 Pico 角色由 7 个独立材质子网格组成（共 136,548 三角形），仅根实体持有 `MoverComponent`（胶囊半径 $0.34\text{ m}$、半高 $0.45\text{ m}$）与 `UafInstance`，其余 6 个子部件通过 `world.attach` + `AgentPart(parent)` + `SkinComponent { pose_source: parent }` 零冗余共享同一套骨骼评估结果，并统一设置 `DrawDistance(260 m, 360 m)` 渐隐距离。默认 `Delivery` 行为满足 `parallel_safe() == true`，可完全并发于 `engine-game-worker`，在距端点投影距离 $< 0.19\text{ m}$ 时原地调头并停顿 $1.4\text{ s}$。

2. **`Performer` 确定性 Tick 寻址审查（`dispatch/review.rs`）**：若存在 `assets/afterlight/dispatch/review.json`，则加载期先在克隆的 `UafInstance` 上演练所有 `Cue`（`Push` / `Transition` / `Stop`）以拦截非法动画图绑定，再启用 `GraphDrive::FollowMover` 固定步长图模拟。运行时对步速表 `pace` 与事件表 `cues` 均严格依据当前 1-based 仿真步号 $k$ 二分查询：

$$
\text{pace}(k) = \text{pace}\!\left[\max\bigl\{j \mid k_j \le k\bigr\}\right]
$$

因为不持有任何可变场景私有计时器，配合 `AgentCheckpoint` 回滚重演时可实现逐 Bit 确定性复现；每当 $k$ 精确命中 `pace` 切换点时立即清零 `actor.search_cooldown_s = 0` 以瞬间唤醒 Motion Matching 数据库检索，并在 $k \le \text{trace\_steps}$ 时向标准输出打印含位置、速度、选中数据库、采样帧、层权重与全部骨骼四元数的 `PICO {...}` JSON 诊断流。

### 3.5 天穹昼夜太阳/月亮轨迹与海港曝光曲线（`sky.rs`）

`Afterlight` 默认起始时间为 $h_0 = 20.65\text{ h}$（蓝调夜幕与夜市霓虹交汇时段），完整昼夜周期 $T_{\text{day}} = 2400\text{ s}$（视频录制最低倍周期 `video_cycle_multiplier = 42`）。给定时刻 $h \in [0, 24)$，以早晨 6 时为零相位的太阳时角 $\theta(h) = \frac{2\pi(h - 6)}{24}$，太阳与月亮方向向量定义为倾斜黄道轨：

$$
\hat{\mathbf{d}}_{\text{sun}}(h) = \operatorname{normalize}\!\Bigl(\cos\theta,\; 0.82\sin\theta,\; 0.55\sin\theta - 0.28\cos\theta\Bigr), \qquad
\hat{\mathbf{d}}_{\text{moon}}(h) = -\hat{\mathbf{d}}_{\text{sun}}(h)
$$

晨昏平滑过渡曝光补偿采用三次 Smoothstep 函数，其中 $u = \operatorname{clamp}(3\,d_{\text{sun}, y} + 0.45,\; 0,\; 1)$：

$$
\text{EV}(h) = -0.70 + 0.50\,u^2(3 - 2u) \in [-0.70,\; -0.20]\text{ EV}
$$

自定义世界系统 `AfterlightSky`（`StreamingCommit -> PreSimulation`）让太阳与月亮复用**同一盏开启 VSM 阴影的方向主光**（角半径 `0.42`），避免双方向光阴影图开销，光照强度与色温随仰角平方根连续衰减：

$$
(\mathbf{c}_{\text{key}},\; P_{\text{key}}) = \begin{cases}
\bigl([1.00,\; 0.74,\; 0.55],\; 2.70\sqrt{d_{\text{sun}, y}}\bigr), & d_{\text{sun}, y} \ge 0\;\text{（日间太阳）} \\
\bigl([0.41,\; 0.62,\; 1.00],\; 0.46\sqrt{-d_{\text{sun}, y}}\bigr), & d_{\text{sun}, y} < 0\;\text{（夜间月光）}
\end{cases}
$$

---

## 4. 运行时逻辑与执行流程

```mermaid
flowchart TD
    M["scene.json (清单校验 + 44 关键帧轨道 + 3 级 HLOD)"] --> Load["ScenePackage::load -> scene_afterlight::build"]
    Load --> ReadD["读取 assets/afterlight/district.json"]
    ReadD --> Lib["library::load (导入 17 GLB / 84 模型 / 4.75M 唯一三角)"]
    Lib --> T1["分流 CLUSTER_LOD vs TRADITIONAL_MESH & 烘焙风动/覆盖对"]
    T1 --> Transit["run_transit (生成持久列车 + 注册 AfterlightTransit 系统)"]
    Transit --> NPC["dispatch::install (48 名 7 部件 Pico NPC + 静态人行道碰撞体 + 可选 Performer)"]
    NPC --> CheckCook{"needs_source_cells? (无 static.rpack)"}
    CheckCook -- "是 (源构建)" --> Expand["expand 递归展开 175,481 实例 & 13,992 局部灯 -> 分桶 2,390 个 48m 单元"]
    Expand --> Pub["builder.publish_cells -> 静态场景目录与 3 级 HLOD 归档"]
    CheckCook -- "否 (已烘焙 static.rpack)" --> SkipExpand["直接挂载预烘焙静态块与 .wcell"]
    Pub --> Sky["sky::install (海港大气雾/云 + 单 VSM 主光 + 注册 AfterlightSky)"]
    SkipExpand --> Sky
    Sky --> Runtime["每帧 WorldSystemGraph: AfterlightTransit || AfterlightSky -> 48 Pico 并行 NpcMover & UAF"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **注册与装配契约**：仅暴露单一公共函数 `scene_afterlight::register(&mut SceneRegistry<SceneClock>)` 与统计结构体 `Inventory`（写入 `World` 资源供基准报告读取）。仅顶层应用 `apps/citadel-studio` 链接该 crate。
- **CI 依赖防线**：受 `crates/engine-runtime/tests/module_boundaries.rs` 强制保护，所有 `engine-*` 与 `render-*` 包严禁反向依赖 `scene-afterlight`。
- **世界系统并发声明**：
  - `AfterlightTransit`：`after StreamingCommit` / `before PreSimulation`，`reads ["FrameTime"]`、`writes ["TransitTransform"]`；
  - `AfterlightSky`：`after StreamingCommit` / `before PreSimulation`，`reads ["CelestialFrame"]`、`writes ["SunTransform", "LightComponent"]`；
  - 两者读写集完全不相交，被 `WorldSystemGraph` 自动划入同一并行波次并在提交阶段按声明序确定性应用。

---

## 6. 验证命令与实测基准数据

### 6.1 单元测试与资产验证命令

```powershell
# 运行 scene-afterlight 单元测试（验证 Performer 步号寻址与单调性校验）
cargo test -p scene-afterlight

# 零回读 240 帧基准压测 + 完整 Vulkan 资源与 Sync2 屏障验证
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources

# 导出 5 个内置审计机位（market / bar / rooftops / koi / garden）静帧 PNG，或运行 16 帧闪烁回归审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shots target/shots/afterlight
cargo run --release -p citadel-studio -- --scene scenes/afterlight --flicker-audit target/audit/afterlight

# 使用自定义机位轨道（如 Pico 预览机位）录制 OpenH264 MP4 审查视频
cargo run --release -p citadel-studio -- --scene scenes/afterlight --camera scenes/afterlight/cameras/pico-preview.json --record-video target/pico.mp4 --fps 60 --seconds 7
```

### 6.2 实测基准数据（RTX 5070 · 1280×720 · `--validate-resources`）

| 指标维度 | 实测数值 |
| :--- | :--- |
| **场景几何规模** | 84 模型 · 4,748,726 唯一三角 · 175,481 实例（14.43 亿源三角） |
| **灯光与分区规模** | 13,992 局部灯 · 2,390 分区单元（48 m/cell）· 3 级 HLOD · 48 名多部件 Pico NPC |
| **平均帧率 / 平均帧时** | **92.2 FPS / 10.84 ms** |
| **Vulkan Sync2 屏障折叠** | `386 -> 195`（折叠 191 次屏障，折叠率 **49.5%**） |
| **资源与屏障合法性 (`--validate-resources`)** | **`faults: 0`** |
