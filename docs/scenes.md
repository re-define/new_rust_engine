# 场景包架构、双旗舰场景对比与实测基准（Scene Packages & Benchmarks）

> **覆盖层级**：[`engine-runtime`](./modules/engine-runtime.md)（`SceneRegistry` / `ScenePackage` / `SceneBuilder`）$\to$ [`scene-afterlight`](./modules/scene-afterlight.md)（Port Meridian）& [`scene-meadow`](./modules/scene-meadow.md)（Stylized Diving Bell Meadow）$\to$ [`citadel-studio`](./modules/citadel-studio.md)（顶层装配根）  
> **关联专题**：[渲染管线全景](./rendering.md) · [系统性运行时虚拟纹理（RVT）手册](./rvt.md) · [风格化渲染管线与潜水钟草甸手册](./stylized-meadow.md) · [连续 LOD（CLOD）](./clod.md) · [GPU 显存与瞬态别名](./gpu-memory.md) · [运维与诊断手册](./operations.md)

`NewRustEngine` 将场景内容完全解耦为独立的 `scene-*` 插件包：底层全部 `engine-*` 与 `render-*` crate 对任何具体场景**零感知、零依赖**，仅在顶层应用 [`apps/citadel-studio/src/packages.rs`](../apps/citadel-studio/src/packages.rs) 中向 `SceneRegistry<SceneClock>` 注册可用场景包。当前工作区内置两座定位互补的旗舰验证场景——极端城市高密度多灯压测场 **`scene-afterlight`（Port Meridian）**，以及全流程风格化四季与系统性 RVT 交互场景 **`scene-meadow`（Stylized Diving Bell Meadow）**。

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
    Build --> Lib["导入 GLB 库或程序化生成资产 -> 分流 CLUSTER_LOD vs TRADITIONAL_MESH -> 注册 RVT / VFX / 材质"]
    Lib --> Dynamic["注册持久实体 / 物理碰撞体 / UAF 角色 / 多骨架 MotionBank / 自定义 WorldSystem"]
    Dynamic --> Check{"builder.needs_source_cells() ?"}
    Check -- "是 (无预烘焙 static.rpack)" --> Expand["Z-Up -> Y-Up 递归装配展开 & 光源物理缩放 -> 128m 单元分桶"]
    Expand --> Pub["builder.publish_cells -> CellBatch 去重安装静态目录 + 3级 HLOD"]
    Check -- "否 (已烘焙 static.rpack)" --> Cooked["零展开直接挂载 static.rpack + cell_*.wcell"]
    Pub --> Ready["EngineRuntime 进入 60 Hz 固定步长仿真与全管线渲染"]
    Cooked --> Ready
