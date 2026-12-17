# citadel-studio · 用同一个程序交互、抓帧、剖析和验证

[模块索引](../modules.md) · [包清单](../../apps/citadel-studio/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [运行和诊断](../operations.md) · [场景构建](scene-afterlight.md)

Studio 是把场景、配置和运行方式接起来的可执行程序。同一条街道可以在交互窗口中漫游，在固定镜头下抓一张图，也可以重复运行并导出队列时序。理解差异的关键在于**谁推进时间、相机在哪里、什么时候等待以及拿回哪一帧**。

## 先选最适合问题的入口

以下命令从仓库根目录执行。构建得到的可执行文件可以反复使用。除列出场景和帮助等入口外，下面的渲染示例需要可用的 Vulkan 设备和配套场景资产。

```powershell
cargo build --release --locked -p citadel-studio
$studio = ".\target\release\citadel-studio.exe"
& $studio --list-scenes
& $studio --help
```

| 想回答的问题 | 入口 | 看什么结果 |
| --- | --- | --- |
| 能否实际控制镜头和查看实体 | 不指定模式 | 交互窗口、分区检查器和 GPU 面板 |
| 这张表面应当长什么样 | `--shots` | 独立视点预热后的 PNG 和是否等到稳定 |
| 原地不动为何还闪 | `--flicker-audit` | 同机位连续帧与亮度反转热图 |
| 工作是否真的上了异步计算 | `--system-graphs` | 同一帧的 World、渲染系统、GPU 计划和真实批次 |
| 一段路线何时变慢 | `--benchmark` | 固定采样长度的吞吐和可选逐帧报告 |
| 哪次流送造成画面变化 | `--record-video` 配合 `--stream-report` | 视频帧号、亮度变化和放置增减 |

## 程序怎样找到场景和后端

[main](../../apps/citadel-studio/src/main.rs#L19) 先让 [Options::parse](../../apps/citadel-studio/src/cli.rs#L102) 处理模式、尺寸、输出和开关组合。无效的模式组合、参数越界或互相覆盖的报告路径应尽早报错。[场景目录](../../apps/citadel-studio/src/packages.rs#L24) 注册构建器，按名称、场景目录或清单路径解析。资产根可用 `--assets` 覆盖。`--list-scenes` 能确认发现清单，实际的模型加载与设备初始化还在后面。

[替换镜头](../../apps/citadel-studio/src/main.rs#L53) 只改变当前运行使用的轨迹。未指定人数时从清单取得默认值。[构造引擎配置](../../apps/citadel-studio/src/packages.rs#L73) 汇总输出尺寸、派生资源目录、渲染选项、Trace、资源校验和重建工厂，再交给 [运行时](engine-runtime.md)。`--hour` 固定天空时刻，角色和列车仍可随游戏时间移动。

上层只组装请求。`--aa taa` 使用原生路径，`--aa dlaa` 请求原分辨率的外部重建，`--aa dlss` 请求超分，`--denoise rr` 选择光线重建并沿用相应质量选择。[组合测试](../../apps/citadel-studio/src/cli.rs#L669) 覆盖参数顺序。请求、设备协商结果和这一帧实际执行的算法要分别看。若外部能力未就绪，见 [NGX 接入](render-ngx.md) 和 [图像重建](../lighting/reconstruction.md)。

## 一个场景，两种帧循环

[交互入口](../../apps/citadel-studio/src/interactive.rs#L21) 在主线程建立 [窗口](engine-ui.md)，游戏线程等待有效的视口句柄。每轮读命令和输入、更新镜头与场景时钟，调用 `step_frame` 并允许渲染继续在后台推进。关闭窗口后通知游戏线程并等待退出。这里适合验证实时操作。

[load_offscreen](../../apps/citadel-studio/src/packages.rs#L86) 走无交换链入口。[prime_view](../../apps/citadel-studio/src/camera.rs#L11) 按起始视点和镜头覆盖同步准备 World。[make_camera](../../apps/citadel-studio/src/camera.rs#L35) 将镜头、天体帧与投影抖动组成相机快照。GPU 几何和纹理页仍需要通过后续帧反馈，因此首次可渲染并不等于细节已经稳定。

## 用固定机位找出闪烁来自哪一层

```powershell
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --npcs 0 --shots target/guide-shot --at 0
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --hour 20.65 --npcs 0 --flicker-audit target/guide-audit
```

[静帧预热](../../apps/citadel-studio/src/capture.rs#L26) 在切换机位时标记相机切换，保持游戏时间不前进，等待几何读取和上传、纹理上传、静态块过渡连续安静，并尽量落在完整抖动周期上。达到预热上限仍会输出，看到 `capped` 需要查流送是否一直有工作。单张稳定图无法证明时间上没有闪烁。

[闪烁审计](../../apps/citadel-studio/src/capture.rs#L106) 先处理场景声明的检查机位，再围绕首个机位做四组对照。下表中的抖动指投影采样偏移，镜头位置保持固定。

| 对照组 | 预热 → 采集 | 能隔离的因素 |
| --- | --- | --- |
| `held_no_jitter` | 不抖动 → 不抖动，游戏时间冻结 | 仍在更新的随机采样、历史或资源 |
| `held_jitter` | 不抖动 → 抖动，游戏时间冻结 | 刚开启抖动时的历史适应 |
| `steady_jitter` | 抖动 → 抖动，游戏时间冻结 | 已经积累历史后仍随采样变化的画面 |
| `steady_motion` | 抖动 → 抖动，游戏时间前进 | 动态物体、风和场景更新带来的附加变化 |

[热图算法](../../apps/citadel-studio/src/capture/audit.rs#L52) 逐像素比较相邻帧亮度。连续两次变化方向相反时，取两次幅度中较小的值，再保留整段里的峰值。一次单调淡入不会单独触发该指标，移动高光经过同一个像素却可能触发。纯色相变化也可能被亮度指标漏掉。定位热点后再按 [复现与定位](../lighting/validation.md) 做单项开关对照。

[热图旁的可见性记录](../../apps/citadel-studio/src/capture/audit.rs#L122) 保存每个峰值超过 8/255 的像素在**峰值所在连续三帧**的记录。打开 `visibility_steady_jitter.csv`，按 `x,y` 分组看 `luma`、`geometry`、`reverse_z` 与 `view_depth_m`。重建分辨率不同时还要看 `input_x,input_y`，这是输出中心映到的输入位置，不能把它当成完整的重建滤波核。绘制列表每帧都会重新压紧，槽号不适合跟踪物体。强跳变阈值为 22/255，几何类型改变只能提供线索，同一类型内也可能换表面。

想看微三角形的负载，单独运行 `--benchmark 360 --raster-audit`。它会切换到带计数的着色器。[覆盖与深度统计](../ndag-culling.md#队列和光栅分流)用于选检查方向，正式计时恢复普通变体。

## 用系统图确认谁生产、谁等待

```powershell
& $studio --scene afterlight --system-graphs target/guide-graphs --graph-frame 12
```

[抓图入口](../../apps/citadel-studio/src/graphs.rs#L13) 固定在相机路径起点，推进到指定帧。目标帧前先排空在途工作，开启系统图和重叠模式时间戳，之后再等对应的 GPU 记录。`--graph-frame` 指定推进多少帧，不能用它跳到巡游路线的同序号画面。

先打开 `systems.html` 看依赖。`world.json` 解释场景和 World 系统次序。`render.json` 同时给出渲染逻辑、GPU 工作、计划批次、实际 RHI 记录和内存。[一致性检查](../../apps/citadel-studio/src/graphs.rs#L104) 按计划编号核对实际队列和等待边。单独的传输提交没有对应的 RDG 批次编号。详见 [系统图读法](../system-graphs.md)。

## 用基准和录像回答不同问题

```powershell
& $studio --scene afterlight --benchmark 120 --gpu-profile target/guide-gpu.csv --gpu-overlap --gpu-memory-report target/guide-memory.csv
& $studio --scene afterlight --camera scenes/afterlight/cameras/neon-floor.json --record-video target/guide-clip.mp4 --seconds 2 --fps 30 --stream-report target/guide-stream.csv
```

[基准循环](../../apps/citadel-studio/src/benchmark.rs#L34) 先预热并排空，正式采样才计入报告。相机沿路线按总帧数归一化取样。改变帧数也会改变相邻视点的间距，比较剔除或流送时两边应相同。交互式流水会返回上一帧的统计，基准跳过开头的预热回复，结束时取回最后一帧，避免首尾错位。

[GPU 报告](../../apps/citadel-studio/src/gpu_report.rs) 记录队列与工作区间。[内存报告](../../apps/citadel-studio/src/memory_report.rs) 能独立使用，按自身帧号与队列记录关联。`--gpu-budget-mib` 用于观测压力判定，不会改变物理显存容量。[流送报告](../../apps/citadel-studio/src/stream_report.rs) 每帧比较放置、表示与实体变化，扫描本身要消耗 CPU 时间。测基础吞吐时另跑一轮关闭详细报告的基准。

[录像](../../apps/citadel-studio/src/capture.rs#L254) 使用离线固定帧率输入，等待对应帧的 RGBA 回读，[编码器](../../apps/citadel-studio/src/video.rs#L51) 转换为视频帧并封装 H.264 MP4。用视频报告中从零开始的帧号关联画面与流送变化。回读和编码增加耗时，视频播放速度由目标帧率决定。用文件生成速度推断交互帧率会产生偏差。

## 怎样更新资产和打包

[派生资源烘焙](../../apps/citadel-studio/src/bake.rs#L17) 从实际加载到的网格出发，准备簇光追拓扑，按内容去重符合条件的层级几何并处理贴图。`--bake-dags` 省略场景选择时会遍历发现的场景。[区块导出](../../crates/engine-runtime/src/scene.rs#L308) 则把 World 区块、静态渲染归档和场景清单写入新目录。重新打开时将目录传给 `--scene`，保留配套资产根。两条流程分别见 [资产手册](engine-assets.md) 与 [场景制作](../scenes.md)。

核对缓存代价时，读本轮 `assets/baked_dag/mesh_costs.csv`。每个活跃 NDAG 只登记一次。根页和流送页分别统计，`file_bytes` 包括目录等文件开销，`decoded_page_bytes` 记录还原后的页数据。候选父级的选择和拒绝统计会写进头部，热缓存也可检查。`--bake-dags` 还逐块检查已存在的 VTEX 并重建坏缓存。控制台的磁盘目录总计可能包含多个版本。

需要查跨线程等待时加 `--trace`。要核对资源是否还被在途帧引用，可用 `--resource-report`。[退出与导出](../../apps/citadel-studio/src/main.rs#L124) 在模式执行结束后写报告，结合退出状态、资源校验和 Trace 丢弃计数判断本次结果能否用于诊断。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-ui](engine-ui.md)、[engine-world](engine-world.md)、[render-ngx](render-ngx.md)、[scene-afterlight](scene-afterlight.md) |
| 仅测试时依赖 | [engine-mover](engine-mover.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |

## 验证

[参数校验测试](../../apps/citadel-studio/src/cli.rs#L580) 不需要打开窗口。[场景集成测试](../../apps/citadel-studio/src/capture/tests.rs) 依赖 GPU 与场景资产，默认跳过的用例必须显式运行。串行运行减少同一设备上不同测试的互相干扰。

```powershell
cargo test --locked -p citadel-studio
cargo test --release --locked -p citadel-studio -- --ignored --test-threads=1
```

对比两次运行时保留场景、相机、时刻、人数、尺寸、采样长度、实际重建后端和报告模式。需要复核画面时同时保留原帧，避免只凭汇总数字推测原因。
