# 世界分区、模拟激活与渲染流送

[World ECS](world-ecs.md) · [场景打包](scenes.md) · [渲染](rendering.md) · [内存布局](memory-layout.md) · [Trace 与 IO](infrastructure.md) · [测量结果](partition-validation.md)

镜头飞到山顶时需要看到更多树，角色脚边仍需要同样精确的地面查询。每帧只采集一次来源，把结果分别交给实体驻留、模拟激活和渲染表示三个决策。它们共享位置、时钟和资源身份，各自维护预算与完成条件。

```mermaid
flowchart TD
    S[Streaming Sources] --> WP[World Partition]
    WP --> E[世界实体驻留]
    WP --> A[模拟激活管理]
    WP --> R[渲染表示管理]
    E --> ECS[ECS Storage]
    A --> P[Physics]
    A --> U[Animation]
    A --> M[Mover]
    A --> I[AI]
    A -->|各域活动掩码| ECS
    ECS -->|实体与动态状态快照| RE[Render ECS]
    R -->|可见页与预热页| RE
    RE --> O[原始实例]
    RE --> H[聚合实例]
    O --> G[GPU Scene]
    H --> G
    G --> B[普通 Mesh 索引绘制]
    G --> C[CLOD 几何页]
    G --> T[材质池与 VT]
    B --> V[可见性与阴影]
    C --> V
    T --> V
```

| 观察对象 | 由谁决定 | 运行时证据 |
| --- | --- | --- |
| 能否通过实体 ID 查询到一个门或刚体 | [World 分区](../crates/engine-world/src/world/partition.rs) | 代次有效、层已发布、空间与组件位置一致 |
| 该处是否模拟、更新姿态或规划路线 | [活动域](../crates/engine-world/src/streaming/activation.rs)与[角色工作集](../crates/engine-runtime/src/simulation/agents.rs) | 格活动位、组件页掩码、角色工作队列 |
| 远山显示原网格、合并网格还是暂用原始页 | [表示树](../crates/engine-world/src/representation.rs)与[静态目录](../crates/engine-render-core/src/static_scene.rs) | 所选页、预热页、冷聚合回退数 |
| 可见网格由哪种通道绘制 | [几何组件](../crates/engine-world/src/ecs/presentation.rs)与 GPU Scene | `Auto`、`Traditional`、`ClusterLod`，可在同一帧混用 |
| 簇、纹理、阴影页到什么精度 | 各自的投影、反馈、驻留和预算 | `Geometry feedback`、`GPU Streaming`、`Shadow jobs` |

## 来源和覆盖范围

[运行时](../crates/engine-runtime/src/runtime/frame.rs)从同一帧构造 `StreamSources` 和 `StreamView`。`simulation` 是主要模拟中心，可跟随玩家，额外模拟中心可以激活另一处角色。`view` 是实际眼点，`predicted` 是短期预测眼点。镜头输入还包含方向、竖直视场角、宽高比及实际视口高度。初次放置由 [prime_view](../apps/citadel-studio/src/camera.rs)传入相同镜头参数，避免第一帧切换投影标准。

预测位移取 `本帧眼点位移 × lookahead_s / max(view_dt, 0.001)`，限制长度到 `prediction_limit_m`，未配置时最多一个格宽。视图时间在暂停时仍可推进。首帧、切镜、零视图时间、单帧移动达到一个格宽和同步定位都不沿旧轨迹外推。模拟范围只使用模拟来源。

[覆盖计算](../crates/engine-world/src/streaming/view.rs)按 XZ 水平距离工作。启用 `view_coverage` 时取视点到格子边缘的最短距离，前方额外范围按水平视角平滑衰减。水平半视场角外再留 12° 满增益，到额外 45° 时衰减完。用包围盒在前向的最远投影和距离界估算最大朝向增益，整棵子树不会因父节点中心偏离视线而被错误排除。近乎垂直俯视时依靠基础半径和高空扩展。当前与预测视点取覆盖并集。

高空扩展采用 `H = max(view.y, predicted.y)`。全方向远景半径为 `min(max_radius_m, proxy_radius_m + max(0, H − start_y_m) × extra_radius_per_m)`，前向扩展仍受同一上限约束。这里用世界高度，未扣除地形海拔。例如 Afterlight 的 H 为 112 m 时，基础远景从 310 增到 617.2 m，正前方可达 716 m。原有模拟中心不变时不会因此扩大刚体范围。

