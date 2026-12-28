# `scene-afterlight` — 赛博朋克海滨都市、零展开 NaniteAssembly 车流与武术战斗场景包

- **所属层级**：Layer 5 — 场景包与宿主应用层（Flagship Urban District, Traffic/Crowd Simulation & Niagara Combat Arena Scene Crate）
- **Crate 路径**：`scenes/afterlight`
- **工作区依赖**：`engine-core`、`engine-assets`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-sim`（**CI 传递闭包强制断言零 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash` 及任何 `render-*` 着色器依赖**）。

---

## 1. 模块职责与双场景构建器

`scene-afterlight` 向宿主 `SceneRegistry<SceneClock>` 注册两套共享海滨都市资产库但定位各异的旗舰场景：

1. **`afterlight`（`scenes/afterlight/scene.json`）**：大规模高密度开放街区——64 m 世界区块流式调度、往返高架轻轨、**320 辆 Zero-Flatten `NaniteAssembly` 智能车流**、**260+ 名 UAF Motion Matching + 社会力避障行人**以及数百盏投影霓虹/街灯（全面检验 MegaLights、WorldCache、Gi12、异步物理与四线程流水线吞吐）。
2. **`afterlight-combat`（`scenes/afterlight/combat.json`）**：12 秒四幕双人武术技能对决舞台——程序化烘焙 7 段三次 Hermite 全身战斗骨骼动画，通过 `BoneSocketAttachment` 将等离子大剑绑定至右手骨骼，在 `Phase::LateTransform` 零延迟驱动双边 Catmull-Rom 刀光丝带（`BladeSlash`）、分形闪电弧与 5 套 UE6 Niagara GPU 粒子技能爆发。

---

## 2. 真实源码目录结构

```text
scenes/afterlight/
├── scene.json & combat.json # 都市主场景与武术战斗竞技场声明式清单
├── cameras/*.json           # 7 条预设漫游与基准评测镜头轨迹
└── src/
    ├── lib.rs               # register() 入口、共享 load_base_district/publish_district_cells 街区装配与高架轻轨无界反射轨迹
    ├── library.rs           # glTF 城市建筑、小道具全量 DAG_ELIGIBLE + CLUSTER_LOD（仅水体保留 TRADITIONAL_MESH）、8 套涂装 20 部件 FireflyEV NaniteAssembly 与动作库加载
    ├── sky.rs               # 20.65h 蓝调入夜至深夜霓虹的动态昼夜大气与街灯曲线控制器 (带步长脏检查免稳态冗余写)
    ├── traffic/             # 绿波信号灯、无死锁路口冲突矩阵、Treiber IDM 跟驰、悬挂姿态与斑马线双缓冲位图 (mod.rs / board.rs / sim/{mod,spawn,step}.rs / tests.rs)
    ├── dispatch/            # 行人路径规划、社会力避障与 UAF 步态/翻越行为驱动 (mod.rs, route.rs, steering.rs, review.rs, tests.rs)
    └── combat/              # 12 秒四幕双人武术动作状态机、武器插槽挂载、程序化战斗片段与 5 套战斗 Niagara 技能预设 (mod.rs / clips.rs / vfx_presets.rs)
```

---

## 3. 核心算法与数学公式

### 3.1 高架轻轨无界时间反射公式（`src/lib.rs`）
对任意单调或跳变仿真时刻 $t$，无状态闭式计算往返列车位移增量，严格保持多节车厢固定间距且绝不越界：
$$\Delta x(t) = L - \Big|\big((x_0 + L + v t) \bmod 4L\big) - 2L\Big| - x_0$$

### 3.2 Zero-Flatten 车流、Treiber IDM 跟驰与无死锁路口协议（`src/traffic.rs`）
- **20× ECS 压缩**：每辆 `FireflyEV` 由 20 个子网格组成，封装为 `NaniteAssemblyAsset` 后 320 辆移动汽车仅占用 **320 个 ECS 实体**，GPU 直接从 `AssemblyTransforms` BDA 缓冲展开微实例。
- **Treiber 智能驾驶员跟驰模型（IDM）**：
  $$s^* = s_0 + \max\!\left(0,\ v T + \frac{v\,\Delta v}{2\sqrt{a b}}\right), \qquad \dot{v} = a\!\left[1 - \left(\frac{v}{v_0}\right)^4 - \left(\frac{s^*}{s}\right)^2\right]$$
  其中 $a = 3.4\text{ m/s}^2,\ b = 4.2\text{ m/s}^2,\ s_0 = 2.8\text{ m},\ T = 1.05\text{ s}$，并由纵向加速度与转向曲率合成车身俯仰/侧倾悬挂四元数。
- **绿波带与数学无死锁交叉口**：周期 $24\text{ s}$，路口相位偏移 $\Delta\phi = 3.5(i_x + i_z)\text{ s}$；精确右行二次 Bézier 转向冲突矩阵 `paths_conflict` 允许对向直行、对角右转与对向左转并发通行，交叉流线按严格全序键 `(progress_u, Reverse(vehicle_idx))` 裁决路权，配合出口防溢流（Clear-the-Box）与 `1.2 s` 清场看门狗彻底杜绝十字路口互锁。

### 3.3 全城双层人行道碰撞基座、Helbing 社会力避障与来车闪避（`src/dispatch.rs` & `src/traffic.rs`）
`install_city_ground` 铺设全城连续沥青路面（$y = 0.0\text{ m}$，$\pm 640\text{ m}$）及覆盖内外环全部街区的 $10 \times 10$ 抬升人行道台基（$y = 0.161\text{ m}$，含 $\pm\text{GRID\_HALF}$ 外侧街沿），行人通过斑马线时由 `MoverComponent` 自动跨上 `0.161 m` 路肩台阶。并行 `NpcMover` 线程无锁读取 `TrafficBoard` 快照，叠加 $2\text{ m}$ 邻域行人平方排斥力 $1.35(1 - d/2)^2$、对迎面及前方路肩驻足等候行人的右行切向绕行偏置，以及 $10\text{ m}$ 内来车包络横向闪避冲量与斑马线加速冲刺。

---

## 4. 相关文档

- 风格化四季与 RVT/曲面细分展示场景：[scene-meadow.md](scene-meadow.md)
- 纯 CPU 场景包构建契约与区块烘焙：[engine-sim.md](engine-sim.md)
- GPU 实机总装运行时：[engine-runtime.md](engine-runtime.md)
