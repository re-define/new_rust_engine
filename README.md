# New Rust Engine

Rust 2024 与 Vulkan 1.3 实时引擎，包含 23 个工作区包。入口是 [Citadel Studio](apps/citadel-studio/src/main.rs)。当前场景 **Afterlight · 潮汐港** 由 Blender 建模，引擎导入、烘焙、流送和渲染。

![潮汐港街景，Vulkan 离屏实拍](captures/afterlight/market.png)

[文档入口](docs/README.md) · [一帧的生命周期](docs/architecture.md) · [按包查手册](docs/modules.md) · [光照原理](docs/lighting/README.md) · [模块边界](docs/module-boundaries.md) · [开发与验证](CONTRIBUTING.md)

| 夜间屋顶 | 汐见食堂 | 水上花园 |
| --- | --- | --- |
| ![龙形天线](captures/afterlight/longmen.png) | ![餐厅吧台](captures/afterlight/shio.png) | ![金鲤与亭子](captures/afterlight/garden.png) |

## 在 Windows 上运行

需要 Rust 和 Cargo、MSVC 构建工具、支持 Vulkan 1.3 的显卡及驱动，以及能生成 SPIR-V 1.6 的 Slang 编译器。设备还需满足[设备初始化代码](crates/engine-rhi-vulkan/src/device.rs)请求的特性，例如缓冲区设备地址、描述符索引和时间线信号量。交互视口使用 gpui 和 Win32。离屏渲染也需要 Vulkan 设备。

在仓库根目录打开 PowerShell。如果 `slangc` 不在 PATH 中，把 `$env:SLANGC` 设为它的完整路径。构建脚本会编译着色器。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --list-scenes
& $studio --scene afterlight
```

默认打开 Afterlight，内部渲染尺寸 1280×720，48 名派送机器人。默认跟随场景巡游，按 F 切换到自由镜头。如果希望把离线准备与运行分开，可以在启动场景前执行 `& $studio --scene afterlight --bake-dags` 预生成几何、HLOD、光追拓扑和虚拟纹理缓存。场景名、目录和 `scene.json` 都能传给 `--scene`。使用 `--help` 查看完整参数。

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

打开页面，选同一帧的一项 World 写入，找出它在哪一阶段进入快照。再沿渲染资源的读写找到生产者和消费者，最后看实际批次在哪个队列等待。页面旁的 `world.json` 和 `render.json` 可供工具读取。详见[系统图与扩展接口](docs/system-graphs.md)。

## 在潮汐港做一次可复现的观察

用同一条巡游路线分别打开和关闭 NDAG 的分层遮挡判断。先看主视图提交的三角形怎样变化，再用单独一次带时间戳的运行定位节省或增加的工作。开关保留视锥、层级细化、几何流送和普通网格。

```powershell
& $studio --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz all
& $studio --scene afterlight --hour 20.65 --benchmark 120 --dag-hiz none
& $studio --scene afterlight --hour 20.65 --benchmark 120 --gpu-profile target/passes.csv --gpu-overlap
```

- 从[资产清单](assets/afterlight/inventory.csv)到[分区与 HLOD](docs/streaming.md)，同一个模型能放置许多次。读[剔除流程](docs/ndag-culling.md)时，分开看全城放置、当前驻留、候选和实际提交。
- 调整 `--npcs`，对照 `Agent sets` 中的活动人数，观察[模拟范围和画面覆盖](docs/world-ecs.md)怎样分别变化。
- 要复核切换位置和成本，按[潮汐港实验](docs/afterlight.md)固定镜头、时间和硬件条件。想改变内容可从[场景源码](scenes/afterlight/)、[制作资产](assets/README.md)和[场景装配](docs/scenes.md)入手。

## 选择渲染系统

默认用固定预算的局部直接光、屏幕探针间接光、混合反射和透射、分信号降噪与自动曝光。体积雾和云层默认关闭。设备支持 NV 簇加速结构和硬件射线查询时，默认优先用硬件寻找次级交点，随后仍可回投到屏幕读取光照。其他设备可用主光 VSM 和屏幕空间追踪。详见[后端选择与回退](docs/lighting/frame.md)。

直接光和 GI 各自管理时空复用。[MegaLights](docs/lighting/direct.md)用屏幕块可见性引导选灯，[屏幕探针](docs/lighting/gather.md)在方向与像素两层分开使用历史。可用 `--gi irradiance` 验证硬件光追辐照度场。`--reflection-resampling on` 只影响反射的候选选择。

```powershell
& $studio --scene afterlight --shadows auto --direct mega --gi gi12 --particles fireflies --pcg scatter
& $studio --scene afterlight --rays hardware --shadows mega --local-shadows mega --light-samples 4
& $studio --scene afterlight --shadows vsm --direct clustered --gi ibl --particles off --pcg off
& $studio --scene afterlight --pcg grid --particles snow --benchmark 120 --gpu-profile target/snow.csv
```

默认构建使用原生 TAA。可选的 [DLSS 与光线重建](docs/lighting/reconstruction.md) 通过独立提供者接入。按[提供者指南](docs/modules/render-ngx.md)安装 SDK 后用 `cargo build --release --locked -p citadel-studio --features dlss` 编译，再选 `--aa dlaa`、`--aa dlss` 或 `--aa dlss --denoise rr`。原生分辨率 RR 只需 `--denoise rr`。未接入帧生成。

## 抓帧和排查

```powershell
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --shots target/stills
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --flicker-audit target/flicker
& $studio --scene afterlight --record-video target/tour.mp4 --stream-report target/tour.csv --seconds 2 --fps 30
```

单张图适合检查材质与遮挡。固定镜头连续抓帧可以分离时域变化。沿路线录制视频时，用同一帧的流送表区分几何替换和光照波动。见 [Studio 运行方式](docs/modules/citadel-studio.md)、[故障排查](docs/operations.md)和[光照验证](docs/lighting/validation.md)。

需要导出世界时，`--cook-cells <新目录>` 生成[二进制分区](docs/scenes.md#二进制分区)。`.wcell` 保存玩法数据，`static.rpack` 保存独立静态目录和可按需读取的 HLOD 网格。其余选项可用 `& $studio --help` 查询。