```

**CI 依赖防线（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）**：强制断言全工作区所有 `engine-*` 与 `render-*` crate 的生产依赖中**绝不出现任何 `scene-*` crate**，确保引擎架构保持纯粹领域无关。

---

## 2. `scene-afterlight` vs `scene-meadow` 全维度对比

| 对比维度 | **`scene-afterlight`（Afterlight \| Port Meridian）** | **`scene-meadow`（Stylized Diving Bell Meadow）** |
| :--- | :--- | :--- |
| **仓库路径与手册** | [`scenes/afterlight/`](../scenes/afterlight/) · [模块手册](./modules/scene-afterlight.md) | [`scenes/meadow/`](../scenes/meadow/) · [模块手册](./modules/scene-meadow.md) · [风格化专题](./stylized-meadow.md) |
| **设计定位与验证重点** | 赛博港湾高密度霓虹都市：极限几何实例密度、万级局部灯 MegaLights、297 m 高空流式视野、3 级 HLOD、车流人流压测与多部件动作审查 | 吉卜力绘本风四季草甸：全程序化地标/纹理、`GpuStylizedParams` 高饱和半影与积云、三级渐进落叶、系统性 UE6 风格 RVT 与 Niagara 四季天气粒子 |
| **资产来源与规模** | Blender 离线管线 $\to$ 17 GLB 库 · **84 模型 / 4.75M 唯一三角 / 180,001 实例（15.48 亿源三角）** | 纯 Rust 加载期确定性程序化合成（除复用 UAF 探索者骨架）：倾斜潜水钟、192×192 聚焦地形、760 簇交互草地、5 张手绘风格纹理 |
| **局部光源 / 渲染模式** | **14,048 盏**（含 **7,398** 投影灯，物理 PBR + MegaLights + Gi12） | 3/4 左上斜阳（`SHADING_TOON` 软明暗 + `M_PP_SaturatedPenumbra` + 7 塔 SDF 积云） |
| **系统性 RVT 使用** | 未注册 `RvtWorld`（**0 字节显存、0 Pass 零开销对照**） | `256 m × 256 m` · `8192²`（**`3.125 cm/texel`**）：O(1) 地形缓存、零 Overdraw 土路 `ColorDecal`、草地融地、巨岩接触混合、冬季 3D `SnowFootprint` 位移 |
| **角色与交互体系** | 640 名 7 部件共享骨架 `Pico` 行人 + 车辆流 + 可选 `combat` 战斗动作与技能特效模式 | 风格化 UAF 探索者（`BoneSocketAttachment` 武器箱）：夏/秋实时压倒 760 簇草地并 5 s 回弹，冬季踩出 3D 位移雪坑与扬雪粒子 |
| **自定义世界系统** | `AfterlightTransit`（高架列车）$\parallel$ `AfterlightSky`（单 VSM 主光日夜切换） | `MeadowSeasonController`（18 s 夏 $\to$ 秋 $\to$ 冬实时演进、2% 量化材质热更与防饥饿 RVT 刷新） |
| **巡游与审计机位** | 44 关键帧 / 100 s（1.17 m 夜市 $\to$ 297 m 高空 $\to$ 锦鲤庭院）+ 5 审计机位（`market`/`bar`/`rooftops`/`koi`/`garden`） | 9 关键帧 / 18 s 环绕轨道 + 3 季节审计机位（`summer_hero`/`autumn_hero`/`winter_hero`） |

---

## 3. RTX 5070 真机基准与遥测对比（1280×720）

以下基准均在 **NVIDIA GeForce RTX 5070（1280×720、`--benchmark 60 --validate-resources` 零回读四级流水线）** 上由当前主干实测采得：

| 实测指标 | **Afterlight（Port Meridian）** | **Meadow（Stylized Meadow）** |
| :--- | :---: | :---: |
| **平均帧率 / 平均帧耗时** | **99.5 FPS / 10.05 ms** | **214.0 FPS / 4.67 ms** |
| **阶段耗时 (`GT / RT / RHI`)** | `3.63 / 8.07 / 0.68 ms` | `0.14 / 1.20 / 0.31 ms` |
| **系统性 RVT 物理缓存** | **0 体积 / +0 MiB**（零开销） | **1 体积 (`256 m` · `8192²`) / 1 Writer / 256 槽** |
| **TexturePool 显存** | **44.88 MiB** | **117.15 MiB**（含 3 层 `2176²` RVT 物理图集） |
| **资源与屏障合法性 (`faults`)** | **`0`** (`343,963 refs`) | **`0`** (`34,141 refs`) |

---

## 4. 场景运行与离线烘焙命令

```powershell
# 1. 列出工作区已注册与发现的场景包
cargo run --release -p citadel-studio -- --list-scenes

# 2. 运行双旗舰场景零回读基准与资源合法性验证
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 60 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/meadow --benchmark 60 --validate-resources

# 3. 离线导出二进制场景分块包（static.rpack + cell_*.wcell + scene.json）
cargo run --release -p citadel-studio -- --scene scenes/afterlight --cook-cells target/cooked/afterlight

# 4. 导出审计机位静帧与视觉闪烁回归审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shots target/shots/afterlight
cargo run --release -p citadel-studio -- --scene scenes/afterlight --flicker-audit target/audit/afterlight

# 5. 运行场景与 CI 依赖边界守卫测试
cargo test -p scene-afterlight --offline --locked
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 6. 运行风格化四季交互场景（交互 / 18 秒三季录屏）
cargo run --release -p citadel-studio -- --scene meadow
.\target\release\citadel-studio.exe --scene meadow --record-video captures/stylized_meadow_showcase.mp4 --fps 30 --seconds 18
```
