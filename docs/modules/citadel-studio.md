# citadel-studio · 程序入口、交互与离屏验证

[运行手册索引](../modules.md) · [包清单](../../apps/citadel-studio/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`main.rs` 接收启动参数。`cli.rs` 在创建 Vulkan 设备之前检查模式、尺寸和参数组合。Studio 是工作区的组装入口，注册场景构建器，决定运行交互视口、系统图导出、基准、审计、视频还是烘焙。

## 执行顺序

1. `packages::catalog` 注册 Afterlight。支持按名称、目录或 `scene.json` 路径解析清单。`--list-scenes` 只读清单。`--camera` 可在一次运行中替换并校验巡游路径，保持场景、资源和导出文件不变。`StudioRun` 提供尺寸、NPC 数量和渲染设置。
2. 交互路径建立 UI 与游戏线程的桥接，处理输入、切换巡游并驱动相机。离屏路径通过 `load_offscreen` 创建无交换链运行时，仍需要 Vulkan 和当前后端支持的设备能力。
3. 基准逐帧采样镜头并汇总 CPU 阶段、动画状态、页表和 GPU 批次。`gpu_report.rs` 导出时间戳结果，重叠模式用于分析实际提交。帧数决定相机路径采样密度。`Named scene systems` 记录场景命名系统的整批调度和命令提交耗时，`World cache` 记录静态实例复用量和分区积压。`RenderWorld` 记录计时区间内页的新建、更新、退役总数，每帧平均共享页数和最后一帧保留页数。参见[交替基准](../dual-ecs-benchmark.md)。
4. 闪烁审计在固定机位预热后采集 16 帧并输出热力图。视频路径先等待流送趋稳，再以设定帧率回读并编码。烘焙路径只处理发现的场景使用的派生资源。

## 导出与诊断

`--gpu-memory-report <csv>` 可在基准中独立采集显存，或与 `--gpu-profile <另一个文件>` 按帧关联。`--gpu-budget-mib` 只用于测试诊断阈值。`--system-graphs` 会同时输出录帧分类与清空后的具名分配清单。见[命令与字段](../gpu-memory.md)和[报表实现](../../apps/citadel-studio/src/memory_report.rs)。

`--cook-cells` 导出[文件格与静态目录](../scenes.md#二进制分区)。`Agent sets` 包含角色调度档位、复查、冷启动、后台调用和各域工作量。`World proxies` 仅记录实体格，`World streaming` 记录读取与构建进展。`Static blocks` 单独报告原始与聚合页、行复用、预热和切换。每个 IO 消费者报告完成、取消和积压。

[覆盖诊断](../../apps/citadel-studio/src/stream_report.rs)的 `--stream-report <csv>` 配合基准模式记录每帧静态逻辑变化。`--trace <json>` 可按 `--trace-stride` 采样。`--validate-resources` 启用生命周期校验，`--resource-report <json>` 还导出结果。不同输出使用独立路径。见[测量与限制](../partition-validation.md)。

## 导出系统依赖

`--system-graphs <目录>` 默认固定起始机位并模拟到第 12 帧。`--graph-frame` 指定目标帧。导出前清空在飞工作，只为目标帧采集重叠模式的队列时间戳和逻辑图。程序核对世界、渲染及 GPU 帧号，生成 `world.json`、`render.json` 和独立的 `systems.html`。网页可离线查看依赖、裁剪和实际 RHI 等待。捕获会引入同步开销，吞吐测试另跑。详见[查看与筛选](../system-graphs.md)。

## 选择入口和输出

| 目标 | 模式 | 核对点 |
| --- | --- | --- |
| 排除清单问题 | `--list-scenes` | 发现构建器与清单不意味着 GPU 初始化和资源加载成功 |
| 查跨线程依赖 | `--system-graphs` | 对齐 `world.json` 和 `render.json` 的帧号、尺寸、场景及人数 |
| 查帧率或队列 | `--benchmark` | 关闭采样测吞吐，再加 `--gpu-profile` 定位区间。`--gpu-overlap` 保留正常重叠 |
| 查画面变化 | `--flicker-audit` | 对比冻结和运动镜头，观察同机位帧及热图，保留光照和抖动设置 |
| 复现新旧分区 | `--cook-cells` | 在新目录导出，再把该目录传给 `--scene`。核对区块、实体和阴影反馈 |

[场景解析](../../apps/citadel-studio/src/packages.rs)接受场景目录名、路径或清单文件。排查同名场景时传明确路径。`--assets` 影响源资源和 `baked_dag` 缓存根目录。要分清是否读取了外部实体描述和是否命中了几何缓存，这两者可以独立变化。

## 选择图像重建后端

[命令行](../../apps/citadel-studio/src/cli.rs) 将 `--aa`、`--denoise`、`--dlss-quality` 解析为通用模式和质量等级。[装配](../../apps/citadel-studio/src/packages.rs) 注入后端工厂。`--system-graphs` 在 `metadata.reconstruction` 保存实际输入与输出尺寸、提供者和计数。`--benchmark` 排除预热后检查每帧是否完成录制。`--flicker-audit` 区分无抖动、开始抖动、稳定抖动和模拟持续推进。见[重建方式](../lighting/reconstruction.md)与[固定镜头回归](../lighting/validation.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-ui](engine-ui.md)、[engine-world](engine-world.md)、[render-ngx](render-ngx.md)、[scene-afterlight](scene-afterlight.md)、[engine-mover](engine-mover.md)（仅测试）、[engine-rhi-vulkan](engine-rhi-vulkan.md)（仅测试） |
| 上层使用者 | 无工作区上层使用者 |

[main.rs](../../apps/citadel-studio/src/main.rs) · [cli.rs](../../apps/citadel-studio/src/cli.rs) · [packages.rs](../../apps/citadel-studio/src/packages.rs) · [interactive.rs](../../apps/citadel-studio/src/interactive.rs) · [graphs.rs](../../apps/citadel-studio/src/graphs.rs) · [graphs.html](../../apps/citadel-studio/src/graphs.html) · [benchmark.rs](../../apps/citadel-studio/src/benchmark.rs) · [gpu_report.rs](../../apps/citadel-studio/src/gpu_report.rs) · [capture.rs](../../apps/citadel-studio/src/capture.rs) · [capture/tests.rs](../../apps/citadel-studio/src/capture/tests.rs) · [camera.rs](../../apps/citadel-studio/src/camera.rs) · [video.rs](../../apps/citadel-studio/src/video.rs) · [bake.rs](../../apps/citadel-studio/src/bake.rs)

## 排查和验证

基准吞吐不含录制编码成本。比较测试时固定分辨率、驱动、阴影后端、缓存状态和采样长度。切换模式后检查实际选中的算法和设备特性。

运行 `--list-scenes` 应当只看到 Afterlight。`cargo test --release --locked -p citadel-studio -- --ignored --test-threads=1` 顺序执行 Vulkan 集成测试，覆盖资源跟踪、灯表容量、区块重载、几何队列、GI、VSM、HLOD 往返、引擎时钟和[配送员运动](../../apps/citadel-studio/src/capture/tests/dispatch.rs)。

`--flicker-audit <目录>` 先采集场景定义的镜头，再用首个机位运行两个对照组。两组都以零时间步运行，预热 32 帧、采集 16 帧。`held_no_jitter` 关闭投影抖动，`held_jitter` 使用 8 帧 Halton 序列。查看同一机位的热图和连续两帧截图，区分静止采样噪声、边缘抖动与模拟运动。该指标没有运动补偿。

```powershell
cargo test --locked -p citadel-studio
```
