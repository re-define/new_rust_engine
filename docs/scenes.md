# 场景、世界与模拟

[首页](../README.md) · [模块索引](modules.md) · [渲染](rendering.md)

## 直接测试角色和流式加载

`--scene traversal` 加载 [Switchyard](traversal.md)。[清单](../scenes/traversal/scene.json) 规定 12 m 分区，受控角色驱动模拟中心。`course.rs` 创建设施和碰撞，`pilot.rs` 生成手动或演示输入，`view.rs` 在 `LateTransform` 更新跟拍镜头。场景无需自己写动作轨迹。`R` 手动重置，`T` 恢复演示，长按 W 迎向障碍即可触发探测。

## 选择扩展位置

| 需求 | 修改位置 |
| --- | --- |
| 调整标题、人数、镜头或加载半径 | 对应场景目录内的 `scene.json` |
| 添加建筑、植被组合、出生点或剧情规则 | 对应场景的 `src/`，例如 [Highpass](../scenes/highpass/src/lib.rs) |
| 复用日夜、树木与静态页编排、角色装配和审计镜头逻辑 | [scenes/shared](../scenes/shared/src/lib.rs) |
| 改变实体生命周期、流送规则、物理步进或渲染算法 | 对应的 [引擎包](modules.md) |
| 决定应用链接哪些构建器、使用哪个窗口或如何导出文件 | [Studio](../apps/citadel-studio/src/main.rs) |

[SceneRegistry](../crates/engine-runtime/src/scene.rs) 读取清单，检查版本、相机、分区配置和已注册的 `builder`。`ScenePackage::load` 为一次加载创建一个新运行时，通过 `SceneBuilder` 交给场景构建函数，最后登记清单中的外部分区。构建失败会释放未完成的运行时。

### 复用已有场景

从 [Highpass](../scenes/highpass/scene.json) 复制清单到新目录，保留 `builder`，修改镜头和配置。若有场景相对路径资源，一起复制。运行 `--scene 新目录` 即可加载。`--list-scenes` 枚举场景根目录中包含清单的子目录。

清单使用版本 1，必填字段为 `version`、`builder`、`title`、`npcs` 和 `camera`。`streaming` 可按字段覆盖默认值。相机的 `keys` 至少有两项，`t` 从 0 到 1 严格递增。视线须有非零水平分量，`near` 为正数。镜头采样和输入规则见 [camera.rs](../crates/engine-runtime/src/camera.rs)。

[Highpass 构建器](../scenes/highpass/src/lib.rs) 接受 `--npcs` 覆盖。场景决定路线、障碍物、骨架外观和镜头。引擎提供移动模式、碰撞查询和[动画图](mover.md)。

### 从一份新清单追踪角色

先在仓库根目录构建 Release。下例只在 `target` 下建立一个新目录，沿用 Highpass 构建器，把默认人数改成 1。用 UTF-8 无 BOM 写入 JSON，保留嵌套镜头数组。

```powershell
$sample = Join-Path 'target' ('my-pass-' + [guid]::NewGuid().ToString('N'))
New-Item -ItemType Directory -Path $sample | Out-Null
$manifest = Get-Content 'scenes/highpass/scene.json' -Raw -Encoding UTF8 | ConvertFrom-Json
$manifest.title = 'One Courier'
$manifest.npcs = 1
$path = Join-Path $sample 'scene.json'
[IO.File]::WriteAllText($path, ($manifest | ConvertTo-Json -Depth 32), [Text.UTF8Encoding]::new($false))
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene $sample --benchmark 60
& $studio --scene $sample --system-graphs "$sample/graph" --graph-frame 12
$graph = Get-Content "$sample/graph/world.json" -Raw -Encoding UTF8 | ConvertFrom-Json
$graph.metadata | Select-Object scene,npcs,frame_index
$graph.nodes | Where-Object { $_.name -match 'Mover|Animation|Beacon' } |
    Sort-Object level | Format-Table name,level,batch
```

本机输出的标题为 `One Courier`，人数为 1，帧号为 12。`BeaconPhase` 在 `BeaconLight` 和 `BeaconTint` 之前，`NpcMover`、`Animation`、`EvaluateAnimation` 依次推进。比较时检查依赖顺序，增加系统后具体层号可以改变。打开 `$sample/graph/systems.html` 可继续从姿态追到渲染和队列。

给命令额外传 `--npcs 0` 可覆盖新清单人数。相机和吊灯仍然运行，角色相关工作减少。若要改变路线或控制器，接着读 [Highpass 的交通逻辑](../scenes/highpass/src/traffic.rs)和[共享角色装配](modules/scene-shared.md)。

### 添加新构建器

