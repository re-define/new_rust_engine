# Highpass 实测 · World 与 ECS 重构前后

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](afterlight.md)。

> 本页保留双 ECS 重构前的验证记录。当前架构见[系统图](system-graphs.md)，最新测量及适用范围见[双 ECS 对照](dual-ecs-benchmark.md)。

[场景验收](highpass.md) · [运行原理](world-ecs.md) · [30 次测量明细 CSV](highpass-p03.csv)

500 人默认范围下，游戏线程耗时从 1.06 降至 0.94 ms，快照提取从 0.440 降至 0.357 ms，整帧中位数均为 3.85 ms。扩大范围后，游戏线程从 1.42 降至 1.24 ms。五组游戏线程均缩短，帧率变化约为 0 至 1.1%。长巡游中渲染线程增加 0.06 ms，仍需单独分析。

## 口径

2026 年 12 月 13 日在 Windows、Ryzen 7 9700X、GeForce RTX 5070 上测量。Rust 1.92.0，锁定依赖并编译 Release。旧版来自 `b5e304e6cce86e48142c5959a19727e9be28fbd1`，新版为本次 P0 到 P3 工作区。两份可执行文件在同一仓库根目录使用相同场景资产。未更改光照、阴影算法、着色器及场景清单。

- 分辨率 1280 × 720，离屏无回读，GPU 时间戳使用 Overlap。预热 10 帧，模拟步长 1/60 秒。每次从头启动，场景构建时间不计入帧耗时。
- 每轮依次运行 36、240、500 人、扩大范围和长巡游。各组新旧版相邻执行，第 1、3 轮先跑新版，第 2 轮先跑旧版。共 30 次、25,920 个计时帧。每列取三次运行的中位数，P95 列是三次各自 P95 的中位数。初始基线与开发中的试跑均不计入表内。
- 240 人组强制 VSM。其他组使用 Auto，本机启用 Mega Geometry。正常半径为 85、136、240 米，扩大范围为 288、320、384 米。前四组各 600 帧，长巡游 1,920 帧。所有组都按帧号除以总帧数采样整条相机路径，长巡游以场景设定的 32 秒完成。
- 表格为旧版 → 新版，时间单位均为毫秒。人数指配置总数。各角色按距离和姿态更新频率参与模拟。CPU 流送一列包含 ECS 与刚体绑定，不能据此单独估算调度器加速比。

## 游戏线程

| 测例 | 流送、ECS、绑定 | 快照平均 | 快照 P95 | GT 平均 | GT 降幅 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 36 人 | 0.036 → 0.014 | 0.072 → 0.053 | 0.111 → 0.077 | 0.22 → 0.17 | 22.7% |
| 240 人 VSM | 0.062 → 0.028 | 0.261 → 0.205 | 0.368 → 0.292 | 0.69 → 0.58 | 15.9% |
| 500 人 | 0.077 → 0.039 | 0.440 → 0.357 | 0.600 → 0.489 | 1.06 → 0.94 | 11.3% |
| 500 人扩大范围 | 0.075 → 0.038 | 0.552 → 0.423 | 0.691 → 0.569 | 1.42 → 1.24 | 12.7% |
| 500 人长巡游 | 0.070 → 0.034 | 0.451 → 0.383 | 0.592 → 0.521 | 1.14 → 1.03 | 9.6% |

P0 把空间定位和表定位放进同一份带代次记录。P1 在原型间保留变更时间，缓存匹配表并支持批量挂载。P2 复用编译后的执行图，给小批次保留串行路径。P3 把静态页保留在游戏线程的 `RenderWorld` 中。命中页直接交给快照，省去对每个静态实例的复制和重算。四项改动一起测量，单项贡献尚未分离。

## 渲染与吞吐

| 测例 | RT 平均 | Graphics 活跃帧平均 | 整帧墙钟 | FPS |
| --- | ---: | ---: | ---: | ---: |
| 36 人 | 0.48 → 0.51 | 2.315 → 2.305 | 2.51 → 2.49 | 397.9 → 400.9 |
| 240 人 VSM | 0.81 → 0.81 | 6.360 → 6.346 | 6.54 → 6.52 | 152.9 → 153.3 |
| 500 人 | 1.04 → 1.04 | 3.644 → 3.631 | 3.85 → 3.85 | 259.5 → 259.6 |
| 500 人扩大范围 | 1.65 → 1.64 | 3.864 → 3.857 | 4.11 → 4.06 | 243.4 → 246.1 |
| 500 人长巡游 | 1.08 → 1.14 | 3.755 → 3.740 | 4.00 → 3.97 | 249.7 → 251.9 |

