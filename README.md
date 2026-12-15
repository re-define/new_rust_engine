# New Rust Engine

这是一个用 Rust 2024 和 Vulkan 1.3 实现的实时渲染引擎。工作区包含 23 个包，程序入口是 [Citadel Studio](apps/citadel-studio/src/main.rs)。引擎通过场景清单创建世界，既可以在 Windows 窗口中交互运行，也可以离屏测量 GPU、检查闪烁或录制视频。

## 从哪里读起

| 目标 | 入口 |
| --- | --- |
| 搞清场景、World ECS、渲染 ECS 和 RHI 如何协作 | [架构与一帧的生命周期](docs/architecture.md) |
| 从零学习角色动作和碰撞 | [动画基础与手算](docs/animation-basics.md) · [物理基础与实验](docs/physics-basics.md) |
| 跟着虚幻源码理解角色如何跑动、落地和受击 | [AnimBP、UAF 和动作匹配](docs/unreal-animation.md) · [Chaos 与骨骼物理](docs/unreal-physics.md) |
| 追踪本引擎的角色和世界数据 | [动画运行时](docs/animation-runtime.md) · [物理与查询](docs/physics.md) · [流式加载](docs/streaming.md) · [内存分布](docs/memory-layout.md) |
| 定位 GPU 分配、回收和预算告警 | [GPU 内存与逐帧报告](docs/gpu-memory.md) · [后续基础设施](docs/infrastructure.md) |
| 角色落地和受击何时进入动画，查询延迟多大 | [动画和物理同步](docs/animation-physics-sync.md) · [平台](docs/animation-physics-sync.md#实验平台从脚下移开)和[受击](docs/animation-physics-sync.md#实验持续接触会不会重复触发受击)实验 · [虚幻源码对照](docs/animation-physics-sync.md#虚幻引擎如何处理同一个问题) |
| 评估 ECS 架构和时间管理 | [学习路线与 ECS 评审](docs/ecs-review.md) · [统一引擎时钟](docs/engine-time.md) · [复测与数据](docs/measurements/README.md) |
| 创建单人场景并追踪运行结果 | [从一份新清单追踪角色](docs/scenes.md#从一份新清单追踪角色) |
| 找到某个模块的职责、接口、源码和测试 | [24 个包的运行手册](docs/modules.md) |
| 排查角色、分区、画面问题或队列耗时 | [开发与故障排查](docs/operations.md) |
| 看当前瓶颈、测量条件和下一步验证方案 | [引擎实测与改进顺序](docs/engineering-review.md) |

## 在 Windows 上运行

需要 Rust 和 Cargo、MSVC 构建工具、支持 Vulkan 1.3 的显卡及驱动，以及能生成 SPIR-V 1.6 的 Slang 编译器。设备还需满足[设备初始化代码](crates/engine-rhi-vulkan/src/device.rs)请求的特性，例如缓冲区设备地址、描述符索引和时间线信号量。交互视口使用 gpui 和 Win32。离屏渲染也需要 Vulkan 设备。

在仓库根目录打开 PowerShell。如果 `slangc` 不在 PATH 中，把 `$env:SLANGC` 设为它的完整路径。构建脚本会编译着色器。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --list-scenes
& $studio --scene highpass
```

默认场景为 Highpass，默认内部渲染尺寸为 1280×720。第一次加载可能需要生成缓存。场景名、目录和 `scene.json` 文件路径都可以传给 `--scene`。使用 `--help` 查看完整参数。

| 操作 | 输入 |
| --- | --- |
| 转动视角、平移 | 左键或右键拖动、中键拖动 |
| 水平移动、升降 | W A S D、E 或空格上升、Q 或 Ctrl 下降 |
| 改变飞行速度 | 滚轮调速，Shift 临时加速 |
| 切换巡游 | F 或 Tab |
| 暂停或恢复模拟，自由镜头仍可移动 | P |
| 推进一个 60 Hz 模拟步并保持暂停 | N |

## 从场景到 GPU

场景向 **World ECS** 注册实体、分区及系统。编译器根据顺序约束和资源读写计算依赖，批量推进物理查询、角色移动与动画，最后提取不可变快照。**渲染 ECS** 按列读取网格、材质、姿态和灯光，维护跨帧资源池，把可替换的渲染系统展开为 GPU 系统。RDG 编译资源访问，生成 Vulkan 批次、屏障和队列等待。

```powershell
& $studio --scene highpass --npcs 500 --system-graphs target/graphs --graph-frame 12
Invoke-Item .\target\graphs\systems.html
```

打开本地页面可从 World 系统查看到渲染系统、存活的 GPU 工作和实际 RHI 队列。相同目录的 `world.json` 和 `render.json` 可供工具读取。见[系统图与扩展接口](docs/system-graphs.md)和[重构前后实测](docs/dual-ecs-benchmark.md)。

## Traversal 动作与流送训练场

[操作与测量](docs/traversal.md) · [播放往返录像](docs/media/switchyard.mp4) · [查询与刚体交接](docs/animation-physics-sync.md)

```powershell
cargo run --locked --release -p citadel-studio -- --scene traversal
```

启动后自动跑完全程。按 R 回到起点手动控制，T 重新演示。WASD 移动，Shift 加速，X 冲刺，C 或 Ctrl 滑铲，空格起跳，空中再按一次二段跳。对准橙色栏杆或青色平台持续向前，角色会自行选择翻过或攀上。拖动鼠标旋转，滚轮调距，P 暂停，N 单步。

沿跑道向前约 98 米后从侧道返回。路面和碰撞跟随分区加载。两段不同尺寸的障碍共用一套物理探测、选片、根运动、Motion Warping、胶囊扫掠与全身 IK 流程。

## Greenreach 河谷巡游

[Greenreach](docs/modules/scene-greenreach.md) 用 384 名移动角色、两类树冠、蕨类、河谷和石桥展示流送。按 F 可跟随镜头从桥面升至 156 米。`World proxies` 统计世界格，`Static blocks` 统计独立渲染层。两者分开后，即使玩法格数量不动，高处仍会看到更多树。普通索引 Mesh 与 CLOD 都支持原始页、聚合表示和共享材质。

```powershell
& $studio --scene greenreach
& $studio --scene greenreach --benchmark 600
& $studio --scene greenreach --shadows vsm --benchmark 600
& $studio --scene greenreach --npcs 1000 --width 1920 --height 1080 --benchmark 600
```

## Highpass 可靠性场景

镜头沿石路穿过三个障碍、林地与拱门，再返回起点。默认创建 36 名角色。F 切换巡游。查看[运行报告](docs/highpass.md)、[全部模块运行手册](docs/modules.md)和[角色移动](docs/mover.md)。

```powershell
& $studio --scene highpass --npcs 1
& $studio --scene highpass --npcs 240 --benchmark 300 --gpu-overlap
cargo test --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture
```

## 选择渲染系统

默认启用按重要性采样的直接光和双反弹漫反射 GI。支持 NV 簇加速结构及 KHR Ray Query 的设备会自动使用实验性光追阴影。其他设备使用 VSM 和屏幕空间追踪。可以在同一场景中切换算法，详见[实现范围与替换接口](docs/rendering.md)。

```powershell
& $studio --scene highpass --shadows auto --direct mega --gi gi12 --particles fireflies --pcg scatter
& $studio --scene highpass --shadows vsm --direct clustered --gi ibl --particles off --pcg off
& $studio --scene highpass --pcg grid --particles snow --benchmark 120 --gpu-profile target/snow.csv
```

## 常用命令

以下命令沿用上面的 `$studio`。每次运行选择一种模式。

```powershell
New-Item -ItemType Directory -Force -Path target/measurements
& $studio --scene highpass --benchmark 120 --gpu-profile target/measurements/passes.csv
& $studio --scene highpass --benchmark 120 --trace target/measurements/frame.json --trace-stride 4 --resource-report target/measurements/resources.json
& $studio --scene greenreach --npcs 384 --shadows vsm --benchmark 600 --width 1280 --height 720 --stream-report target/measurements/coverage.csv
& $studio --scene highpass --benchmark 120 --width 1920 --height 1080
& $studio --scene highpass --flicker-audit target/measurements/flicker
& $studio --scene highpass --record-video target/measurements/tour.mp4 --seconds 5 --fps 30
& $studio --scene highpass --bake-dags
```

`--cook-cells <新目录>` 导出可加载的[分区包](docs/scenes.md#二进制分区)，其中 `.wcell` 保存玩法分层数据，`static.rpack` 保存独立静态目录和可按需读取的 HLOD 网格。`--assets` 指定资源根，`--npcs 0` 可关闭人群。内部尺寸至少 16×16，MP4 的宽高还需为偶数。视频默认 30 秒、每秒 30 帧。省略场景运行 `--bake-dags` 会处理全部已发现场景。

## 开发导航

- [模块运行手册](docs/modules.md) 列出全部工作区包、依赖方向和源码入口。
- [世界分区与渲染流送](docs/streaming.md) 说明三种独立决策、四个模拟域、HLOD、普通网格和 GPU Scene 静态块。[实测与复现](docs/partition-validation.md)给出覆盖变化、端到端性能和压力测试。
- [基础设施](docs/infrastructure.md) 说明如何在 Perfetto 里追踪一帧、检查共享异步 IO 与资源生命周期。
- [场景与模拟](docs/scenes.md) 说明场景包、分区流送、物理和动画如何协作。
- [世界分区与 ECS](docs/world-ecs.md) 给出批量组件、变更游标、系统依赖、帧阶段、渲染快照与多中心模拟策略。历史测量见 [P0 到 P3 对照](docs/highpass-p03.md) 与 [P4、P5 角色和分区实测](docs/highpass-p45.md)。
- [UAF 动画运行时](docs/uaf.md) 说明 UE 源码对照、姿态图编译、分层混合、批量调度和性能验证。
- [NDAG 剔除与阴影](docs/ndag-culling.md) 说明实例层级、两阶段遮挡、蒙皮包围体、多视图队列和实机对照。
- [渲染与排查](docs/rendering.md) 说明几何页、阴影页、纹理页、Pass 耗时和队列依赖。
- [资源目录与署名](assets/README.md) 区分源资源和可重建缓存。
- [开发与验证](CONTRIBUTING.md) 提供测试、验证层和压力测试命令。
