# engine-physics · 同步空间查询视图与异步 LWC Rapier 刚体求解器

[模块索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [物理基础](../physics-basics.md) · [动画与物理时序对齐](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-physics` 基于 **Rapier 3D 0.22** 为引擎同时提供两条职责严格隔离的物理管线：
1. **同步只读空间查询（`QueryWorld` / `QueryView`）**：运行在游戏线程，维护一份支持 60 Hz 子步运动学插值的 QBVH 空间索引，供 `engine-mover` 胶囊扫掠、障碍翻越探测与场景射线检测以零跨线程等待的方式并发只读访问。
2. **异步固定步刚体求解（`PhysicsThread` / `RapierBackend`）**：独占 `engine-physics-thread` 后台线程，在大世界坐标（LWC）下采用 128 m 块量化浮动原点求解动态刚体、运动学平台、球形关节马达（骨骼物理驱动）、触发器速度脉冲与按需 CCD，与下一帧的游戏逻辑和渲染流水线并行重叠。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与接口 | 设计职责 |
| --- | --- | --- |
| [backend.rs](../../crates/engine-physics/src/backend.rs) | `BodyKind`、`PhysicsBodySpawn`、`ContactEvent`、`StepImpulses`、`TriggerEvent`、`SweepHit`、`JointLink`、`JointDrive`、`PhysicsInputBuffer`、`PhysicsOutputBuffer`、`PhysicsSceneQuery`、`PhysicsBackend` | 定义与底层求解器解耦的帧输入/输出批次格式与统一空间查询 trait |
| [geometry.rs](../../crates/engine-physics/src/geometry.rs) | `PhysicsShape`、`next_origin`、`local_pose`、`substep_pose` | 将 `engine_assets::ColliderShape` 转换为 Rapier `SharedShape`；实现 256 m 阈值触发的 128 m 量化浮动原点重基准与子步线性/球面位姿插值 |
| [query.rs](../../crates/engine-physics/src/query.rs) | `QueryWorld`、`QueryView<'a>` | 稠密 `Vec<Proxy>` + `Qbvh<u32>` 空间树；存储每个运动学代理在当前帧 `steps - 1` 个中间子步的插值位姿，按 `at_substep(index)` 返回严格匹配求解器子步的 `Copy` 只读视图，并按 `bone_owners` 过滤角色自身骨骼碰撞 |
| [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) | `RapierBackend` | 完整实现 `PhysicsBackend`：浮动原点平移、静态/运动学/动态刚体与碰撞过滤、球形 `ImpulseJoint` 与角速度马达、步末运动学锚点投影（`project_kinematic_anchors`）、速度阈值按需 CCD（>8 m/s 开启，<5 m/s 关闭）、预求解 `Contacts` 事件收集与休眠过滤 |
| [thread.rs](../../crates/engine-physics/src/thread.rs) | `PhysicsThread` | 专用 `engine-physics-thread` 线程与 `bounded(1)` 请求/回复通道，强制最多 1 批在途并复用 `PhysicsOutputBuffer` 避免每帧重新分配 |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  subgraph GT["游戏线程 (Game Thread)"]
    RX["1. PhysicsReceive<br/>回收帧 N-1 PhysicsOutputBuffer"]
    SD["2. QueryWorld::sync_dynamics<br/>导入帧 N-1 动态刚体最终位姿"]
    SI["3. QueryWorld::sync_inputs(steps)<br/>同步静态/运动学目标并生成 1..steps 子步位姿"]
    QV["4. 借出只读 QueryView<br/>供并行 Mover 逐子步扫掠 (at_substep)"]
    SE["5. QueryWorld::sync_edits<br/>增量同步新角色胶囊与骨骼碰撞体"]
    TX["6. PhysicsThread::submit<br/>投递封印的 PhysicsInputBuffer"]
    RX --> SD --> SI --> QV --> SE --> TX
  end

  subgraph PT["后台物理线程 (engine-physics-thread)"]
    RP["RapierBackend::advance(FIXED_DT, steps)<br/>逐子步推进运动学目标 + CCD + 关节马达 + 收集 Contacts"]
    OUT["填充 PhysicsOutputBuffer<br/>含 previous_dynamic 供 display_pose(alpha) 插值"]
    RP --> OUT
  end

  TX -- "bounded(1) 异步移交" --> RP
  OUT -. "下一帧 (或单步立即) 回收" .-> RX
```

### 关键同步机制
- **子步运动学一致**：当本帧需要推进 `k` 个 60 Hz 步时，`QueryWorld::sync_inputs` 与 `RapierBackend::advance` 采用完全一致的 `substep_pose` 公式沿步号 `1..=k` 分配运动学平台移动，保证移动平台上的角色扫掠结果与求解器步进零偏差。
- **LWC 浮动原点**：当相机/模拟原点偏离当前 `physics_origin` 超过 256 m 时，`next_origin` 将原点按 128 m 网格重对齐，同步平移全部刚体局部坐标，使 Rapier 始终运行在单精度高精度区间内。
- **双姿态显示插值**：`PhysicsOutputBuffer` 同时记录步末动态位姿与倒数第二步 `previous_dynamic`，渲染写回时按 `stamp.steps.alpha` 做 `display_pose(i)` 插值，在任意显示帧率下保持平滑。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)（仅 `ColliderShape`）、[engine-core](engine-core.md) |
| 外部依赖 | `anyhow`、`crossbeam-channel`、`glam`、`rapier3d` |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)（测试期亦被 `engine-uaf` 使用） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-physics
```
重点验证 `query/tests.rs` 子步运动学扫掠与骨骼自过滤、`rapier_backend.rs` 浮动原点与关节锚点投影、以及 `thread.rs` 异步通道与缓冲复用。
