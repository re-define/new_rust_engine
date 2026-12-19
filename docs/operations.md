# 引擎开发与故障排查

[启动与操作](../README.md) · [架构与数据归属](architecture.md) · [按包查接口](modules.md) · [性能样本与优先级](engineering-review.md)

遇到问题先保存复现条件，再缩小到最早出现错误的阶段。下面的 PowerShell 命令在仓库根目录执行，离屏路径也需要可用的 Vulkan 设备。`$out` 每次指向新目录，便于保留上次捕获和避免复用旧分区。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$out = Join-Path 'target' ('review-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $out | Out-Null
git rev-parse HEAD
& $studio --list-scenes
& $studio --scene afterlight --npcs 1 --benchmark 120
```

先保留 Git 版本和本地改动、显卡与驱动、分辨率、场景或外部分区目录、人数、阴影模式、渲染开关、缓存冷热、镜头和测量帧数。`--shadows auto` 在不同设备上可以走不同路径。对比算法时记录实际路径。

## 快速分流

| 问题 | 首次检查 | 下一步 |
| --- | --- | --- |
| 程序找不到场景 | `--list-scenes`、`scene.json` 的 `builder`、工作目录 | [清单与构建器](scenes.md)，再检查源资源目录与缓存权限 |
| 游戏状态正常，画面缺件 | 实体或静态块、可见标记、GPU 实例槽、聚合回退 | [流送和资源](#流送和资源) |
| 角色不动、掉落或抖动 | 活动集合、支撑格、查询来源、脚底位置 | [角色与刚体](#角色与刚体) |
| 改了组件却延迟生效 | 系统阶段、命令提交、提取时间 | [核对系统图](#核对系统图) |
| 材质发白、闪点、残影 | 固定机位对照、直接光与 GI 分离 | [图像质量](#图像质量) |
| FPS 下降 | 先比较未采样吞吐，再检查 CPU 分项和 GPU 区间 | [性能与回归](#性能与回归) |

## 核对系统图

```powershell
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --shadows auto --system-graphs "$out/auto" --graph-frame 12
& $studio --scene afterlight --npcs 48 --width 1920 --height 1080 --shadows vsm --system-graphs "$out/vsm" --graph-frame 12
$world = Get-Content "$out/auto/world.json" -Raw -Encoding UTF8 | ConvertFrom-Json
$render = Get-Content "$out/auto/render.json" -Raw -Encoding UTF8 | ConvertFrom-Json
$world.metadata.frame_index -eq $render.frame_index
$world.nodes | Sort-Object level | Format-Table name,level,batch,queue,detail
$render.systems.nodes | Where-Object { $_.skipped } | Select-Object name,group
$render.gpu.nodes | Where-Object { $_.name -match 'Shadow|Direct|Gi|WorldCache|Radiance' } |
    Format-Table name,queue,batch,skipped
$render.rhi | Select-Object index,queue,family,valid_bits,duration_ms
```

1. 确认帧号一致。`WorldSystemGraph` 内置 27 个节点（17 个引擎任务 + 10 个 ECS 阶段屏障），`world.nodes` 的数组顺序保留注册信息，顺序约束要看 `edges`、`level` 和 `batch`。`next_frame` 表示跨帧结果（`PhysicsSimulation -> PhysicsReceive`），不能当成本帧环。
2. 在 `systems.html` 搜索目标节点。若它没有运行，先看选择的后端和 `skipped`。若它已执行，继续查 `gpu.nodes` 是否产生了工作、是否被裁剪，以及目标间接列表是否为空。
3. 查看 `batches` 的成员和等待边，再比 `rhi` 的实际提交。`VisibilityGeometryPass1` 是 GPU 工作名，`HardwareRaster` 是注册的渲染系统名。不能假设二者一一同名。RDG 瞬态图像的物理显存别名由编译器按生命周期区间自动打包，排查显存节省时看 `transient_heap_saved_bytes`，不再有固定别名堆名称。
4. 要插入一个系统，先选能读到正确版本输入的最早阶段，声明读写及必要顺序，重新导图确认消费者的边。参考 [World 与渲染扩展示例](system-graphs.md)。

## 流送和资源

先用 `--benchmark 300 --gpu-memory-report target/memory.csv` 区分三种情况。`geom_resident_bytes` 增长表示更多几何槽被使用，`local_bytes` 增长表示设备本地申请增加，`block_capacity_bytes` 增长表示分配器保留了更多块，`transient_heap_saved_bytes` 反映 RDG 动态瞬态区间别名自动节省的显存。若只看到驱动用量变化，先核对 `heap_sample_frame`。见[统计口径与核账流程](gpu-memory.md)。

```powershell
& $studio --scene afterlight --cook-cells "$out/cells"
& $studio --scene "$out/cells" --width 641 --height 359 --shadows auto --benchmark 60 --validate-resources --resource-report "$out/resources-ray.json"
& $studio --scene "$out/cells" --width 641 --height 359 --shadows vsm --benchmark 300 --stream-report "$out/coverage.csv" --trace "$out/timeline.json" --validate-resources --resource-report "$out/resources-vsm.json"
& $studio --scene afterlight --bake-dags
cargo test --locked -p engine-world
cargo test --release --locked -p citadel-studio afterlight_ -- --ignored --test-threads=1 --nocapture
```

| 第一个异常信号 | 数据属于谁 | 调查方向 |
| --- | --- | --- |
| 高处仍然空旷 | 空间选择 | 检查清单里的海拔扩展、预测方向、距离上限及退出缓冲。`World proxies` 只统计实体格，纯视觉行看 `Static blocks` |
| 半径已够，但某种道具始终消失 | 场景内容 | 查 `shared_entities`、显式替代层和 `static.rpack` 里的原始页。外部同坐标文件优先于内存蓝图 |
| 同一位置出现轮廓变化 | 表示选择 | [流送报告](streaming.md#诊断顺序)将进出视野的放置、实体重建、无简化合并与有简化切换分开统计。同步查看 `cold_aggregates` 和 `max_visible_error_px` |
| `peak reads`、`pending` 或未完成构建帧数上升 | 世界分区 | 分开看排队、读盘、解析、每帧行预算和整区发布。`pending` 是末帧读数，不表示中途没有等待 |
| 树或岩石可见但粗级保留很久 | 几何流送 | `prefetched` 是预测读取数。查 `GeomPages` 驻留、`ioPend`、淘汰和父子依赖。预读发出不代表已安装 |
| 轮廓正确但贴图模糊 | 虚拟贴图 | 先看 [VTEX 的请求和就绪队列](streaming.md#纹理和阴影各自的预算)，判断在等文件、上传还是物理槽。坏块检查 `InvalidTile` 并重新烘焙。已驻留再查 `MipBias`、`vt_failed_probes`、父级回退和颜色空间 |
| 细灯条随采样位置明暗交替 | 可见性与材质 | 固定镜头跑 `--flicker-audit`，把峰值帧与两侧的几何类型及深度对齐。若格栅和灯芯交替，检查[方向覆盖的配对和足迹](geometry-material-texture.md)，再排查光照历史 |
| 只缺阴影 | VSM 或光追 | VSM 查请求、脏页、重试、丢弃。光追查资产是否进入 TLAS、蒙皮和几何假设 |

[统一追踪与校验](infrastructure.md)可把 IO 等待、帧号和队列关联起来。先确认 `faults` 与丢弃计数，检查最后一次提交的时间线。测吞吐时单独再跑一次，关闭以上三种诊断输出。
[World 分区](modules/engine-world.md)、[几何与纹理驻留](modules/engine-render-core.md)和[阴影深度页](modules/render-shadow.md)有不同的所有者。不要只因为它们都叫“页”就同时调大预算。一次只改一个限制，保留触发前后的峰值、末帧值和同机位图像。

## 角色与刚体

`--camera scenes/afterlight/cameras/courier.json --npcs 1` 跟随第一名派送机器人。`--npcs 1150` 可展开全城巡行路径。观察 `Agent sets`、活动格和可见实例计数。支撑盒用于步行检查。自动翻越、攀上等测试场的历史操作见[旧版记录](traversal.md)。

1. **确认身份和就绪**。沿完整 `EntityId` 查控制器、活动集合、脚下格、支撑格和代理资产是否就绪。确认碰撞随本帧绑定进入 GT 同步 `QueryWorld` 查询树；重新绑定 Mover 胶囊体时检查是否保持直立朝向与自定义偏移。
2. **确认轨迹与 60 Hz 时基**。核对行为意图、`MoverSyncState`、当前模式与移动事件。把脚底转换为胶囊中心后再比较物理目标。刚体由异步物理线程积分，`RotationMotor` 在 `Phase::FixedSimulation` 以固定步推进并按 `alpha` 插值发布显示旋转，Mover 负责角色脚底。单步调试（`N` 键 / `TimeMode::SingleStep`）会同步回收物理结果并由 `single_step_consumed` 防止下帧重放瞬态冲量。
3. **确认反馈方向与物理骨骼对齐**。分别记录 `SceneQueries::stamp` 和 `PhysicsFeedback::stamp`。已知的环境目标可在本帧查询，接触冲量按骨骼归属汇总，来自最近完成的求解。对带 `BoneCollider` 的角色，异步帧由 `PhysicalPose` 使用 `prev_submitted_root` 将第 `N-1` 帧动态骨骼转回角色局部空间再混合到第 `N` 帧动画骨架。
4. **确认动画与缓存复用**。查看 `UAF`、`UAF VM`、动作状态、期望片段、骨架绑定（含 `RigConsumers::full_skeleton_actors` 的每角色全骨架需求）、屏幕高度滞回节拍与 `PosePublication` 显示调色板复用。确认 `PrePhysics::Execute` 已在并行 `evaluate_pose_jobs` 之前提交输入绑定；角色移动正常但动画停住时，先查图求值与姿态来源，再查实例和蒙皮上传。
5. **确认历史**。传送后检查前后显示姿态是否断开，正常换动作后检查是否仍有连续的历史。镜头移动导致整幅画面漂移时，优先检查相机参考原点。

```powershell
cargo test --locked -p engine-runtime -p engine-physics -p engine-mover -p engine-uaf
cargo test --release --locked -p citadel-studio afterlight_delivery_motion -- --ignored --nocapture
```

## 图像质量

```powershell
& $studio --scene afterlight --npcs 48 --hour 20.65 --flicker-audit "$out/market"
& $studio --scene afterlight --camera scenes/afterlight/cameras/canopy.json --hour 11.65 --particles off --shadows vsm --flicker-audit "$out/canopy"
cargo test --locked -p citadel-studio gi_history -- --ignored --nocapture
```

先用[四张同机位画面](lighting/README.md)判断问题属于倒影还是地砖底色。固定相机且角色仍活动时，再用[霓虹地砖回归](lighting/validation.md)检查实际模拟。冻结整个场景会漏掉遮挡体引发的历史重置。

先比较同一次捕获的 `held_no_jitter` 和 `held_jitter`，然后看运动镜头。冻结样本仍会改变随机采样。固定时刻、`--particles off --exposure fixed 0` 可以隔离相机增益和粒子运动。默认云和体积雾均关闭。按 `--direct clustered`、`--gi ibl`、`--reflections off`、`--transmission off` 分别做单变量对照。只有在定位历史作用时再切换 `--denoise off`。

再看 `steady_jitter`，它从预热第一帧就保持抖动。`steady_motion` 使用同一机位，在预热与测量时都以 30 Hz 推进模拟。运行 [DLSS 或 RR](lighting/reconstruction.md) 时还要看启动日志和系统图的 `metadata.reconstruction`，确认实际输入尺寸、提供者、求值次数与失败标记。`--benchmark` 统计区间内应有与请求帧数相同的成功求值次数。启动时回退会明确打印原因，原生结果应单列。

| 对照实验 | 观察结果 | 继续排查 |
| --- | --- | --- |
| 固定相机和时间，只改变抖动 | 轮廓出现周期性亮边 | 可见性、细几何覆盖、运动向量、历史抖动修正 |
| `--direct mega`、`--direct mega-full`、`--direct clustered` | 局部光附近闪点变化 | 光网格、光源采样和可见性。空间 GI 滤波不直接处理直接高光 |
| `--rays hardware` 和 `--rays mega` | 先做屏幕求交是否影响遮挡和近处倒影 | 看 `GI traversal` 的 `screen_hit` 与 `reproject`。硬件确认位置后复用屏内光照只记在后者 |
| `--light-samples 1`、`2` 和 `4` | 降低灯预算时的噪声与真实遮挡工作量 | 看 `MegaLights work`，用 `--direct clustered` 检查能量，阴影、GI 与曝光保持相同设置 |
| `--gi gi12`、`irradiance` 和 `ibl` | 区分屏幕探针、辐照度场和天空环境近似 | 在支持硬件查询的设备上检查屏幕支持、场页缺失和遮挡切换，比较恢复速度时同时记录稳态亮度 |
| `--direct mega`、`mega-full` 和 `clustered` | 区分选灯、像素共享与枚举参考 | 固定投影模式，看 `MegaLights guide`、`MegaLights rays` 和 `MegaLights work`。[可见性位图](lighting/direct.md)只影响提案。计数器随在途帧槽回收，切换后留出回读时间 |
| `--radiance-cache auto`、`world`、`directional` 和 `off` | 方向与表面缓存分别贡献多少 | 查看 `World cache hash`、`Gather per frame`、`Radiance cache` 与 `Probe coverage`。命中率和整帧时间一起看。详见[交点求光](lighting/hit-lighting.md)、[表面缓存](lighting/world-cache.md)和[方向缓存](lighting/radiance-cache.md) |
| 自动阴影和 VSM | 树冠影子或动态物体影子不同 | 确认自动模式选中的后端，检查光追姿态或 VSM 缓存失效 |
| 固定视角，只改变静态聚合策略 | 整个剪影改变 | 核对来源覆盖、首选页是否已就绪、投影误差和交接行是否被裁掉。逐像素示例见[切换连续性](afterlight.md#切换连续性) |

## 性能与回归

先跑一次预热，再在相同尺寸和帧数下收集三轮关闭采样的吞吐。单独采集 GPU 隔离和重叠模式。把 `$caseArgs` 换成[当前样本表](engineering-review.md)中的一组配置即可复测其他场景。

```powershell
$caseArgs = @('--scene','afterlight','--width','1920','--height','1080','--npcs','48','--hour','20.65','--shadows','auto','--benchmark','600')
& $studio @caseArgs | Out-Null
foreach ($round in 1..3) {
    & $studio @caseArgs *> "$out/run-$round.log"
    if ($LASTEXITCODE -ne 0) { throw "benchmark failed in run $round" }
}
Select-String -Path "$out/run-*.log" -Pattern 'Wall Throughput|Stage Timings|CPU |Shadow jobs'
& $studio @caseArgs --gpu-profile "$out/isolated.csv"
& $studio @caseArgs --gpu-profile "$out/overlap.csv" --gpu-overlap
Import-Csv "$out/isolated.csv" | Where-Object { $_.pass -eq 'VisibilityGeometryPass1' } |
    Select-Object -First 5 frame,queue,batch,wait_batches,occurrence,gpu_ms
```

基准内置 10 帧预热，额外一次运行可以提前生成磁盘缓存。使用 `Wall Throughput` 判断整段吞吐，`Stage Timings` 分出 GT、RT、RHI 和槽等待。各阶段会重叠。用 `Isolated` 查单项完成区间，用 `Overlap` 查调度下的表现。CSV 的队列时间原点独立，不能把三个队列的时长相加来估算帧时。详见[时间戳口径](rendering.md#查看某个-pass-跑在哪个队列)。

## 测试边界

- [开发检查](../CONTRIBUTING.md)覆盖格式、构建、Clippy、默认测试和 Vulkan 验证层。默认测试也有设备依赖。
- `cargo test --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture` 显式运行 [Studio 集成测试](../apps/citadel-studio/src/capture/tests.rs)，覆盖内存与帧号、降噪、世界流送、动作、密集场景、剔除、热替换和 VSM 限额重试等路径。
- 限额重试专门触发超限，日志中允许出现根级重试。正常巡游应独立检查 `overflow_frames`、`dropped`、验证层错误与未清空请求。少数稳定镜头不能替代运动序列、低显存和其他厂商设备验证。
