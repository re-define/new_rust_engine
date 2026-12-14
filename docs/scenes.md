# 场景、世界与模拟

[首页](../README.md) · [模块索引](modules.md) · [渲染](rendering.md)

## 直接测试角色和流式加载

`--scene traversal` 加载 [Switchyard](traversal.md)。[清单](../scenes/traversal/scene.json) 规定 12 m 分区，受控角色驱动模拟中心。`course.rs` 创建设施和碰撞，`pilot.rs` 生成手动或演示输入，`view.rs` 在 `LateTransform` 更新跟拍镜头。场景无需自己写动作轨迹。`R` 手动重置，`T` 恢复演示，长按 W 迎向障碍即可触发探测。

## 选择扩展位置

| 需求 | 修改位置 |
| --- | --- |
| 调整标题、人数、镜头或加载半径 | 对应场景目录内的 `scene.json` |
| 添加建筑、植被组合、出生点或剧情规则 | 对应场景的 `src/`，例如 [Highpass](../scenes/highpass/src/lib.rs) |
| 复用日夜、树木代理、角色装配和审计镜头逻辑 | [scenes/shared](../scenes/shared/src/lib.rs) |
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

两组数组承载 `EntitySpawnDesc`。示例是空分区。坐标不匹配在读取文件时返回错误，同一清单不能重复声明坐标。构建器先注册内存来源，清单后注册，重合坐标使用清单中的文件。

## 二进制分区

在仓库根目录构建 Studio。下例生成一个新的目录，原有清单保持不变。输出路径已存在时需指定另一个目录。

```powershell
cargo build --release --locked -p citadel-studio
$studio = "target/release/citadel-studio.exe"
& $studio --scene highpass --cook-cells target/highpass-cooked
& $studio --scene target/highpass-cooked --npcs 500 --width 1280 --height 720 --benchmark 600
```

1. `ScenePackage::cook_cells` 从已注册的蓝图或文件读取两层，按 Z、X 顺序写出 `.wcell` 文件，最后生成 `scene.json`。Highpass 共 240 个分区。该命令通过离屏运行时创建场景，需要 Vulkan 和原场景资产。加载时原构建器仍负责建立资产、角色与行为，因此 Highpass 的建场过程还会生成一次内存蓝图。
2. [文件格式](../crates/engine-world/src/streaming/cell.rs) 使用 48 字节小端文件头。前 8 字节为 `NRECell` 和零字节，接下来是 `u32` 版本号及三个 `i32` 坐标。代理与细节层各有 `u64` 字节数和 `u32` CRC32。两段载荷分别按 Postcard 编码。加载一层时仅校验和解码该层，单层最多 512 MiB。实体或嵌套类型改变编码结构时应升级版本并重新烘焙。
3. 文件中的资源引用沿用构建器注册的 `AssetId`。导出内容是分区来源，运行中修改的实体状态、控制器和外部资产不在文件内。使用同一个构建器和匹配的资产版本。现有 JSON 分区仍可加载。

## 驻留与更新

[StreamSources](../crates/engine-world/src/streaming.rs) 用分区中心到来源的水平距离判定驻留，按以下顺序选择第一个满足的状态。Highpass 在清单中覆盖为 85、136、地面 240 米和 7 米退出缓冲，`World::set_simulation_origins` 可增加模拟中心。表中为引擎默认进入距离，已驻留区域有 28 米退出缓冲。

| 状态 | 进入条件 | 数据和模拟 |
| --- | --- | --- |
| `ActiveSim` | 到最近模拟中心不超过 320 米 | 细节实体，激活可模拟对象 |
| `LoadedDormant` | 到视点或预测位置不超过 520 米 | 细节实体，暂停该层的模拟 |
| `ProxyOnly` | 到视点或预测位置不超过 1800 米 | 代理层 |
| `Unloaded` | 其余情况 | 释放场景分层数据，保留来源 |

可选的 `streaming.elevated_horizon` 只扩展 `ProxyOnly`。未配置时保留固定半径。下面是 [Greenreach](modules/scene-greenreach.md) 的设置。

```json
{
  "proxy_radius_m": 320,
  "elevated_horizon": {
    "start_y_m": 12,
    "extra_radius_per_m": 2.6,
    "max_radius_m": 640
  }
}
```

取当前视点和预测视点的较高 Y 值，超出 12 米的部分每米增加 2.6 米代理半径，上限 640 米。`start_y_m` 使用场景世界坐标，山坡下方的地形高度不会被自动扣除。默认预测 0.2 秒，位移限制为一个分区，高速传送时跳过预测。已有区块到达退出缓冲外才释放，所以回到原高度时驻留数可能略高。Highpass 从 10 米开始，每米增加 2.5 米，最大 480 米。

运行时用 `stream_frame_facing` 优先请求朝向镜头前方且较近的新代理。视线越接近垂直，方向偏好越弱。转头只改变优先级，不改变驻留资格。模拟和完整细节优先于新代理，队列已满时二者可以取消上帧尚未重新确认的代理请求。手动调用 `stream_frame` 时各方向同权。`stream_sync` 和录像、定点审计使用同步加载，测流送性能应使用 `--benchmark`。

代理内容由场景分别写入 `proxy_entities`。空数组不会自动合并或简化 `detail_entities`。两套内置场景在每层都保留树干、树冠两条记录，共用网格、材质和风场。分区决定树是否驻留，GPU 按投影误差选择三角形和体素。修改模型键或代理生成规则后，旧的外部分区文件仍会覆盖内存蓝图，请重新烘焙到新目录。

- `World::stream_frame` 使用异步准备与主线程提交。`streaming.io_workers` 默认为 4，支持 1 到 32。每个工作线程都能读取、解码和验证独立分区。请求队列、完成队列及待处理坐标表各有 32 个槽位。早已取消的请求可在读取前跳过，读盘中取消时丢弃结果。主线程还会检查票号，防止迟到的旧结果覆盖新来源。
- 默认每帧最多完成 24 次状态切换，构建 2048 行，目标提交时间 1.5 ms。Highpass 覆盖成 16 次和 768 行。分区行数超过 256 或一帧行上限时启动[隐藏构建](../crates/engine-world/src/world/partition/build.rs)。每个 World 同时最多一个隐藏构建，其他小分区仍可使用剩余预算。等待期间旧代理继续渲染，预留的实体无法被查询，也不向物理线程提交。完成后一次替换层级。取消时回收块和预留 ID。
- `committed_entities` 统计本次构建行数，包含尚未发布的 `staged_entities`。`pending_reads` 是尚未得到结果的请求数，`pending_builds` 是未完成构建数，`deferred_transitions` 统计未达目标的状态变化。构建行数有硬上限，时间按批次检查。最终发布、旧层退役以及资源分配可能超过时间目标。
- 默认预测时间为 0.2 秒，预测距离限制为一个分区。`simulation_origin` 可让离开角色的镜头继续保留角色附近的模拟。同步模式使用当前视点作为预测点，仍保留独立的模拟中心。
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
