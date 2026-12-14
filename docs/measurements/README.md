# ECS 与内存测量的复现方法

[架构评审与结果](../ecs-review.md) · [内存布局](../memory-layout.md) · [如何读系统图](../system-graphs.md)

测量日期为 2026-12-14，基于 [98c6028](https://github.com/re-define/new_rust_engine/commit/98c6028f945167be3584de9edcef9f6c86bec6eb)。环境为 Windows、`x86_64-pc-windows-msvc`、Rust 1.92.0、RTX 5070（12227 MiB）。使用本机已有的场景资源与缓存。复现前按[运行说明](../../README.md#在-windows-上运行)准备编译器、着色器和资产。以下各段依次在仓库根目录的同一个 PowerShell 会话中执行。

```powershell
$ErrorActionPreference = 'Stop'
$lab = 'target/ecs-notes'
$studio = '.\target\release\citadel-studio.exe'
New-Item -ItemType Directory -Path $lab -Force | Out-Null
cargo build --release --locked -p citadel-studio
if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
```

## 实验一，改变同一场景的角色数

每次新开一个进程，离屏 1280×720，预热 10 帧，再测量 1,200 帧，无图像回读。巡游按每帧 1/60 秒模拟，20 秒模拟时间可以在少于 20 秒的现实时间内完成。自动阴影在这台机器上选择了 MegaGeometry。复测先查启动输出中的 `[MegaGeometry]`、模板数量与 VSM 计数。若后端不同，应另列结果。

```powershell
foreach ($idx in 1..3) {
    $order = if ($idx -eq 2) { 384,36 } else { 36,384 }
    foreach ($n in $order) {
        & $studio --scene greenreach --shadows auto --npcs $n --width 1280 --height 720 --benchmark 1200 1> "$lab/run-$idx-$n.txt" 2> "$lab/run-$idx-$n.err"
        if ($LASTEXITCODE -ne 0) { throw "Run $idx, NPCs $n failed" }
    }
}
```

[frame-costs.csv](frame-costs.csv) 每行是一次完整进程的输出摘要。`sample` 为 1、2、3 的行用于 NPC 对照。标为 `memory` 的两行来自实验二，单独保留。

| 字段 | 日志来源与含义 |
| --- | --- |
| `start_entities`、`eval_per_frame` | 启动的实体总数及 UAF 每帧求值次数。角色可由多个实体组成，远处角色也可降频 |
| `wall_ms`、`gt_ms`、`rt_ms`、`rhi_ms`、`slot_wait_ms` | 墙钟吞吐折算的每帧时间，游戏线程、渲染线程、RHI 提交与 GPU 帧槽等待各自的报告值 |
| `peak_blocks`、`max_proxy_cells`、`peak_rows`、`peak_deferred` | 空间块使用峰值、代理驻留格数峰值、流送单帧行数峰值、延后工作计数峰值 |
| `migrations`、`contacts`、`shadow_overflow_frames` | 迁移、物理接触和阴影队列溢出帧的累计计数 |
| `static_reuse_per_frame`、`shared_pages_per_frame` | World 每帧复用静态项与 RenderWorld 每帧共享页 |
| `*_mean_ms`、`*_p95_ms` | 终端的九行 CPU 计时。依次是领取物理、异步求解、异步发布查询、流送与绑定、命名场景系统、控制器、动画与蒙皮、迁移、提取快照 |

对每个 NPC 数、每个指标单独取三个报告值的中位数。P95 也是取三次 P95 的中位数，无法用汇总数据还原全部 3,600 帧的分布。用下列命令核对控制器一列。

```powershell
$runs = Import-Csv docs/measurements/frame-costs.csv | Where-Object { $_.sample -ne 'memory' }
foreach ($n in 36,384) {
    $costs = @($runs | Where-Object { $_.npcs -eq "$n" } | ForEach-Object { [double]$_.controllers_mean_ms } | Sort-Object)
    Write-Output "$n NPCs -> $($costs[1]) ms"
}
```

## 实验二，采样进程与 GPU 内存

这组运行会多出查询计数器的开销。需要 Windows 的 GPU 性能计数器。`ms` 是进程启动后采样循环的经过时间，未与帧号对齐。取点包括初始化和退出附近，无法把单个峰值直接对应到某帧的某个系统。

```powershell
$ErrorActionPreference="Stop"
foreach($case in @(@('highpass','vsm',36),@('greenreach','auto',384))){
  $scene,$shadows,$npcs=$case
  $proc=Start-Process -FilePath $studio -ArgumentList "--scene $scene --npcs $npcs --shadows $shadows --width 1280 --height 720 --benchmark 1200" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$lab/$scene.txt" -RedirectStandardError "$lab/$scene.err"
  $timer=[System.Diagnostics.Stopwatch]::StartNew()
  $data=while(!$proc.HasExited){
    $proc.Refresh()
    $ws=$proc.WorkingSet64
    $priv=$proc.PrivateMemorySize64
    $gpu=@(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter "Name LIKE 'pid_$($proc.Id)_%'" | Where-Object {$_.Name.StartsWith("pid_$($proc.Id)_")})
    if(!$proc.HasExited -and $ws -gt 0) {
        [PSCustomObject]@{scene=$scene;ms=$timer.ElapsedMilliseconds;working_set_bytes=$ws;private_bytes=$priv;gpu_dedicated_bytes=($gpu|Measure-Object -Property DedicatedUsage -Sum).Sum;gpu_shared_bytes=($gpu|Measure-Object -Property SharedUsage -Sum).Sum}
    }
    Start-Sleep -Milliseconds 150
  }
  $proc.WaitForExit()
  $data|Export-Csv "$lab/$scene.csv" -NoTypeInformation -Encoding UTF8
  Write-Output "$scene exit=$($proc.ExitCode) $($data.Count) samples"
  Get-Content "$lab/$scene.err" -Tail 5
  Get-Content "$lab/$scene.txt" -Tail 3
}
```

[memory-samples.csv](memory-samples.csv) 将两份 CSV 按场景顺序合并，只保留一份表头。按场景分组，对每个非空字节列独立取最大值后除以 1,048,576。缺失读数保留为空。每个计数器的刷新频率、测量范围和可相加性见[内存口径](../memory-layout.md#先看运行时测量)。

## 实验三，检查第 12 帧的图

```powershell
foreach ($case in @(@('highpass','vsm',36),@('greenreach','auto',384))) {
    $scene,$shadows,$npcs = $case
    & $studio --scene $scene --shadows $shadows --npcs $npcs --width 1280 --height 720 --system-graphs "$lab/$scene-graph" --graph-frame 12
    if ($LASTEXITCODE -ne 0) { throw "Graph export failed for $scene" }
}
```

[graphs.csv](graphs.csv) 分别读取 `world.json` 根对象、`render.json` 内的 `systems` 和 `gpu`。按 `nodes` 和 `edges` 数组长度计数，额外统计 `next_frame` 边和 `skipped` 节点。后两列只数未跳过且 `queue` 为 `Graphics` 或 `AsyncCompute` 的节点。图节点数描述这一帧的调度形状。判断耗时需要 GPU 时间戳和实际队列等待。

## 实验四，核对类型尺寸

[探针](type-sizes.rs)用 `size_of` 和 `align_of` 测 58 个公开类型。类型表已按统一时钟版本更新，前三组实验保留原始基准。命令见[复测类型尺寸](../memory-layout.md#复测类型尺寸)。[结果](type-sizes.csv)的 `bytes` 和 `alignment` 单位均为字节。探针没有追踪堆分配。若版本发生变化，应同时保留工具链、目标平台和代码提交，再按对象数及容量重算。