| 参数，长度单位 m | [Afterlight](../scenes/afterlight/scene.json) |
| --- | ---: |
| 世界格宽 | 48 |
| 详细基础 + 前向增量 | 152 + 190 |
| 远景基础 + 前向增量 | 310 + 166 |
| 高空起始 Y / 每 m 增量 / 上限 | 16 / 3.2 / 716 |
| 前瞻秒数 / 预测位移上限 | 0.53 / 64 |
| 退出迟滞 / 视觉保留秒数 | 9 / 0.5 |
| 每帧转换数 / 构建行数 | 28 / 1,200 |
| 提交预算 ms | 1.5 |

[默认配置](../crates/engine-world/src/streaming.rs)为 128 m 格宽、320 m 统一模拟入口、520 m 详细和 1,800 m 远景基础半径，默认关闭视向扩展、高空扩展和静态表示树。场景可以分别启用。物理步、World 格、渲染叶格、几何页、纹理瓦片和 VSM 页无需尺寸一致。

## P0 与 P1　保留身份，让资源独立选择精度

### 一个区块会发布什么

`ChunkBlueprint` 有三个数组。`shared_entities` 只放一份跨层共享的静态行。`proxy_entities` 和 `detail_entities` 分别是有实际差异的远、近附加行。共享行可以带有效的静态碰撞形状，移动对象、角色及需要独占行为的对象留在可独立管理的层。大量纯视觉实例在注册 World 前还会进入 P4 的紧凑块。

| 驻留状态 | 已发布的编排行 | 模拟含义 |
| --- | --- | --- |
| `Unloaded` | 无 | 没有该格的编排活动。已迁出的运行时实体单独存在 |
| `ProxyOnly` | 共享 + 远景附加 | 关闭四个前台活动域 |
| `LoadedDormant` | 共享 + 详细附加 | 关闭四个前台活动域 |
| `ActiveSim` | 共享 + 详细附加 | 至少一个域需要这格，实际工作由活动位决定 |

近远切换只替换附加行，保留共享行的 `EntityId`、组件和快照缓存。休眠与激活之间只更新活动掩码和必要的物理、骨骼标记。运行时实体、附加行和共享行分别有独立的空间所有权。单纯的模拟标记变化不应让静态物体获得运动或令整块渲染数据失效。

`RenderGeometry` 携带网格、组合、几何策略、投影资格和风动信息。`ChunkResidency` 不进入几何精度或投影判断。是否投影看 `CAST_SHADOW`，远级资格使用原实例的包围球半径阈值 5 m。聚合前按该资格分组，多个小物体合成较大的包围球也不会凭空成为远级投射体。CLOD 按屏幕误差和页可用性选簇，VT 根据采样足迹选 mip。

[树木生成器](../scenes/afterlight/blender/garden.py)给枫树和棕榈设置 `horizon=True`。[装配器](../scenes/afterlight/src/lib.rs)将它们的各个图元写入共享层。原网格、材质和由世界位置选出的风动相位贯穿远近。树叶可在自己的 NDAG 中改变三角形和体素表达。纯近景地被只用详细覆盖半径。远处缺树时依次检查布置时是否申请远景、表示树是否选到原始页、网格策略、根页和材质绑定，最后再看体素误差或纹理回退。

以前用于 World 远景附加层的 `EntityTags::HLOD_PROXY` 改名为 `PROXY_LAYER`，二进制位仍是 `1 << 2`，用于来源标识和调试。`MeshFlags::PROXY_HLOD` 是聚合资产的几何标志，两者独立。使用旧常量的场景代码需要更新名称。

### 异步发布与回收