1. 在 `scenes/<name>/` 建立含 `Cargo.toml`、`scene.json` 和 `src/lib.rs` 的包。构建函数接收 `SceneBuilder`、资源路径及 NPC 数，返回场景状态。Studio 使用 `SceneClock` 作为公共状态。
2. 在 [工作区清单](../Cargo.toml) 添加成员，在 [Studio 清单](../apps/citadel-studio/Cargo.toml) 添加路径依赖。
3. 在 [catalog](../apps/citadel-studio/src/packages.rs) 调用新包的 `register`，把清单的 `builder` 对应到注册名，重新编译。新增 Rust 构建器需要编译链接。清单可在运行前独立修改。
4. 先用 `--list-scenes` 核对识别结果，再用 `--scene <name> --npcs 0 --benchmark 30` 验证世界创建与离屏渲染，最后按默认人数运行。

在场景包内定义可选组件。`SceneBuilder::systems` 提供类型化组件和资源任务，`SceneBuilder::world_graph` 提供命名系统、逻辑读写及前后置依赖。节点和字段的生命周期见[两张系统图](system-graphs.md)与[世界分区与 ECS](world-ecs.md)。

Highpass 在 [SceneClock](../scenes/shared/src/lib.rs) 中计算当前天体状态，发布 `CelestialFrame` 供相机和系统读取。`Daylight` 更新灯光，`PendulumCables` 更新悬索。旋转、信标相位、信标灯和材质色调在对应组件列上更新。设备和队列都由渲染端管理。

## 按需读取分区

