# scene-afterlight · 潮汐港的资产装配、时钟与街区行为

[模块索引](../modules.md) · [包清单](../../scenes/afterlight/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [场景包](../scenes.md) · [场景实验](../afterlight.md)

Afterlight（潮汐港）把一套可复用的城市资产装配成当前内置场景。以夜市为例，灯箱的发光面能直接被相机看到，旁边的灯管会照亮地砖，列车上的灯还得跟着车厢走。三者在画面中都很亮，加载和更新路径却不同。

![Afterlight 固定机位下的发光灯带、湿地砖与花箱](../media/neon-default.png)

上图来自 [固定镜头](../../scenes/afterlight/cameras/neon-floor.json)。可以先沿灯带找到发光材质，再问地面接收到的是灯具的直接光、间接光还是反射。如何在同一机位分离这些贡献，见 [复现与定位](../lighting/validation.md)。

## 先分清场景入口和内容目录

[Studio 注册构建器](../../apps/citadel-studio/src/packages.rs#L26)，[scene.json](../../scenes/afterlight/scene.json) 选择构建器并提供流送策略、默认人数和巡游镜头。[district.json](../../assets/afterlight/district.json) 则描述模型库、材质、装配、全城放置、列车和派送路线。前者决定怎样进入这个世界，后者决定街上有什么。

源码从 [build](../../scenes/afterlight/src/lib.rs#L286) 读起。无论使用源场景还是打包场景，都会先读城市目录并注册共享资源，创建动态交通和角色。只有 [构建器需要源区块](../../crates/engine-runtime/src/scene.rs#L71) 时才展开整座静态城市。打包入口直接使用区块与渲染归档，动态对象和依赖的资产库仍需存在。

## 从 Blender 到可复用部件

[Blender 构建脚本](../../scenes/afterlight/blender/build.py#L31) 依次建立材质贴图、模型和装配。[Catalog](../../scenes/afterlight/blender/catalog.py#L51) 将模型导出与根放置分开。重复的店门使用同一份模型，街区只需记录每次放置的位置、方向和缩放。已有导出资产时可以直接运行引擎。修改模型时可按下面的分工定位。

| 想改的对象 | 从哪里开始 | 应一起核对 |
| --- | --- | --- |
| 路面、门面、立体字和灯带 | [街道](../../scenes/afterlight/blender/streets.py)、[门面](../../scenes/afterlight/blender/frontage.py)、[招牌](../../scenes/afterlight/blender/signage.py) | 表面粗糙度、发光材质和装配内灯具的位置 |
| 餐厅、灯笼与吧台摆件 | [店内陈设](../../scenes/afterlight/blender/izakaya.py)、[吧台](../../scenes/afterlight/blender/countertop.py) | 小部件能否复用，移动镜头时是否保持轮廓 |
| 树冠、藤蔓与水生植物 | [花园](../../scenes/afterlight/blender/garden.py)、[温室](../../scenes/afterlight/blender/conservatory.py)、[水景](../../scenes/afterlight/blender/lagoon.py) | 风动范围、叶片遮罩和体素替代资格 |
| 轨道与城市地标 | [轨道](../../scenes/afterlight/blender/transit.py)、[观测站](../../scenes/afterlight/blender/astrolabe.py)、[龙门](../../scenes/afterlight/blender/longmen.py) | 移动部件与静态建筑分开，远景仍能辨认地标 |
| 街区和送货员 | [全城放置](../../scenes/afterlight/blender/district.py)、[Pico 模型与动作](../../scenes/afterlight/blender/parcel.py) | 路线坐标、支撑面、骨骼名和片段名 |

[模型库加载](../../scenes/afterlight/src/library.rs#L116) 先在临时资源表中导入 GLB，核对模型、骨架和材质，再把可共享内容登记到场景资源池。一个模型有多个材质图元时会得到多个 `Part`。材质还可以读取 [表面贴图](../../scenes/afterlight/blender/surfaces.py)，叠加光学参数、材质图、波浪或发光设置。

[几何分流](../../scenes/afterlight/src/library.rs#L269) 对显式索引模型、小图元和满足条件的无骨架发光部件选择普通网格，其余进入簇级细节路径。风动树的不同材质部件共用整株边界生成蒙皮，避免树干和树梢各绕自己的原点摆动。风动或指定表面可以允许体素替代，最终还取决于网格路径、烘焙内容和运行时选择。

再看[格栅灯](../../scenes/afterlight/blender/signage.py#L59)。`RibbedLamp` 的 `coverage` 在清单中点明前层 `Red`、背层 `Tea` 和格栅间距 `pitch`。即使一个部件走簇、另一个走普通网格，两者仍位于同一局部空间。[装配](../../scenes/afterlight/src/library.rs#L84) 按材质各找到一个图元，在导入时生成一对专用表面。重名、缺少图元、风动或不支持的表面都会报错，不能把一份投影统计套在任意两块相邻的网格上。

间距决定细条在屏幕上何时变得难以分辨。方向覆盖只平滑材质响应，原始几何仍决定轮廓、运动和深度。需要添加同类灯具时，让创作脚本写出配对和实际间距。[资产处理](engine-assets.md)与[着色](render-material.md)均不认识具体模型名。

## 一盏街灯怎样装进世界

[Pose::place](../../scenes/afterlight/src/lib.rs#L66) 把 Blender 的 Z 向上坐标 `(x, y, z)` 映射成引擎的 `(x, z, -y)`。偏航用度输入，平移累积在双精度世界坐标中。父级水平非等比缩放后再让子级偏航会引入剪切，当前变换格式不能表达，构建器会明确拒绝。

[expand](../../scenes/afterlight/src/lib.rs#L153) 递归展开组。每个模型部件产生一个网格放置，组内灯具以同样的父变换生成独立的光源。[Lamp::spawn](../../scenes/afterlight/src/lib.rs#L84) 根据长度、锥角等信息选择管状面积光、聚光或点光。光源方向跟随装配旋转，半径和范围随尺度变化，强度按尺度的平方调整。网格是否投影、灯具是否请求阴影、表面是否自发光是不同的决定。

[Cells::at](../../scenes/afterlight/src/lib.rs#L142) 按水平位置除以区块边长再向下取整，负坐标也能分到正确的一格。标记为 `horizon` 的模型进入共享层，其他静态部件和普通街灯进入细节层。[World](engine-world.md) 负责区块驻留，[静态渲染目录](engine-render-core.md) 将适合的放置转为原始页和聚合页。高处能看见建筑轮廓，不代表街边每盏局部灯和每个碰撞体都已激活。

## 系统边界

### 昼夜和列车为何都读时钟

[AfterlightSky](../../scenes/afterlight/src/sky.rs#L47) 在 `StreamingCommit` 之后、`PreSimulation` 之前读取天体帧。太阳在地平线以上时跟随太阳，夜间改用月亮方向，更新同一个常驻方向光的变换、颜色和强度。场景提供天体轨迹、时刻和环境参数，[光照系统](render-lighting.md) 与 [阴影系统](render-shadow.md) 负责求光和可见性。

[AfterlightTransit](../../scenes/afterlight/src/lib.rs#L214) 展开车厢组时移除空间加载标记，给网格和随车灯具加上可移动、常驻标记，保存各自在编组中的初始位置。每次从统一游戏时间计算沿轨道的偏移，在终点折返。所有部件使用相同偏移。即使时间跨度改变，车厢也不会因为分别累加速度而逐渐脱节。暂停时跳过位移。这里测试的是程序控制的运动和灯具同步，车厢没有交给刚体动力学求轨道约束。

### 一名送货员为什么能有多个外观部件

[角色安装](../../scenes/afterlight/src/dispatch.rs#L89) 检查路线数量、水平跨度、骨架名称和动作库是否兼容。沿每段路线放置一个 [静态支撑盒](../../scenes/afterlight/src/dispatch.rs#L63)。首个外观部件是角色主体，其他部件挂接到主体，用 `SkinComponent.pose_source` 读取同一份姿态。每个部件有绘制距离，整名角色只需要一套移动控制器和动画实例。

[Delivery::update](../../scenes/afterlight/src/dispatch.rs#L34) 根据脚底到路线终点的投影判断是否到站，到站时交换起终点并等待。它提供行走意图、视线、速度和走路或待机的片段提示。[Mover](engine-mover.md) 处理位移与支撑，[UAF](engine-uaf.md) 负责步态、骨骼和足锁。初始进度错开，避免所有人同时转身。

`--npcs` 选择作者给出的路线数量，超过现有路线会报错。总人数、当帧活动角色、姿态求值次数和可见外壳数量各由不同条件决定。该场景能验证跨区更新与状态衔接，不能用它推断全城导航、动态避让或任意地形上的寻路能力。

## Pico 动画图预览

[预览脚本](../../scenes/afterlight/review/pico_preview.py)复制一份运行资产到独立目录，生成挥手、防护和受击三个上身片段，链接到 Pico 的动作库。腿部始终读取移动图。上身遮罩由相同的步态底姿合成，抬臂还未到位就进入受击状态，随后恢复防护和步行。这里用状态经过时间触发受击，便于对照两次录制的同一帧。动作文件、镜头和状态切换都留在场景内。

```powershell
python scenes/afterlight/review/pico_preview.py
cargo run --release --locked -p citadel-studio -- --scene afterlight --assets target/pico-preview/assets --camera scenes/afterlight/cameras/pico-preview.json --npcs 1 --hour 20.65 --width 1920 --height 1080 --rays hardware --record-video captures/Pico-Preview.mp4 --fps 60 --seconds 7 --validate-resources
```

重点看第 1 秒的单手叠加、第 3.1 秒的打断和第 5 秒起的恢复。此处移动通过 Mover 固定步执行，预览姿态由显示更新阶段的状态机计算。编码帧率固定，不能当作实时渲染帧率。

## 用完整动画图测试走跑与动作打断

[完整演示](../../scenes/afterlight/review/pico_showcase.py) 在另一份独立资产里增加一个跑步片段。它用刚体段的实际长度解两节腿，支撑期让脚以根速度向后运动，腾空期用三次曲线回摆。成对的脚位置、速度和未来轨迹一起写入动作库。加载器将它和三个上身片段链接进同一副骨架。

[场景控制器](../../scenes/afterlight/src/dispatch/review.rs) 仅在副本包含 `dispatch/review.json` 时接管第一名配送员。它给 Mover 方向、步行速度和冲刺意图。意图变化时提前发起一次现有的动作匹配，保持所有候选库开放。匹配器自行从 `rest`、`street`、`rush` 中选姿势。其他角色的行为和默认场景不变。

| 观察时刻 | 观察内容 |
| --- | --- |
| 起步后 | `FollowMover` 用碰撞修正后的运动轨迹更新底图。上身挥手时行走仍然推进。 |
| 第 187 到 207 步 | 挥手向防护过渡。防护尚未完全接管，脚本触发受击，惯性混合从当时的合成姿态继续。这里没有子弹或刚体撞击。 |
| 第 242 到 317 步 | 恢复防护，随后停止上身层，淡回持续运行的步态。 |
| 第 355、457、535 步 | 依次发出冲刺、步行和停止意图。观察数据库变化、速度和脚步能否同步，停下后再次挥手。 |

每个模拟步在图执行前输出一条 `PICO` 记录，包含步号、上个姿态的步号、脚底位置、实际位移、动作库、姿势索引、局部旋转和混合层。录制时可在两种帧率下比较同一个步号，显示帧号无需相同。意图按每个输入帧第一步采样，所以比较跨帧率录制时，要让意图变化发生在两边都能收到输入的步号上。上身指令直接按固定步触发，不受这个限制。

### 从干净工作目录复录

在仓库根目录运行下面两条命令。需准备本地 Afterlight 运行资产、具备硬件光追的 Vulkan 设备和带 libass、libx264 的 FFmpeg。脚本默认从 PATH 找 FFmpeg，也接受 `--ffmpeg` 指向可执行文件的绝对路径。中文字幕使用微软雅黑。

```powershell
cargo build --release --locked -p citadel-studio
python -B scenes/afterlight/review/pico_record.py
```

[录制脚本](../../scenes/afterlight/review/pico_record.py) 将副本放在 `target/pico-showcase/assets`。它在 30 fps 下记录脚底位置，平滑跟拍镜头，再用 60 fps 录制 1080p 画面。两次均运行 11 秒。它对比每条模拟步记录，检查支撑、回执、动作库顺序和打断时的权重，再生成以下文件。

- `captures/Pico-Showcase-Clean.mp4` 是引擎直接录制的无字幕画面。
- `captures/Pico-Showcase.mp4` 给同一段视频加上动作名称、顶部混合层的权重、数据库名称、速度和模拟步号。百分比表示当前层权重，不能当成片段播放进度。
- `target/pico-showcase/scout.log` 和 `capture.log` 记录两次运行。用 `--labels-only` 复用日志和无字幕视频重新生成标注。修改过场景或动作后请完整复录，并用新的 `--work` 指定空目录。可通过 `--output` 分开保存各版视频。

`STEP` 标明录制这帧时接纳的模拟步。稳定的 60 fps 录制恰好每帧一个固定步，插值系数为零，屏幕显示前一个端点。第一帧没有可用的上一姿态，会直接显示第一次求值结果。因此可以在 `STEP 0207` 读到防护的权重，在 `STEP 0208` 看见新动作。对比的是角色模拟，两个分辨率的光照和抗锯齿历史不要求逐像素相同。

## 可复现检查

准备好 Vulkan 和场景导出资产后，固定时刻和镜头。先用 [花箱地砖](../../scenes/afterlight/cameras/neon-floor.json) 排除角色干扰，再用 [送货员镜头](../../scenes/afterlight/cameras/courier.json) 检查脚底和外壳。[树冠镜头](../../scenes/afterlight/cameras/canopy.json) 适合观察植被层级，[跨城镜头](../../scenes/afterlight/cameras/cross-city.json) 适合观察预取和卸载。不要把不同机位的耗时差当成单个开关的成本。

```powershell
cargo run --release --locked -p citadel-studio -- --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --npcs 0 --benchmark 120
cargo test --release --locked -p citadel-studio afterlight_ -- --ignored --nocapture --test-threads=1
```

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

## 验证

三个场景测试能把问题分开。

- [树冠与高空覆盖](../../apps/citadel-studio/src/capture/tests.rs#L693) 检查登高时能否增加远处树木的渲染覆盖，同时控制模拟范围。
- [街灯卸载与重建](../../apps/citadel-studio/src/capture/tests.rs#L960) 检查打包街区离开并返回后，局部灯具能否正确退役和重建。
- [派送动作](../../apps/citadel-studio/src/capture/tests/dispatch.rs#L8) 检查行走、折返、支撑、脚踝轨迹和足锁漂移。脚底稳定而外壳不同步时，优先检查部件挂接和姿态来源。

只修改拓扑缓存或动画循环时，可先跑不需要完整场景的测试。

```powershell
cargo test --locked -p engine-render-core cluster_templates
cargo test --locked -p engine-uaf authored_cycles
```
