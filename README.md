# New Rust Engine

Rust 2024 与 Vulkan 1.3 实时引擎，包含 23 个工作区包。入口是 [Citadel Studio](apps/citadel-studio/src/main.rs)。当前场景 **Afterlight · 潮汐港** 由 Blender 建模，引擎导入、烘焙、流送和渲染。

![潮汐港街景，Vulkan 离屏实拍](captures/afterlight/market.png)

[运行与指标](docs/afterlight.md) · [制作资产](assets/README.md) · [场景源码](scenes/afterlight/) · [光照手册](docs/lighting/README.md) · [架构](docs/architecture.md) · [全部模块](docs/modules.md)

| 夜间屋顶 | 汐见食堂 | 水上花园 |
| --- | --- | --- |
| ![龙形天线](captures/afterlight/longmen.png) | ![餐厅吧台](captures/afterlight/shio.png) | ![金鲤与亭子](captures/afterlight/garden.png) |

## 从哪里读起

| 目标 | 入口 |
| --- | --- |
| 搞清场景、World ECS、渲染 ECS 和 RHI 如何协作 | [架构与一帧的生命周期](docs/architecture.md) |
| 从零学习角色动作和碰撞 | [动画基础与手算](docs/animation-basics.md) · [物理基础与实验](docs/physics-basics.md) |
| 跟着虚幻源码理解角色如何跑动、落地和受击 | [AnimBP、UAF 和动作匹配](docs/unreal-animation.md) · [Chaos 与骨骼物理](docs/unreal-physics.md) |
| 追踪本引擎的角色和世界数据 | [动画运行时](docs/animation-runtime.md) · [物理与查询](docs/physics.md) · [流式加载](docs/streaming.md) · [内存分布](docs/memory-layout.md) |
| 定位 GPU 分配、回收和预算告警 | [GPU 内存与逐帧报告](docs/gpu-memory.md) · [后续基础设施](docs/infrastructure.md) |
| 角色落地和受击何时进入动画，查询延迟多大 | [动画和物理同步](docs/animation-physics-sync.md) · [平台](docs/animation-physics-sync.md#实验平台从脚下移开)和[受击](docs/animation-physics-sync.md#实验持续接触会不会重复触发受击)实验 · [虚幻源码对照](docs/animation-physics-sync.md#虚幻引擎如何处理同一个问题) |
| 看哪些模块还相互依赖，核对清理前后的实际帧图 | [依赖、扩展与验证](docs/module-boundaries.md) |
| 从一块地砖理解光照，与虚幻逐步对照 | [看同机位的四张实拍](docs/lighting/README.md) · [MegaLights 与 Lumen 差异](docs/lighting/comparison.md) · [虚幻源码索引](docs/lighting/sources.md) |
| 评估 ECS 架构和时间管理 | [学习路线与 ECS 评审](docs/ecs-review.md) · [统一引擎时钟](docs/engine-time.md) · [复测与数据](docs/measurements/README.md) |
| 创建单人场景并追踪运行结果 | [从一份新清单追踪角色](docs/scenes.md#从一份新清单追踪角色) |
| 找到某个模块的职责、接口、源码和测试 | [23 个包的运行手册](docs/modules.md) |
| 排查角色、分区、画面问题或队列耗时 | [开发与故障排查](docs/operations.md) |
| 看当前场景的剔除、流送与 GPU 成本 | [Afterlight 实测与复现](docs/afterlight.md) |
| 了解选灯、概率分布和蓄水池复用 | [局部直接光](docs/lighting/direct.md) · [采样与 ReSTIR](docs/lighting/sampling.md) · [探针与方向](docs/lighting/probes.md) |
| 从几何交点追到间接光、反射与曝光 | [光如何传递](docs/lighting/transport.md) · [GPU 执行图](docs/lighting/passes.md) · [定位闪烁](docs/lighting/validation.md) |
| 比较 TAA、DLAA、DLSS 和光线重建 | [输入、流程与同机位回放](docs/lighting/reconstruction.md) · [可替换提供者](docs/modules/render-ngx.md) |

## 在 Windows 上运行

需要 Rust 和 Cargo、MSVC 构建工具、支持 Vulkan 1.3 的显卡及驱动，以及能生成 SPIR-V 1.6 的 Slang 编译器。设备还需满足[设备初始化代码](crates/engine-rhi-vulkan/src/device.rs)请求的特性，例如缓冲区设备地址、描述符索引和时间线信号量。交互视口使用 gpui 和 Win32。离屏渲染也需要 Vulkan 设备。

在仓库根目录打开 PowerShell。如果 `slangc` 不在 PATH 中，把 `$env:SLANGC` 设为它的完整路径。构建脚本会编译着色器。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --list-scenes
& $studio --bake-dags
& $studio --scene afterlight
```

默认打开 Afterlight，内部渲染尺寸 1280×720，48 名派送机器人。按 F 进入百秒巡游。首次运行可先执行 `--bake-dags` 预生成几何、HLOD、光追拓扑和虚拟纹理缓存。场景名、目录和 `scene.json` 都能传给 `--scene`。使用 `--help` 查看完整参数。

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
& $studio --scene afterlight --system-graphs target/graphs --graph-frame 12
Invoke-Item .\target\graphs\systems.html
```

打开本地页面可从 World 系统查看到渲染系统、存活的 GPU 工作和实际 RHI 队列。相同目录的 `world.json` 和 `render.json` 可供工具读取。见[系统图与扩展接口](docs/system-graphs.md)和[早期双 ECS 对照](docs/dual-ecs-benchmark.md)。

## 用高面数资产验证剔除

[84 个模型](assets/afterlight/inventory.csv)在 Blender 中共 4,748,726 个三角形。城中有 13,992 盏局部灯，默认 48 名邮差时，按全城放置展开共 1,442,905,830 个源三角形。每帧开销看 `GPU candidates`、`Main submitted`、体素砖数及各队列耗时。灯具总量、驻留数、提交数和每像素采样数也需要分开统计。

```powershell
& $studio --scene afterlight --hour 20.65 --width 1920 --height 1080 --benchmark 1200 --dag-hiz all
& $studio --scene afterlight --hour 20.65 --width 1920 --height 1080 --benchmark 1200 --dag-hiz none
& $studio --scene afterlight --hour 15.6 --shadows vsm --benchmark 1200 --gpu-profile target/day.csv --gpu-overlap
```

`--dag-hiz none` 关闭 NDAG 的分层深度遮挡判断，保留视锥、层级细化、几何流送和普通网格。`--npcs 0` 移除邮差，`--npcs 1150` 加载全城路线。引擎根据场景范围激活模拟，观察 `Agent sets` 可得实际活动数。测试设计和逐轮数据见 [巡游报告](docs/afterlight.md)。

在 RTX 5070 的 1080p 默认夜景巡游里，开启 NDAG Hi-Z 后，主视图三角形提交量从每帧 2,626 万降至 1,490 万。相同条件的四轮交错测试，平均吞吐由 134.10 提高到 146.95 FPS。详见[分层剔除](docs/afterlight.md#哪一级遮挡最有用)、[切换连续性](docs/afterlight.md#切换连续性)和[同一时段比较阴影](docs/afterlight.md#同一时段比较阴影)。

有支持簇光追的 NVIDIA 显卡和 Python 时，可按[本地查看页](docs/afterlight.md#本地查看页)重新录制。页面支持逐帧查看 HLOD、循环检查最明显的过渡，并拖动比较 7 对 VSM 和 MegaGeometry 原图。

## 选择渲染系统

默认用固定预算的局部直接光、屏幕探针间接光、混合反射和透射、分信号降噪与自动曝光。体积雾和云层默认关闭。设备支持 NV 簇加速结构和硬件射线查询时，默认优先用硬件寻找次级交点，随后仍可回投到屏幕读取光照。其他设备可用主光 VSM 和屏幕空间追踪。详见[后端选择与回退](docs/lighting/frame.md)。

[各路开关](docs/rendering.md#切换光照阴影粒子和-pcg)控制不同问题。比如只想让局部灯和探针尝试[蓄水池重采样](docs/lighting/sampling.md)，用 `--restir di,gi`。这些附加重采样默认关闭。

```powershell
& $studio --scene afterlight --shadows auto --direct mega --gi gi12 --particles fireflies --pcg scatter
& $studio --scene afterlight --rays hardware --shadows mega --local-shadows mega --light-samples 4
& $studio --scene afterlight --shadows vsm --direct clustered --gi ibl --particles off --pcg off
& $studio --scene afterlight --pcg grid --particles snow --benchmark 120 --gpu-profile target/snow.csv
```

默认构建使用原生 TAA。可选的 [DLSS 与光线重建](docs/lighting/reconstruction.md) 通过独立提供者接入。按[提供者指南](docs/modules/render-ngx.md)安装 SDK 后用 `cargo build --release --locked -p citadel-studio --features dlss` 编译，再选 `--aa dlaa`、`--aa dlss` 或 `--aa dlss --denoise rr`。原生分辨率 RR 只需 `--denoise rr`。未接入帧生成。

## 常用命令

以下命令沿用上面的 `$studio`。每次运行选择一种模式。

```powershell
New-Item -ItemType Directory -Force -Path target/measurements
& $studio --scene afterlight --benchmark 120 --gpu-profile target/measurements/passes.csv
& $studio --scene afterlight --benchmark 120 --trace target/measurements/frame.json --trace-stride 4 --resource-report target/measurements/resources.json
& $studio --scene afterlight --hour 20.65 --benchmark 1200 --width 1920 --height 1080 --stream-report target/measurements/coverage.csv
& $studio --scene afterlight --benchmark 120 --width 1920 --height 1080
& $studio --scene afterlight --flicker-audit target/measurements/flicker
& $studio --scene afterlight --record-video target/measurements/tour.mp4 --stream-report target/measurements/tour.csv --hour 20.65 --width 1920 --height 1080 --seconds 100 --fps 30
& $studio --scene afterlight --shots target/measurements/stills --hour 20.65 --at 0 --at 0.17 --at 0.657 --at 0.89
& $studio --camera scenes/afterlight/cameras/canopy.json --hour 11.65
& $studio --camera scenes/afterlight/cameras/courier.json --hour 20.65
& $studio --camera scenes/afterlight/cameras/cross-city.json --npcs 1150 --benchmark 600 --stream-report target/measurements/cross.csv
```

`--cook-cells <新目录>` 导出可加载的[分区包](docs/scenes.md#二进制分区)，其中 `.wcell` 保存玩法分层数据，`static.rpack` 保存独立静态目录和可按需读取的 HLOD 网格。`--assets` 指定资源根，`--npcs 0` 可关闭人群。内部尺寸至少 16×16，MP4 的宽高还需为偶数。视频默认 30 秒、每秒 30 帧。省略场景运行 `--bake-dags` 会处理全部已发现场景。

## 开发导航

- [模块运行手册](docs/modules.md) 列出全部工作区包、依赖方向和源码入口。
- [世界分区与渲染流送](docs/streaming.md) 说明三种独立决策、四个模拟域、HLOD、普通网格和 GPU Scene 静态块。[实测与复现](docs/afterlight.md)给出覆盖变化、端到端性能和压力测试。
- [基础设施](docs/infrastructure.md) 说明如何在 Perfetto 里追踪一帧、检查共享异步 IO 与资源生命周期。
- [场景与模拟](docs/scenes.md) 说明场景包、分区流送、物理和动画如何协作。
- [世界分区与 ECS](docs/world-ecs.md) 给出批量组件、变更游标、系统依赖、帧阶段、渲染快照与多中心模拟策略。历史测量见 [P0 到 P3 对照](docs/highpass-p03.md) 与 [P4、P5 角色和分区实测](docs/highpass-p45.md)。
- [UAF 动画运行时](docs/uaf.md) 说明 UE 源码对照、姿态图编译、分层混合、批量调度和性能验证。
- [NDAG 剔除与阴影](docs/ndag-culling.md) 说明实例层级、两阶段遮挡、蒙皮包围体、多视图队列和实机对照。
- [渲染架构与排查](docs/rendering.md)说明几何、纹理、阴影页、Pass 耗时和队列依赖。[光照手册](docs/lighting/README.md)从可见表面讲到最终显示，解释[交点怎么求光](docs/lighting/hit-lighting.md)、[世界表面缓存](docs/lighting/world-cache.md)和[空间方向缓存](docs/lighting/radiance-cache.md)分别解决什么问题。
- [资源目录与署名](assets/README.md) 区分源资源和可重建缓存。
- [开发与验证](CONTRIBUTING.md) 提供测试、验证层和压力测试命令。