建议在场景构建器内一次调用 `SceneBuilder::publish_cells`，用 `ChunkBlueprint` 交给引擎拆分视觉行和玩法实体。直接向 World 注册的来源和清单中的 `chunks` 仍按实体分层加载。下面是可加入清单的 JSON 片段。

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
  "shared_entities": [],
  "proxy_entities": [],
  "detail_entities": []
}
```

三组数组都保存 `EntitySpawnDesc`。跨层存在的内容只放 `shared_entities`，有意设计的两种替代表现才分别放另外两组。示例为空分区。坐标不匹配在读取时返回错误，同一清单不能重复声明坐标。文件来源覆盖重合坐标的内存来源。

[`SceneBuilder::publish_cells`](../crates/engine-runtime/src/scene.rs) 先按三维坐标收集，重复提交以最后一份为准。构建函数返回后，先排除清单里外部文件占用的 `[x, 0, z]`，再把剩下的蓝图拆为实体层和静态渲染块。这样用外部空格替换旧格也能移除树木等纯视觉放置。指定 `render_blocks` 后，整个静态目录和配套实体格都由打包结果提供。改布局时一起重新导出。

## 二进制分区

在仓库根目录构建 Studio。下例生成一个新的目录，原有清单保持不变。输出路径已存在时需指定另一个目录。

```powershell
cargo build --release --locked -p citadel-studio
$studio = "target/release/citadel-studio.exe"
& $studio --scene highpass --cook-cells target/highpass-cooked
& $studio --scene target/highpass-cooked --npcs 500 --width 1280 --height 720 --benchmark 600
```

1. `ScenePackage::cook_cells` 从已注册的来源读取共享与附加层，按坐标写出剩余的 `.wcell`、可选的 `static.rpack` 和 `scene.json`。Highpass 默认编排产生 24 个实体格和 7,295 个静态原始行。需要 Vulkan 和原场景资产。重新加载时构建器仍建立资产、角色和行为，`render_blocks` 存在时跳过内存分区的再次发布。
2. [文件格式](../crates/engine-world/src/streaming/cell.rs) 的 v2 为 60 字节小端文件头，记录 `NRECell` 加零、版本、三个坐标和三组长度与 CRC32。Postcard 分层编码，每层最多 512 MiB。v1 两层仍可读。渲染目录和按需读取的 HLOD 网格见[文件与启动](streaming.md#文件与启动)。
3. 文件中的资源引用沿用构建器注册的 `AssetId`。导出内容是分区来源，运行中修改的实体状态、控制器和外部资产不在文件内。使用同一个构建器和匹配的资产版本。现有 JSON 分区仍可加载。

## 驻留与更新

[StreamSources](../crates/engine-world/src/streaming.rs) 携带视点、预测位置与主模拟中心。`World::set_simulation_origins` 可补充模拟中心。下表为没有额外配置的引擎默认距离，退出有 28 米缓冲。显式配置 `simulation` 后按四个域分别计算，`view_coverage` 还会按视场向前延伸。Highpass 基础详细和远景范围分别为 164、244 米，退出缓冲 7 米。

| 状态 | 进入条件 | 数据和模拟 |
| --- | --- | --- |
| `ActiveSim` | 默认距模拟中心不超过 320 米，显式配置取各域并集 | 共享和详细附加行，各域单独启停 |
| `LoadedDormant` | 距视点或预测位置不超过 520 米 | 共享和详细附加行，保留姿态 |
| `ProxyOnly` | 距视点或预测位置不超过 1,800 米 | 共享和远景附加行 |
| `Unloaded` | 无实体需求 | 释放编排行并保留来源。静态表示树另算 |

`streaming.elevated_horizon` 提高远景格与远景渲染页的覆盖上限。下面节选自 [Greenreach](modules/scene-greenreach.md)。

```json
{
  "proxy_radius_m": 312,
  "elevated_horizon": {
    "start_y_m": 12,
    "extra_radius_per_m": 2.6,
    "max_radius_m": 640
  }
}
```

取当前与预测视点较高的 Y，超出 12 米的部分每米增加 2.6 米远景半径，上限 640 米。`start_y_m` 使用世界坐标。Highpass 从 10 米开始，每米增加 2.5 米，最大 480 米。高度不会扩大角色模拟范围。

运行时通过 `stream_frame_view` 传入带视场和高度的视图。Highpass 和 Greenreach 向前预测 0.45 秒，限制为 64、96 米，保留退出视野的视觉内容 0.48 秒。模拟进出优先，接着处理视野空白。`stream_sync_view` 用于同步定位和审计。测量异步流送应使用 `--benchmark`。

树干、树冠、风动和共享材质只编排一次。启用 `representation` 时，大量静态行按独立空间层级进入渲染目录，远景既可以保留原始几何，也可以使用真实合并网格。空 `proxy_entities` 不会自动简化实体。修改空间布局或编排规则后请重新烘焙到新目录。

- `streaming.io_workers` 默认为 4，支持 1 到 32。世界格、聚合网格和几何页共用[异步 IO](infrastructure.md#共用异步-io)。每个消费者独立计数，取消和过期的票据不能覆盖新请求。
- 默认每帧最多完成 24 次状态切换，构建 2048 行，目标提交时间 1.5 ms。Highpass 覆盖成 16 次和 768 行。分区行数超过 256 或一帧行上限时启动[隐藏构建](../crates/engine-world/src/world/partition/build.rs)。每个 World 同时最多一个隐藏构建，其他小分区仍可使用剩余预算。等待期间旧代理继续渲染，预留的实体无法被查询，也不向物理线程提交。完成后一次替换层级。取消时回收块和预留 ID。
- `committed_entities` 统计本次构建行数，包含尚未发布的 `staged_entities`。`pending_reads` 是尚未得到结果的请求数，`pending_builds` 是未完成构建数，`deferred_transitions` 统计未达目标的状态变化。构建行数有硬上限，时间按批次检查。最终发布、旧层退役以及资源分配可能超过时间目标。
- 未设 `view_coverage` 时预测距离限制为一个分区，默认预测 0.2 秒。`simulation_origin` 让离开角色的镜头继续保持角色附近的模拟。同步模式使用当前视点作为预测点，保留独立模拟中心。
- `World::stream_sync` 用于显式指定来源的同步加载。`update_streaming(position)` 将视点、预测点和主模拟中心设到同一点，可用于初始化。捕获时的同步分区加载不会强制所有 GPU 虚拟页立刻驻留。
- 场景分层数据与运行时生成的实体分开管理。蓝图中的可移动对象首次跨区后转为运行时对象。它仍按自身位置切换模拟，原分区重载时会跳过对应的蓝图行。直接生成的常驻对象由场景控制。

## 物理、移动与动画

[运行时系统图](../crates/engine-runtime/src/runtime/graph.rs) 先领取上一次求解，`PhysicsFeedback` 发布动态位姿和接触。流送、固定步任务和 `PhysicsBindings` 完成后，`SceneQuery` 发布本帧可读视图。`PreMovement` 可用它生成控制意图。`NpcMover` 的结果随后更新角色胶囊，动画与骨骼求值完成后才提交异步模拟。

[Mover](../crates/engine-mover/src/mover.rs) 独立维护角色根变换、速度、跳跃次数和移动模式。`SceneBuilder::add_agent` 自动将角色注册为运动学胶囊。场景行为通过 `AgentMotion` 提交意图。[姿态任务](../crates/engine-uaf/src/traits/presentation.rs) 使用工作线程本地的临时姿态和矩阵缓冲。默认调度以投影高度估计值决定更新频率。`AgentPolicy.max_pose_hz` 还能限制非关键状态的最高更新频率。

| 条件 | 姿态更新目标 |
| --- | --- |
| 选中、运动扭曲、离地、明显冲击等关键状态，或大于 48 像素 | 每帧 |
| 大于 20 且不超过 48 像素 | 30 Hz |
| 其余活动角色 | 15 Hz |

首次激活、瞬移、动画图状态切换、冲击和动作范围变化会触发刷新。该策略减少完整姿态求值的次数，单次求值仍包含骨骼层级计算。定位角色抖动时分别检查物理插值、动画更新间隔和快照里的当前与前一帧变换。
