# Traversal · Switchyard 动作与流送训练场

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](afterlight.md)。

[首页](../README.md) · [播放全程录像](media/switchyard.mp4) · [动作链路](mover.md) · [查询与模拟](animation-physics-sync.md) · 场景源码（`15b50f0:scenes/traversal`）

从起点沿主跑道前进约 98 m，绕开挡墙进入室外段，最后从侧道跑回。用同一个角色可以观察自动翻过、翻上平台、滑铲、二段跳、冲刺和跨分区重载。

| 翻过橙色栏杆，落到另一侧 | 攀上青色平台，落在台面 |
| --- | --- |
| ![角色右掌撑住栏杆并越过](media/vault.jpg) | ![角色踩上室外平台](media/mantle.jpg) |

## 启动和接管

```powershell
cargo build --release --locked -p citadel-studio
$studio = ".\target\release\citadel-studio.exe"
& $studio --scene traversal
```

启动即演示。第一次建议先看完整路线，再按 `R` 回到起点。对准橙色栏杆保持前进，进入探测距离后会自动翻过。面向青色平台继续走，角色会攀上台面。主动按跳跃会优先跳起。

| 输入 | 结果 |
| --- | --- |
| `WASD` 或方向键 | 接管角色，按镜头水平方向移动 |
| `Shift` | 按住加速，手动速度从 2.7 提高到 5.1 m/s |
| `Space` | 跳跃，离地后松开再按进行二段跳 |
| `C` 或 `Ctrl` | 移动中滑铲。低顶下会维持矮胶囊，离开后再站立 |
| `X` | 地面冲刺，速度 12.5 m/s，持续 0.20 s，冷却 0.85 s |
| 鼠标拖动、滚轮 | 围绕角色观察、调整跟拍距离 |
| `R` / `T` | 回起点手动操作 / 回起点重新演示 |
| `F` 或 `Tab` | 切换角色镜头和自由相机。切换时清空按键状态 |
| `P` / `N` | 暂停或继续 / 暂停并推进一个固定步 |

如果用自由相机把镜头拉远，仍由受控角色决定训练场的流送中心。先切回跟拍再操控角色。其他场景未注册 `SceneControls` 时保留原有的自由相机和巡游方式。

跟拍时，TraversalCamera（`15b50f0:scenes/traversal/src/view.rs`） 在 `LateTransform` 用 `MoverComponent::display_pose(alpha)` 取得和渲染角色相同的脚底位置。Studio 打开 `use_scene_camera` 后，[快照提取](../crates/engine-runtime/src/runtime/frame.rs) 会在计算视图矩阵和运动向量历史前读回本帧镜头。自由相机、切回跟拍的过渡以及外部指定镜头保留调用者给定的视角。流送预测单独比较连续两帧的早期输入，避免用不同阶段的镜头估算速度。

## 如何走完全程

中心线沿世界 +Z，Y 向上。以下为场景布置值，障碍的 Z 是中心，门架标出整个覆盖范围。进障碍的时刻会随速度和输入变化。

| 位置 | 看什么 | 手动操作 |
| --- | --- | --- |
| 5.5 m | 橙栏高 0.86、厚 0.46 m | 正对前进，观察手掌支撑和栏后落地 |
| 12.3 m | 青台高 1.17、深 3.60 m | 继续前进，角色先抬身再把脚放上台面，走到末端自然下落 |
| 19.8～22.6 m | 黄门下方净高 1.16 m | 到入口前约 1.5 m 滑铲，仍可调整方向。站姿应被挡住 |
| 28 m | 红栏高 1.54、厚 0.46 m | 它超过薄栏自动翻越上限。助跑，在栏前约 2.6 m 起跳，约 0.3 s 后第二跳 |
| 32.6～39 m | 冲刺区和高 2.8 m 的停止墙 | 落地后按 X，检查冲刺不能穿墙。沿墙一侧绕行回到中线 |
| 60 m 与 73 m | 室外栏杆高 0.96 m，平台高 1.33 m | 加速进入，比较第二组动作的收腿和起身节奏 |
| 98 m 折返 | 起点碰撞已卸载，视觉覆盖单独计算 | 在 X 约 −4.6 m 的侧道向 −Z 返回，检查碰撞恢复和画面连续性 |

