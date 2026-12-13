# citadel-studio · 程序入口、交互与离屏验证

[运行手册索引](../modules.md) · [包清单](../../apps/citadel-studio/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`main.rs` 接收启动参数。`cli.rs` 在创建 Vulkan 设备之前检查模式、尺寸和参数组合。Studio 是工作区的组装入口，注册场景构建器，决定运行交互视口、系统图导出、基准、审计、视频还是烘焙。

## 执行顺序

1. `packages::catalog` 链接 Highpass。按名称、目录或 scene.json 路径解析清单。`--list-scenes` 只读取清单。`StudioRun` 提供尺寸、NPC 数量和渲染设置，场景再覆盖本身的流送配置。
2. 交互路径建立 UI 与游戏线程的桥接，处理输入、切换巡游并驱动相机。离屏路径通过 `load_offscreen` 创建无交换链运行时，仍需要 Vulkan 和当前后端支持的设备能力。
3. 基准逐帧采样镜头并汇总 CPU 阶段、动画状态、页表和 GPU 批次。`gpu_report.rs` 导出时间戳结果，重叠模式用于分析实际提交。帧数决定相机路径采样密度。`Named scene systems` 记录场景命名系统的整批调度和命令提交耗时，`World cache` 记录静态实例复用量和分区积压。`RenderWorld` 记录计时区间内页的新建、更新、退役总数，每帧平均共享页数和最后一帧保留页数。参见[交替基准](../dual-ecs-benchmark.md)。
4. 闪烁审计在固定机位预热后采集 16 帧并输出热力图。视频路径先等待流送趋稳，再以设定帧率回读并编码。烘焙路径只处理发现的场景使用的派生资源。

## 导出与诊断

`--cook-cells` 加载场景并导出分区来源，操作步骤见[生成二进制分区](../scenes.md)。`Agent sets` 依次输出全速、降频、后台、休眠、复查、冷启动和后台调用的每帧均值。`World streaming` 记录工作线程数、等待请求峰值、构建行峰值和上限、隐藏构建总行数以及帧末仍在构建的帧数。结合 `World cache` 中的待完成数检查摄像机高速移动后的积压。见[验证数据](../highpass-p45.md)。

## 导出系统依赖

`--system-graphs <目录>` 默认固定起始机位并模拟到第 12 帧。`--graph-frame` 指定目标帧。导出前清空在飞工作，只为目标帧采集重叠模式的队列时间戳和逻辑图。程序核对世界、渲染及 GPU 帧号，生成 `world.json`、`render.json` 和独立的 `systems.html`。网页可离线查看依赖、裁剪和实际 RHI 等待。捕获会引入同步开销，吞吐测试另跑。详见[查看与筛选](../system-graphs.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-ui](engine-ui.md)、[scene-highpass](scene-highpass.md)、[scene-shared](scene-shared.md) |
| 上层使用者 | 应用入口或独立调用方 |

[main.rs](../../apps/citadel-studio/src/main.rs) · [cli.rs](../../apps/citadel-studio/src/cli.rs) · [packages.rs](../../apps/citadel-studio/src/packages.rs) · [interactive.rs](../../apps/citadel-studio/src/interactive.rs) · [graphs.rs](../../apps/citadel-studio/src/graphs.rs) · [graphs.html](../../apps/citadel-studio/src/graphs.html) · [benchmark.rs](../../apps/citadel-studio/src/benchmark.rs) · [gpu_report.rs](../../apps/citadel-studio/src/gpu_report.rs) · [capture.rs](../../apps/citadel-studio/src/capture.rs) · [capture/tests.rs](../../apps/citadel-studio/src/capture/tests.rs) · [camera.rs](../../apps/citadel-studio/src/camera.rs) · [video.rs](../../apps/citadel-studio/src/video.rs) · [bake.rs](../../apps/citadel-studio/src/bake.rs)

## 排查和验证

基准吞吐不含录制编码成本。比较测试时固定分辨率、驱动、阴影后端、缓存状态和采样长度。切换模式后检查实际选中的算法和设备特性。

先运行 `--list-scenes` 确认只发现 Highpass，再执行清单测试及 `cargo test --locked -p citadel-studio -- --ignored --test-threads=1`。五项硬件测试覆盖 GI、场景生命周期、VSM 独立重试及恢复、资源热替换以及投影缓存身份。

`--flicker-audit <目录>` 先采集场景定义的镜头，再用首个机位运行两个对照组。两组都以零时间步运行，预热 32 帧、采集 16 帧。`held_no_jitter` 关闭投影抖动，`held_jitter` 使用 8 帧 Halton 序列。查看同一机位的热图和连续两帧截图，区分静止采样噪声、边缘抖动与模拟运动。该指标没有运动补偿。

```powershell
cargo test --locked -p citadel-studio
```