游戏线程、渲染线程、RHI 与 GPU 重叠。Graphics 一列来自队列时间戳，不能和其它队列或 CPU 时长相加。500 人默认范围下，图形队列约占 3.63 ms，GT 为 0.94 ms，缩短 GT 没有带来同比例的吞吐增长。每组只有三轮，FPS 差异处在运行波动范围内。

36 人和长巡游的 RT 中位数分别增加 0.03 和 0.06 ms。静态页共享仍保留 GPU Scene 的实例遍历、脏范围计算、光追变换和资源准备。现有计时无法确定 RT 增量具体来自哪一项。后续可分别为实例元数据、脏范围和光追场景准备计时，再决定是否按页缓存元数据。

## 一致性与边界

| 测例 | UAF 求值/帧 | 复用实例/帧 | 新版共享页/帧 | 迁移 | 加载 / 卸载 | 物理接触 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 36 人 | 19.6 | 2008 | 136.6 | 104 | 218 / 214 | 455 |
| 240 人 VSM | 87.5 | 2008 | 136.6 | 632 | 218 / 214 | 455 |
| 500 人 | 139.5 | 2008 | 136.6 | 968 | 218 / 214 | 455 |
| 500 人扩大范围 | 190.9 | 5222 | 193.6 | 1800 | 173 / 163 | 878 |
| 500 人长巡游 | 138.1 | 1975 | 135.6 | 3084 | 216 / 214 | 1270 |

五组迁移、加载、卸载和接触计数在每组的六次运行中相同。所有运行结束时分区积压为零，几何与虚拟纹理探测失败为零，阴影队列溢出帧数和丢弃数均为零。计数只能覆盖本次镜头路径和模拟过程，未做逐像素等价验证。另跑了 Highpass 的 Vulkan 往返流送、GI 历史和 VSM 超限恢复三项测试。限额测试会主动触发重试和跳过超限视图，其日志与正常基准分开。

CSV 中 `wide` 对应扩大范围，`tour` 对应长巡游。末五列为新版静态页统计，旧版留空。页新建、替换、退役按计时区间累计，命中页按帧平均，存活页是末帧值。预热期间创建的页可能在计时阶段退役。共享页数与可见实例数使用不同单位。

## 复现

在旧版与新版各构建一次，将可执行文件分别保存在 `target/page-check/p03/before.exe` 和 `target/page-check/p03/new.exe`。以下命令在仓库根目录用 PowerShell 7 运行。扩大范围只写入临时目录。

```powershell
cargo build --release --locked -p citadel-studio
$out = "target/page-check/p03"
$wide = "target/page-check/all-active"
New-Item -ItemType Directory -Force -Path $out, $wide | Out-Null
$manifest = Get-Content scenes/highpass/scene.json -Raw | ConvertFrom-Json
$manifest.npcs = 500
$manifest.streaming.active_radius_m = 288
$manifest.streaming.prefetch_radius_m = 320
$manifest.streaming.proxy_radius_m = 384
$manifest | ConvertTo-Json -Depth 64 | Set-Content "$wide/scene.json" -Encoding utf8NoBOM

foreach ($round in 1..3) {
    foreach ($case in "36", "240", "500", "wide", "tour") {
        $order = if ($round -eq 2) { "before", "new" } else { "new", "before" }
        $n = if ($case -in "wide", "tour") { 500 } else { [int]$case }
        $scene = if ($case -eq "wide") { $wide } else { "highpass" }
        $frames = if ($case -eq "tour") { 1920 } else { 600 }
        $mode = if ($n -eq 240) { "vsm" } else { "auto" }
        foreach ($version in $order) {
            $path = "$out/ab$version-$case-$round"
            & "$out/$version.exe" --scene $scene --npcs $n --width 1280 --height 720 `
                --benchmark $frames --gpu-profile "$path.csv" --gpu-overlap --shadows $mode *> "$path.log"
            if ($LASTEXITCODE) { throw "Benchmark failed $path" }
        }
    }
}
```

检查 `CPU Streaming + ECS + bodies`、`CPU Snapshot extraction`、`Stage Timings`、`Wall Throughput`、`RenderWorld` 和 `Streaming/Sim`。每次运行的 GPU 分队列明细保存在同名 CSV。汇总表保留原日志的精度。