演示控制器（`15b50f0:scenes/traversal/src/pilot.rs`） 指定行进方向、速度、滑铲、两次跳跃和冲刺输入。它没有给两道栏杆或两座平台下发片段名、翻越指令或终点。手动和演示使用同一条[探测、选片、根运动、扭曲、碰撞和全身 IK 链路](mover.md#一次自动翻越)。

## 场景和引擎各管什么

| 位置 | 工作 |
| --- | --- |
| scene.json（`15b50f0:scenes/traversal/scene.json`） 与 lib.rs（`15b50f0:scenes/traversal/src/lib.rs`） | 默认一名 Courier，配置分区、天空和相机，绑定受控实体 |
| course.rs（`15b50f0:scenes/traversal/src/course.rs`） | 组装地面、栏杆、平台、门架和空间标识，写入分区蓝图。路面和对应碰撞随区块释放，没有永久地面托底 |
| pilot.rs（`15b50f0:scenes/traversal/src/pilot.rs`） | 产生 `AgentMotion`。只给受控角色发送键鼠或演示意图 |
| view.rs（`15b50f0:scenes/traversal/src/view.rs`） | `LateTransform` 阶段跟拍，球扫掠限制镜头距离，提供操作提示与当前动作名 |
| [Studio](../apps/citadel-studio/src/interactive.rs) 与 [SceneControls](../crates/engine-runtime/src/controls.rs) | 收集输入，分发到活动镜头或控制对象。暂停保留短按，失焦释放按键 |
| [World 系统图](../crates/engine-runtime/src/runtime/graph.rs) | 装配分区，发布同步查询，运行 Mover 与 UAF，更新角色和骨骼查询，异步提交刚体模拟并提取渲染快照 |

scene-traversal（`15b50f0:scenes/traversal/Cargo.toml`） 由 [Studio](modules/citadel-studio.md) 注册。直接依赖 [scene-shared](archive/scene-shared.md)、[engine-core](modules/engine-core.md)、[engine-assets](modules/engine-assets.md)、[engine-world](modules/engine-world.md)、[engine-runtime](modules/engine-runtime.md)、[engine-physics](modules/engine-physics.md)、[engine-mover](modules/engine-mover.md) 和 [engine-uaf](modules/engine-uaf.md)。

## 两种验证方式

### 录像看动作和镜头

[仓库视频](media/switchyard.mp4) 为 1280×720、60 FPS、39.6 秒，共 2376 帧，取自引擎输出的 1920×1080 原片。大约第 2 秒看翻过，第 3～4 秒看攀上，第 6～7 秒看滑铲，第 8～10 秒看二段跳和冲刺，第 19 秒看第二座平台，第 25 秒开始折返。

```powershell
& $studio --scene traversal --width 1920 --height 1080 --fps 60 --seconds 39.6 --record-video captures/traversal/switchyard.mp4
```

离屏录像启用同步分区流送，先预热，再逐帧回读编码。录像体现动作连续性和实际渲染结果。60 FPS 是输出采样率，实时性能和异步读盘需要另外测量。

### 文件分区测试看生命周期

```powershell
cargo test --locked -p engine-physics -p engine-mover -p engine-uaf -p engine-runtime
cargo test --locked -p citadel-studio traversal_ -- --ignored --test-threads=1 --nocapture
```

第二条需 Vulkan。[测试源码](../apps/citadel-studio/src/capture/tests.rs) 包含三条独立回归。

1. `traversal_course_uses_current_collision_and_distinct_actions` 按 30 Hz 跑完室内动作，检查 11 个状态、平台高度、不能穿过停止墙、每帧脚底和头部探针、手动跳跃与滑铲冲刺输入。设置 `CITADEL_TRAVERSAL_FRAMES` 为绝对目录可每四帧保存一张图片。
2. `traversal_streams_binary_cells_and_restores_the_start_on_return` 导出 20 个 `.wcell` 和 969 行静态放置，再从临时包重开。24 Hz 提交时每帧交替跑 2、3 个固定步，验证移动末步、旁侧地板、高度、查询代理、根运动和相机距离。远端确认起点碰撞卸载并在回程核对新代次。另用 10 Hz 跑到远端再重启，检查起点能重新站稳。
3. `traversal_run_has_continuous_hips_and_same_frame_follow` 以 60、120、144 FPS 重放全程，检查跑动髋部位移、接触与受击、落地、当前帧跟拍视角和屏幕位移。物理固定为 60 Hz，后两组会出现没有物理步的显示帧。

也可导出自己的文件分区包。`--cook-cells` 的目标应为新目录。

```powershell
& $studio --scene traversal --cook-cells target/switchyard-cooked
& $studio --scene target/switchyard-cooked
& $studio --scene target/switchyard-cooked --width 1280 --height 720 --benchmark 2376
& $studio --scene traversal --system-graphs target/switchyard-graphs --graph-frame 12
```

## 本机测量

### 角色连续性

以前在约 20.25 s 的高台上，Mover 还在匀速跑，手肘却会撞地，髋部在相邻帧前后跳 18 cm。修复前的 60 FPS 重放中，状态为 `Run` 且相邻帧髋部前后偏移变化超过 14 cm 的情况有 146 次。同步[运动学质心](physics.md)后，三组均为零。下表是接入 UAF 节点更新和实际姿态历史后的复测，最大位移计入所有方向的正常跑动起伏。此前版本分别为 8.96、4.28、3.54 cm。更新过程中发现滑铲结束切回跑动时，冻结的低姿态和目标髋部高度差会使固定时长的混合在 60 FPS 下达到 15.25 cm。现在按[髋部位移和速度预算](uaf.md#播放规则和运动边界)决定最短过渡时间。三档重新通过 14 cm 的原始连续性断言。

| 输出 FPS | 总帧数 | 跑动帧最大髋部位移 | 接触记录 / 受击帧 / 落地次数 | 跑动 / 冲刺最大水平帧差 |
| ---: | ---: | ---: | ---: | ---: |
| 60 | 2376 | 9.96 cm | 9 / 0 / 7 | 1.116 / 0.654 px |
| 120 | 4752 | 5.00 cm | 7 / 0 / 7 | 0.573 / 0.429 px |
| 144 | 5702 | 4.20 cm | 8 / 0 / 7 | 0.471 / 0.276 px |

离屏测试用 640×360 渲染。水平帧差取 0.92～1.67 s 匀速跑、9.85～9.95 s 冲刺两个窗口，用本帧最终镜头将显示脚点投影到 1080p，去除 TAA 抖动后统计相邻帧横坐标变化的最大值。该指标包含跟拍镜头本身的运镜。全程动作里没有外物主动撞击角色。[反弹测试](../crates/engine-physics/src/rapier_backend.rs)和[来向测试](../crates/engine-runtime/src/runtime/physics.rs)另行验证真实撞击能传到角色。

### 分区与接触

在 RTX 5070 上另用 Release 对导出的分区包跑了一次 2376 帧基准。1280×720、无像素回读，四个流送工作线程，异步准备 159 个块次，结束时等待队列为零。单人场景游戏线程均值 0.08 ms，查询维护均值 0.005 ms，P95 为 0.007 ms。该跑道几何简单，较重场景的成本见 [Highpass 与 Greenreach 对照](measurements/README.md#实验七同步查询的游戏线程开销)。

24 Hz 文件往返中，实体格宽 12 m，活动、预取和远景基础半径为 22、34、56 m。渲染树按 10 / 20 / 40 m 独立组织，视线前方额外覆盖 96 m。一次回放的起点状态为 `ActiveSim → LoadedDormant → ProxyOnly → Unloaded → LoadedDormant → ActiveSim`，返回可以直接进入详细层。最远 Z 为 97.99 m，加载与卸载各 32 次，准备 52 行，迁移 68 次。翻过与攀上各两次。

| 实测顶面高 / 厚度 | 进入速度 | 选中片段 | 结果 |
| --- | --- | --- | --- |
| 0.860 / 0.460 m | 3.25 m/s | `vault` | 翻到栏后 |
| 1.170 / 3.596 m | 3.25 m/s | `mantle` | 站上室内台面 |
| 0.960 / 0.469 m | 5.20 m/s | `vault_fast` | 快速翻过 |
| 1.330 / 3.398 m | 5.20 m/s | `mantle_high` | 攀上较高台面 |

接触窗权重至少 0.999 时，记录求解前后的最大距离。单位是毫米。前后分别取最大值，未必来自同一帧。

| 参考点 | 完全锁定帧数 | IK 前 | IK 后 |
| --- | ---: | ---: | ---: |
| 右掌 | 21 | 378.45 | 0.15 |
| 左掌 | 16 | 277.44 | 0.13 |
| 右脚 | 7 | 55.92 | < 0.01 |
| 左脚 | 4 | 175.38 | 0.06 |

测试要求四个参考点都曾进入完全锁定，最大误差小于 5 mm。数值只衡量骨架上的掌底和鞋底参考点，不能代表所有网格顶点，也不覆盖接触淡入、淡出时的距离。另按同一次求解的肩部目标对齐异步返回的肘部位置，0.28 m 物理骨段的最大长度误差约 0.056 mm。

导出第 12 帧的系统图可见 `query_frame = 12`、`query_step = 12`，`simulation_frame = 11`、`simulation_step = 11`。新碰撞、运动学平台和形变后的角色胶囊按本帧阶段同步，普通动态刚体用最近一次完成的求解位置。参见[平台移开实验](animation-physics-sync.md#实验平台从脚下移开)。