1. [空间索引](../crates/engine-world/src/streaming/index.rs)合并当前视点、预测视点、各模拟中心和已有驻留格。小目录直接扫描，大目录在按 Z、X 排序的窗口里选候选。切镜仍会处理旧工作集。
2. 模拟进入和退出优先，其次填补视线前方的空白，再做普通详细升级和远景预取。同优先级按距离和稳定索引排序。空闲空间块紧张时优先释放可卸载格。视向和保留计时只影响视觉覆盖，同步放置不会继承旧视野的计时。
3. [世界队列](../crates/engine-world/src/streaming/queue.rs)复用相同坐标和目标层的在途票据，紧急需求可替换尚未续订的低优先级请求。旧结果无法覆盖新目标。空的内存附加层可以跳过读取。具体配额见[共用异步 IO](infrastructure.md#共用异步-io)。
4. 小层在剩余行数允许时直接发布。超过 `min(max_spawns_per_frame, 256)` 行时进入[分批构建](../crates/engine-world/src/world/partition/build.rs)。先预留 ID 和空间行，在私有组件页准备数据。若依赖旧层释放空间，用临时 Arena 补足。准备完成前查询与快照仍看旧层。
5. 大层一次只进行一个构建，其他就绪小层可以继续发布。变更目标、活动位或来源行数不再匹配时回收预留，整层完成后统一替换、修复索引、发布进入和退出事件。每 32 行检查时间，单个不可分割操作仍可能越过软预算。同步定位走直接路径，适合初始化与可重复测试。

[迁移](../crates/engine-world/src/world/spatial.rs)只扫描写脏的移动实体。跨格时以 `migration_hysteresis_m` 避免边缘反复搬运。原来属于编排层的移动对象首次迁出时记录原格、来源层和行号，转成运行时所有权。重载原格跳过仍存活的来源行。物理写回后的早期迁移避免旧格卸载误删对象，晚期迁移覆盖控制器和挂点写入。此身份依赖编排层内的行号，更换整个编排或重排行需要重新打包。

### 文件与启动

`ChunkSource::Memory` 只克隆本次所需层。普通 JSON 整份解码。[二进制 .wcell](../crates/engine-world/src/streaming/cell.rs) 为小端格式。v2 头部 60 B，含 8 B 魔数、版本、三个坐标及三组长度和 CRC32。载荷按共享、远景附加、详细附加的次序放置，各层最多 512 MiB。冷载读取共享行和目标附加行，换层只读目标附加行。v1 的 48 B 头和两层仍可读，共享层视为空。旧文件中的重复实体不会自动变成紧凑块，需重烘焙。

[ScenePackage](../crates/engine-runtime/src/scene.rs) 的 `--cook-cells` 结果包含 `scene.json`、剩余玩法区块和可选 `render_blocks` 路径。`static.rpack` 的 [v1 目录](../crates/engine-render-core/src/static_scene/archive.rs) 使用 24 B 文件头，保存魔数、版本、目录偏移和 CRC32。文件前段存逐网格数据，末尾目录含节点、原始页、聚合放置、来源签名以及每块偏移、长度、校验值。目录上限 512 MiB，每个网格载荷最多 8 MiB。

加载时先核对文件、叶格宽度、树的所有权、页覆盖和风动偏移。源网格或影响聚合资格的材质变动时从紧凑原始行重建。运行时通过资产修订日志检测变化。编排位置、档位、构建器或分格方式改变后应重新打包。目录与原始变换常驻 CPU，生成的网格可以按需读取，已经发布的源资产由注册表持有。这个包还需要场景构建器和原资产，不能作为独立于资产库的发行包。

## P2　四个模拟域

| 场景 | 刚体进入 / 退出 | 动画进入 / 退出 | Mover 进入 / 退出 | AI 进入 / 退出 | 后台 AI 半径 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Afterlight | 80 / 89 | 80 / 89 | 80 / 89 | 80 / 89 | 152 |

所有数字均为水平米。`simulation` 可独立指定各域。省略时从 `active_radius_m` 和 `ring_hysteresis_m` 推导同一进入和退出范围，后台半径取 `prefetch_radius_m`。显式配置时以格中心判断刚体等活动，并为 Mover 按到格边缘的距离保留相邻静态查询形状。这样角色在边界做扫掠时仍能找到下一段地板。角色自身还按实际位置和最近模拟中心重新分类。

[组件存储](../crates/engine-world/src/ecs/archetype.rs)的每页维护 Any、Physics、Animation、Mover 和 Ai 五份掩码。`world.query_domain::<T>(SimulationDomain::Physics)` 可只查指定域。场景用 `Schedule::set_domain` 绑定任务。默认的移动前任务和动画任务各使用对应掩码，读取所有已发布实体仍可走普通查询。

这里四个域沿用统一的默认半径，各自维护状态。可以单独扩大动画域，让角色停止移动后仍然有姿态更新。角色的[显示距离](modules/scene-afterlight.md#系统边界)单独计算。重新进入时分别设置移动恢复和姿态恢复标志。AI 在外层可低频运行。后台工作不会独自要求整格变成 `ActiveSim`。每次进入、离开还需核对物理形状、骨骼体、关节与速度恢复，详见[物理](physics.md)和[动画](animation-runtime.md)。

## P3　独立的 HLOD 空间树

### 从场景编排到原始页

[场景入口](../crates/engine-runtime/src/scene.rs)用 `SceneBuilder::publish_cells` 提交一批区块。没有 `streaming.representation` 时直接注册 ECS 编排。启用时，[提取器](../crates/engine-render-core/src/static_scene/build.rs)把视觉用途明确、无名称、无交互、无碰撞、无装配和角色骨骼的空间静态行移到渲染目录。内建风动可使用共享调色板。显式编写的替换层、有未知标签的对象和需要查询的实体保留在 World。渲染目录不分配 `EntityId`。

按网格、材质、几何策略、色调、风动、近远投影资格和可见范围分组。每组有自己的稀疏四叉树。第 0 层用世界 XZ 除以 `leaf_m` 后向下取整，父坐标用欧几里得整除 2，负坐标与正坐标对称。单子节点直接上提。包围盒取各个原始实例球的并集，父级继续合并子级包围盒。根很多时另建沿最长轴切分的[扁平索引](../crates/engine-world/src/representation/roots.rs)，每组至多 16 个根，旧视野的保留计时耗尽后才能跳过整组。

| 场景 | World 格宽 | 渲染格宽 | 第 0 层基础距离 | 滞回 | 预热 | 允许的投影误差 |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Afterlight | 48 m | 128 / 256 / 512 m | 110 m | 18 m | 56 m | 0.85 px |

### 聚合网格怎么生成

[生成器](../crates/engine-render-core/src/static_scene/aggregate.rs)从原始页构建每一级，避免上一级再次简化已经有误差的结果。满足成本约束时，将至少 3 行的顶点变换到公共局部原点，法线按逆转置变换，负行列式变换交换绕序，保存 UV 和材质。对无简化收益的网格，只有单件不超过 124 面时才做精确合并，较大原件保留独立剔除。相同源几何和相同局部变换序列共用一个合并网格，原点、材质和投影资格仍在各自的页上。单个合并网格最多 8,192 个三角形，合并网格数量限于网格表的八分之一。合并后仍采用源实例的远影资格。不能把几棵小树合在一起就自动变成远影投射体。

高面数刚体可以先生成共享的低面数模板。端点 QEM 保留开口和非流形边界，检查收缩前后的邻接与法线翻转。只合并位置相同且法线差的平方不超过 `0.0001` 的顶点。UV 驱动的材质或打包顶点属性还要求 UV 一致。世界空间三平面采样可忽略普通 UV 接缝。目标 1,400 面，累计位移上限为源包围半径的 8%，约束可能使结果提前停止。若模板合并过大，可让不同叶页共享同一网格并保留逐实例剔除。风动、蒙皮、裁剪材质、水体、已标记的传统地形等继续使用原始页。没有合格聚合时，父节点只做空间判断。

[表面误差](../crates/engine-assets/src/dag_bvh/surface.rs)从原始表面到简化表面、再反过来检查。若一个源三角形的三个顶点均能在同一个目标三角形内找到距离小于阈值的对应点，其内部也能通过重心插值满足该阈值。不能证明时继续四分，最多 6 层。全局阈值按累计位移上限的 1/128 递增，已经证明的面不必重查。达到上限时退回累计位移。这里约束几何表面距离，无法约束由法线、纹理、遮挡或光照造成的像素颜色变化。

### 一帧怎样选表示和预热

[World 的表示索引](../crates/engine-world/src/representation.rs)只持有空间信息、页面编号和历史状态。先用当前及预测镜头的覆盖并集选候选，再用**当前镜头**到三维包围盒的最近距离 `d` 算精度。预测可以提前加载，不能因为预测镜头已经走远就提前降低眼前精度。

```text
focal_px = height / (2 × tan(fov_y / 2))
cutoff   = max(aggregate_m × 2^level, error_m × focal_px / max_error_px)
```

Afterlight 的零误差合并叶页向外走到 128 m 可切换，走回 110 m 以内恢复原始页。若同级几何误差 0.51 m、焦距 600 px，门槛升至 360 m，向外切换点变为 378 m。提高分辨率或缩小视场也会推远有误差的切换点。

- 选中聚合时停止下降，未选中时遍历子树或原始页。镜头离开后不再主动降精度。保留期间仍按当前镜头的误差上限检查聚合。需要拆分时，子树继承父级剩余时间，计时不会因此重置。每个来源在逻辑选择、投影和光追中只有一份覆盖。主视图只在表示交接期间允许两套候选几何。
- 从近处接近门槛时预热聚合。由远及近时预热下一层。覆盖边缘外还有一个 `prewarm_m` 宽的候选带，这个带也覆盖保留期间重新靠近的子节点，避免下一次合并才第一次读取聚合网格。
- [打包场景的载入](../crates/engine-render-core/src/static_scene/archive/streaming.rs)对相同网格去重，可见请求优先于预热，失去需求时取消未完成票据。IO 工作线程读区间、验 CRC、解码，主线程在快照前发布完整网格。同步定位可以立即读取。
- 若选中的聚合仍在读取，[静态快照](../crates/engine-render-core/src/static_scene.rs)会展开它的全部原始来源。新网格到齐后整体替换。文件校验失败返回错误，避免消费坏数据。预热页只请求资源，不参加绘制或光追。

### 表示交接怎样避免整页跳变

[快照的交接历史](../crates/engine-render-core/src/static_scene/handoff.rs)记录上一帧实际可用的页。每张聚合页列出全部原始页。比较相邻两帧时，只有同一片来源在两边都完整覆盖，才允许一个父页和一组子页交接。冷页继续画原件，资源就绪后才开始交接。真正进入视野的新物体、相机切镜、快照断帧和重载场景都不会借用无关表面的历史。

[GPU Scene](../crates/engine-render-core/src/gpu_scene/blocks.rs)把临时页追加到实例表尾部。目标页正常参与投影和光线查询，离场页只参与相机可见性。两个表示使用相同的静态相机重投影。相同像素的[稳定采样序号](../shaders/common.slang)落在 0 到 127，低于阈值时选父页，其余选子页。普通 Mesh、硬件簇光栅、软件光栅和体素都在写入 Vis64 前使用此规则。这保证重合表面每个像素只被一边接受。原件和简化版自身的轮廓、深度与材质差异依然需要由几何误差和历史检验控制。

交接持续 150 ms，60 Hz 下第 9 帧收敛。中途反向沿原进度折返，首尾平滑减速。单帧最多推进四分之一，暂停时允许相机继续运动。只对可能进入画面的完整组保留重叠。额外行预算为选择行数除以 8 向上取整，限制在 4,096 至 16,384 行之间，还受实例表、普通网格批次和可见性容量制约。先保留父子页交接，余量给视野边缘的出场。超出预算时保留整组目标覆盖，避免只画半边。`Static blocks` 报告额外行和跳过过渡的帧数。

用 `--record-video` 和 `--stream-report` 可把 0 起算的 `video_frame`、`pts_s`、画面亮度、`overlap_rows`、`clipped` 与选页结果逐帧对应。`hlod_switches` 是树节点状态变化数。一个节点可以对应多个模型，变化也可能发生在屏幕之外。结合[固定视角与巡游实验](afterlight.md#切换连续性)判断。

[迁移前实测](measurements/hlod-handoff.csv)在 RTX 5070 上以 1280 × 720、VSM 运行 600 帧，冻结游戏与相机，关闭抖动，重放发生过的页集变化。每次正向和反向分别连续回读 32 帧，统计相邻帧 RGB 任一通道绝对差超过 8 或 22 的像素数，各列独立取峰值。旧资产可在 `15b50f0` 找到。Greenreach 第 483 帧对应的正向交接超过 8 的峰值从 2,809 降到 39，反向从 2,794 降到 31。这个实验隔离了瞬时跳变，无法证明所有运动中的镜头都无感。

## P4　静态块如何进入 GPU Scene

### 一块数据从 CPU 到 GPU 的变化

| 数据 | 存储单元 | 寿命 |
| --- | --- | --- |
| `StaticRow` | 72 B，局部 3×4 模型矩阵 48 B、包围球 16 B、半径下限和风骨骼偏移各 4 B | 目录常驻期间 |
| `StaticPage` | 双精度原点、网格、材质、几何策略、色调、风和投影标志、连续行、来源页号 | 多帧共享的只读对象，更新时换新版本 |
| `StaticFrame` | 可见页和预热页的 `Arc` 列表、风矩阵基址、行数、回退和选择统计 | 一帧快照，旧快照仍引用其发布时的页 |
| `GpuDrawInstance` | 112 B，渲染原点相对坐标、边界、资源槽、标志、批次组和运动信息等 | GPU Scene 稠密实例区，变化时散写 |

[RenderScene](../crates/engine-render-core/src/snapshot.rs) 的 `instances()`、`instance_batches()` 和 `entity_instance_count()` 只看带实体的部分。计数、光追、调试工具需要统计全部实例时使用 `instance_count()`，读取块内容走 `static_frame.pages`。有玩法状态的实体走原来的组件查询和差量列提取。纯视觉块没有伪造的实体 ID，交互对象应留在实体路径。

[块分配器](../crates/engine-render-core/src/gpu_scene/blocks.rs)将带实体的实例放在稠密区前端，后段分给块。页号和 `Arc` 身份都匹配、旧区间仍落在新尾段时尽量原地复用。新页填空洞，必要时可以跨多个连续段。绑定、版本、矩阵基址或原点变化时重写受影响的行。首次出现、重新绑定或换表示时标记无效运动历史，下一帧清掉该位，避免给新物体套用旧槽位的速度。风动用独立的前后帧骨骼区。`Static blocks` 中 `reused` 和 `patched` 反映块行复用和重建，实际上传还要看 `GPUScene+SVT` 的 `DirtyPatches`。

[MegaGeometry](../crates/engine-render-core/src/ray_scene.rs)也从同一批可见块生成相机相对 TLAS 实例。按页解析 BLAS，投影网格可在预热期准备模板与 BLAS。一个分配可供多个网格共用，逐个撤销旧地址，最后一个地址退出时才把分配送入时间线延迟释放队列。蒙皮人物按帧槽更新，风动植被仍使用刚性光追模板，光追轮廓与风动画面可能有差别。

### 普通索引 Mesh 和 CLOD 可以混用

`TRADITIONAL_MESH` 显式指定普通索引网格，优先于 `CLUSTER_LOD`。自动和簇模式都要经过设备能力与[资产资格](../crates/engine-assets/src/dag_bvh.rs)判断。索引数不足 144、没有 `DAG_ELIGIBLE` 标志或被标为传统地形、水面、HLOD 代理的网格走普通路径。多个实例可引用同一资产的不同上传变体。网格策略不改变材质池和纹理页反馈。

| 环节 | 普通 Mesh | CLOD |
| --- | --- | --- |
| 上传 | 顶点和索引缓冲，按网格变体共享 | 层级、固定根和动态页 |
| 可见性 | 两阶段 Hi-Z、分批索引间接绘制 | 实例、节点、簇剔除及恢复，三角形和体素分开光栅 |
| VT | 共用材质槽、像素着色和纹理请求 | 同左 |
| VSM | 以实例球和投影策略判断近层及远景 | 以层级和簇判断接收区及投影误差 |
| HLOD | 满足条件时可生成普通聚合网格 | 可以切换为普通聚合网格，原始页仍保留自身策略 |

[普通批次](../crates/engine-render-core/src/gpu_scene/batches.rs)用 `mesh_idx × 3 + 投影档位` 生成稳定组号。三档为无影、近影、近远影。每帧的小表单独保存绘制批次和偏移，前面增删一批不会让后面所有静态行失效。每帧最多 131,072 个实例、4,096 个网格变体和 4,096 个普通批次。

- 最多 8,192 个三角形的网格，Vis64 的直接编码容纳 17 位实例号和 13 位图元号。普通实例总数可以超过 8,192。
- 更大的网格走宽图元编码。每个实例预留 `ceil(三角形数 / 65536)` 个段槽，段内用 16 位图元号。每个可见性阶段最多 8,192 个宽槽。例如 131,073 面用三个段槽，光栅只提交一次完整索引绘制。超过容量返回错误，避免静默截断。
- 预热和可见页共用[资源准备](../crates/engine-render-core/src/gpu_scene/systems.rs)。先取得网格和材质槽，准备固定根和纹理尾部，再对视线前方的 CLOD 页提示最大投影尺度。普通 Mesh 不会因此提交 NDAG 请求。当前未提供普通 Mesh 的独立多级外部 LOD 文件链。

## GPU 什么时候能取得更细的页

[分页参数](../crates/engine-render-core/src/paging.rs)集中配置预算，各资源的驻留表与回退方式独立。

| 资源 | 默认值 | 如何读 |
| --- | ---: | --- |
| 几何池空闲保留 | 120 帧 | 未再使用的整项网格资源保留窗口，与单个几何页的可淘汰条件分开 |
| 几何安装 | 24 页/帧 | 仅由阴影请求的安装最多占其中 6 页 |
| 烘焙纹理和运行时纹理 | 64 和 8 块/帧 | 独立计数。首次固定根瓦片有越过普通限额的路径，刷新仍受限 |
| VSM 更新 | 160 页/帧 | 还受物理页池上限约束，与几何任务条目数分开计量 |

[几何流送](../crates/engine-render-core/src/geometry_streaming.rs)从已完成帧槽读取使用位图和去重请求。双帧槽通常读到 N−2。被引用的页及祖先一起保温。主视图与阴影共用页表和依赖，优先级以 `1 << 15` 区分。待处理页总上限 128，纯阴影请求进入时使用一半上限，主视图可继续请求。CPU 预取只动用估计空余容量，并把总待处理量限制在半池以内。安装前必须满足依赖与上传空间。淘汰只选择没有驻留子页且最后使用时间线已完成的候选。局部换页不应让父子同时缺失。

[NDAG 主视图](ndag-culling.md)把可见性检测放到反馈前。被上一帧挡住的实例可以在本帧恢复后发请求。阴影依据各层接收区和需求页判断，不依赖玩家相机是否看得见投射体。两个来源共用已安装的页，视图选择和优先级分别计算。主视图选层时使用整组共享的 LOD 球，排队时使用实际可见簇的直径和中心深度。这样可以减少同一栋建筑远端的请求挤占近处细节名额的情况。具体公式见[屏幕误差与恢复](ndag-culling.md#屏幕误差与恢复)。安装时会对内存中的体素砖补充实际关节掩码，保留原来的子页索引。`NDAG totals.requests` 是主视图去重前的请求次数，还需对照 `GPU Streaming`、`Geometry feedback` 和 CPU 预取。

CPU 对同一几何资源取多实例最大投影尺度。`ViewHints` 以 `BASE_ERROR_PX / 1.2` 提前发现即将细化的页。[预读队列](../crates/engine-render-core/src/geometry_streaming/requests.rs)优先处理预估投影误差大的内容。页需求预先传播给祖先，误差相同时再按页号和资产编号排序。跨过阈值但没有拿到名额的偏移量记入 `deferred`，视点停住时下一帧仍能继续，退离后放弃。预取优先级为 0，低于真实的阴影和主画面请求。预取不刷新已驻留页的 LRU，也不能为自己淘汰可见页。这样可避免在静止视角恰好遗漏第一批装不下的子页。

### 几何页如何安全换入

1. [请求处理](../crates/engine-render-core/src/geometry_streaming/requests.rs) 合并反馈和预取。按优先级排队，缺少的祖先先申请。I/O 返回时检查资产代次，已被替换的资产不能借旧回调重新发布页面。 NDAG v12 根据目录里的文件偏移和压缩长度发出范围读取。读完对独立页解包并校验，再交回安装队列。压缩率只会改变磁盘工作量，GPU 页槽、父子引用和上传空间都按还原后的布局计算。
2. [安装与淘汰](../crates/engine-render-core/src/geometry_streaming/install.rs) 先处理根页，再按优先级检查已解码的细节页。父页、空槽或上传预算暂时不可用时，保留仍有效的请求。物理槽满时，除了新页及其关联修改，还要为解除旧页引用预留空间。待安装页依赖的父页也受到保护。
3. [PageWrites](../crates/engine-render-core/src/geometry_streaming/fixups.rs) 合并整页内容和零散的字段修改。同批上传的父页直接改上传副本，已驻留的父页只改对应标志字。复用物理槽会清掉指向旧内容的待写字段，避免两次传输写到同一范围。

[单槽回归](../crates/engine-render-core/src/geometry_streaming/tests.rs) 把物理池限制为一个可用槽。只给新页的预算时，旧映射和版本保持不变。补足解除引用的空间后，下一次安装才淘汰旧页并发布新映射。

### 纹理和阴影各自的预算

[虚拟纹理](../crates/engine-render-core/src/virtual_texture.rs)对小图及 LUT 有直接绑定路径。较大的烘焙贴图分到颜色、法线和线性数据三个图集。VTEX v5 注册时只读文件头、目录和固定根块。若一块广告牌刚进视野，较粗的驻留祖先先给出完整颜色，屏幕反馈和预取同时争取更精细的页。反馈带有录制时的注册序号，旧纹理即使与新纹理共用槽号，也不能把请求转给新内容。

[后台队列](../crates/engine-render-core/src/virtual_texture/reads.rs#L230) 把同一纹理真正相邻的需求合并为文件区间，分别限制存储字节、待解码和已解码的总大小、瓦片数。范围读取失败可重试两次，块本身损坏则在当前代次隔离。[上传阶段](../crates/engine-render-core/src/virtual_texture/upload.rs#L139) 核对代次、是否仍有需求、上传环和物理槽，完成写入后才把新映射给采样器。等待期间不为细页提前驱逐其他可见页。运行时生产的内容仍单独处理更新和失效。具体的预算和跟踪入口见[共用 IO 线程池](infrastructure.md)。

判断瓶颈时先看 `VTEX IO` 的 `pending`、`ready` 和 `failed`。有请求但很少就绪时查 `TextureTile` 的读取与解码，已就绪却长期没有更新时查上传额度和图集槽。页已经到达而画面仍糊时，再查实际映射的 mip、渐入、采样偏置与纹理本身的颜色空间。

[虚拟阴影](../crates/render-shadow/src/lib.rs)还需要决定物理深度页是否有效、哪些页要重画和投影队列是否有容量。过载时检查 `Shadow jobs` 的四类峰值、丢弃和重试。[阴影模式](../crates/engine-render-core/src/config.rs)选择 MegaGeometry 时，VSM 队列为零是预期结果。对照实验显式选 `--shadows vsm`。

### VSM 的两条投影路径

1. 可见像素标记近景虚拟页，同时在 128×128 位图记录远景接收区域。近景页没有物理映射时还需读取远影。接收区测试按法线偏移、PCF 和双线性采样扩大投射体边界，保留可投向画面内的屏外物体。
2. 簇路径对五个近层和一个远层共享一次层级遍历。根和最终入选的远景簇都检查接收位图。近景仅为脏页发任务，静态与动态分开。只有缓存命中的页仍能给几何页反馈保温。
3. 近、远的三角形簇任务各占 8 B，容量各 4,194,304 项。[两个队列](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs)分别复用 32 MiB 的主视图延迟簇缓冲和 60 MiB 的未排序软件砖缓冲，共用较小者的容量上限。两个体素砖队列各 524,288 条。RDG 沿用相同资源句柄，主视图恢复与砖排序之后才允许写阴影任务。
4. [阴影剔除](../shaders/cluster_shadow_cull.slang)先写使用和需求反馈。三角形簇投到单采样正交阴影图时，如果包围盒在一个轴上完全落在两个采样中心之间，跳过该层的入队。计算沿用近页和远级投影，增加 4 mm 和 1/16 纹素余量。此检测不用于体素、主视图或光线查询。
5. 初次超限时先检查共享遍历是否溢出，按受影响的组重新发起完整根切分。重试仍超限才整组放弃并报告。`--shadow-job-limit` 仅用于模拟压力。重试会降低该帧精度，`dropped` 为零时也要检查 `overflow_frames`。
6. 普通网格走 [IndexedShadowCull](../shaders/shadow_indexed.slang)，独立按实例判断脏页与远景接收区。近景压入实例号和层号，一批一次间接绘制。此路径不占用上述簇队列。两条路径都写入统一深度结果。更多细节见[阴影模块](modules/render-shadow.md)。

## 诊断顺序

```powershell
cargo build --locked --release -p citadel-studio
$studio = "./target/release/citadel-studio.exe"
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --hour 20.65 --benchmark 1200 --stream-report target/coverage.csv
& $studio --scene afterlight --cook-cells target/port-cooked
& $studio --scene target/port-cooked --camera scenes/afterlight/cameras/cross-city.json --npcs 1150 --shadows vsm --benchmark 1200 --trace target/cooked.json --resource-report target/live.json
cargo test --locked -p engine-world -p engine-render-core
```

- **物体整片进出**　先看 `--stream-report` 的 `added`、`removed`、最近距离、`pending_reads` 和 `cold_aggregates`。优先核对包围球距离 `nearest_added_bound_m`、`nearest_removed_bound_m` 与 `bounds_within_320m`，大楼的枢轴可能远在几百米外。报告用同一帧视锥比较前后逻辑对象，能区分身份变化和聚合换档，无法判断像素遮挡。
- **数量稳定但轮廓跳变**　`representation_changes` 按原始放置计数，包括两个聚合页之间的转换。`nearest_representation_m` 是最近一次变化到相机的距离。任一端有几何简化的变化另计 `simplified_changes` 与 `nearest_simplified_m`。`max_visible_error_px` 是本帧可见锚点所在简化节点的最大误差估计，取节点几何误差乘焦距再除以眼点到包围盒的最近距离。继续查 `Static blocks`、几何请求、安装和父页依赖。用 `--flicker-audit` 区分固定镜头与抖动差异。
- **模型正常但表面发糊或阴影变化**　分别看 VT 页命中和 mip 偏置、投影体几何版本、VSM 脏页与重试，确认实际阴影后端。`--shadows auto` 在支持 MegaGeometry 的设备上可能没有 VSM 任务。
- **退回或传送后加载了旧内容**　按 Trace 的请求号检查排队、取消、安装及丢弃。用 `late_results_cannot_replace_a_new_request`、`oversized_layer_is_invisible_and_cancel_reclaims_all_rows` 和 `cold_aggregate_falls_back_without_a_gap_and_cancels_on_retreat` 检查旧结果与隐藏行。文件压力要用打包场景复测。

当前系统的目标是尽早准备、覆盖完整、稳定切换。HLOD 使用阈值和滞回进行原子替换，尚无逐像素渐变。极端传送、首次视野完全改变、磁盘读取超过预热窗口、几何或阴影预算超限时仍可能看到层级变化。具体边界见[覆盖与性能验证](partition-validation.md)。
