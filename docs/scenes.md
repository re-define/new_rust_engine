# 场景、世界与模拟

[首页](../README.md) · [模块索引](modules.md) · [渲染](rendering.md)

## 选择扩展位置

| 需求 | 修改位置 |
| --- | --- |
| 调整标题、人数、镜头或加载半径 | 对应场景目录内的 `scene.json` |
| 添加建筑、植被组合、出生点或剧情规则 | 对应场景的 `src/`，例如 [Highpass](../scenes/highpass/src/lib.rs) |
| 复用日夜和审计镜头逻辑 | [scenes/shared](../scenes/shared/src/lib.rs) |
| 改变实体生命周期、流送规则、物理步进或渲染算法 | 对应的 [引擎包](modules.md) |
| 决定应用链接哪些构建器、使用哪个窗口或如何导出文件 | [Studio](../apps/citadel-studio/src/main.rs) |

[SceneRegistry](../crates/engine-runtime/src/scene.rs) 读取清单，检查版本、相机、分区配置和已注册的 `builder`。`ScenePackage::load` 为一次加载创建一个新运行时，通过 `SceneBuilder` 交给场景构建函数，最后登记清单中的外部分区。构建失败会释放未完成的运行时。

### 复用已有场景

从 [Highpass](../scenes/highpass/scene.json) 复制清单到新目录，保留 `builder`，修改镜头和配置。若有场景相对路径资源，一起复制。运行 `--scene 新目录` 即可加载。`--list-scenes` 枚举场景根目录中包含清单的子目录。

清单使用版本 1，必填字段为 `version`、`builder`、`title`、`npcs` 和 `camera`。`streaming` 可按字段覆盖默认值。相机的 `keys` 至少有两项，`t` 从 0 到 1 严格递增。视线须有非零水平分量，`near` 为正数。镜头采样和输入规则见 [camera.rs](../crates/engine-runtime/src/camera.rs)。

[Highpass 构建器](../scenes/highpass/src/lib.rs) 接受 `--npcs` 覆盖。场景决定路线、障碍物、骨架外观和镜头。引擎提供移动模式、碰撞查询和[动画图](mover.md)。

### 添加新构建器

1. 在 `scenes/<name>/` 建立含 `Cargo.toml`、`scene.json` 和 `src/lib.rs` 的包。构建函数接收 `SceneBuilder`、资源路径及 NPC 数，返回场景状态。Studio 使用 `SceneLightRig` 作为公共状态。
2. 在 [工作区清单](../Cargo.toml) 添加成员，在 [Studio 清单](../apps/citadel-studio/Cargo.toml) 添加路径依赖。
3. 在 [catalog](../apps/citadel-studio/src/packages.rs) 调用新包的 `register`，把清单的 `builder` 对应到注册名，重新编译。新增 Rust 构建器需要编译链接。清单可在运行前独立修改。
4. 先用 `--list-scenes` 核对识别结果，再用 `--scene <name> --npcs 0 --benchmark 30` 验证世界创建与离屏渲染，最后按默认人数运行。

在场景包内定义可选组件，通过 `SceneBuilder::systems` 注册类型化系统，或用 `add_system` 注册需要独占 World 的回调。见[世界分区与 ECS](world-ecs.md) 的可编译示例与命令生效顺序。

## 按需读取分区

场景构建器可在内存中注册 `ChunkBlueprint`，也可在清单中添加 `chunks` 字段。下面是需并入清单的 JSON 片段。

```json
{
  "chunks": [
    { "coord": [12, -3], "file": "chunks/district.json" }
  ]
}
```

路径相对场景目录解析。清单使用 X、Z 两个坐标，分区文件中的 Y 固定为 0。最小的 `chunks/district.json` 如下。

```json
{
  "coord": [12, 0, -3],
  "proxy_entities": [],
  "detail_entities": []
}
```

两组数组承载 `EntitySpawnDesc`。示例是空分区。坐标不匹配在读取文件时返回错误，同一清单不能重复声明坐标。场景构建器和清单应分开管理各自的坐标，后注册的来源会替换旧来源。

## 驻留与更新

[StreamSources](../crates/engine-world/src/streaming.rs) 用分区中心到来源的水平距离判定驻留，按以下顺序选择第一个满足的状态。Highpass 在清单中覆盖为 85、136、240 米和 7 米退出缓冲，`World::set_simulation_origins` 可增加模拟中心。表中为引擎默认进入距离，已驻留区域有 28 米退出缓冲。

| 状态 | 进入条件 | 数据和模拟 |
| --- | --- | --- |
| `ActiveSim` | 到最近模拟中心不超过 320 米 | 细节实体，激活可模拟对象 |
| `LoadedDormant` | 到视点或预测位置不超过 520 米 | 细节实体，暂停该层的模拟 |
| `ProxyOnly` | 到视点或预测位置不超过 1800 米 | 代理层 |
| `Unloaded` | 其余情况 | 释放场景分层数据，保留来源 |

- `World::stream_frame` 使用异步准备和主线程提交。默认每帧目标为 24 次转换、2048 个实体、1.5 ms 提交时间。整块切换可能超过单帧目标，避免把一个分区拆成半成品。检查 `deferred_transitions` 和 `committed_entities` 判断是否积压。
- 默认预测时间为 0.2 秒，预测距离限制为一个分区。`simulation_origin` 可让离开角色的镜头继续保留角色附近的模拟。同步模式使用当前视点作为预测点，仍保留独立的模拟中心。
- `World::stream_sync` 用于显式指定来源的同步加载。`update_streaming(position)` 将视点、预测点和主模拟中心设到同一点，可用于初始化。捕获时的同步分区加载不会强制所有 GPU 虚拟页立刻驻留。
- 场景分层数据与运行时生成的实体分开管理。蓝图中的可移动对象首次跨区后转为运行时对象。它仍按自身位置切换模拟，原分区重载时会跳过对应的蓝图行。直接生成的常驻对象由场景控制。

## 物理、移动与动画

[运行时](../crates/engine-runtime/src/runtime.rs) 取回上一轮物理结果，迁移跨区对象并提交分区变化，按依赖分组运行 ECS 系统。随后统一角色和刚体的激活状态，更新移动和动画，再提交新的物理输入。场景行为可以[选择并行更新](world-ecs.md#人群更新与快照复用)。物理后端按 60 Hz 运行，单次输入时间最多计入 50 ms。显示插值、查询快照和碰撞事件有不同的用途。无物理子步且查询数据未变化时复用查询快照，避免重复消费上次接触事件。

[Mover](../crates/engine-mover/src/mover.rs) 独立维护角色根变换、速度、跳跃次数和移动模式。`SceneBuilder::add_agent` 自动将角色注册为运动学胶囊。场景行为通过 `AgentMotion` 提交意图。[姿态任务](../crates/engine-uaf/src/traits.rs) 使用工作线程本地的临时姿态和矩阵缓冲。默认调度以投影高度估计值决定更新频率。`AgentPolicy.max_pose_hz` 还能限制非关键状态的最高更新频率。

| 条件 | 姿态更新目标 |
| --- | --- |
| 选中、运动扭曲、离地、明显冲击等关键状态，或大于 48 像素 | 每帧 |
| 大于 20 且不超过 48 像素 | 30 Hz |
| 其余活动角色 | 15 Hz |

首次激活、瞬移、动画图状态切换、冲击和动作范围变化会触发刷新。该策略减少完整姿态求值的次数，单次求值仍包含骨骼层级计算。定位角色抖动时分别检查物理插值、动画更新间隔和快照里的当前与前一帧变换。
