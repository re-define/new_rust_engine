# 独立游戏的发布验收与缺口

先用 [PowerShell 7](automation.md) 在仓库根运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Game`。它会在仓库外发布 Windows x64 Release，验证后清理本次临时安装，保留 `target/tmp/checks/<本轮>/game/`。要留下可玩目录，用[项目发布步骤](game-projects.md#发布-windows-x64-目录)。

## 怎样判断通过

[发布门禁](../games/skyway/check-export.ps1)从安装目录启动，PATH 只保留系统路径，要求 EXE 和包索引哈希在四轮中一致。删除与等长改写依赖须分别指出缺件和损坏，还原后 `--verify` 通过。关闭父进程输出管道后，四帧提交仍要产出资源报告并正常退出。

| 窗口路线 | 资源轮与画面轮分别核对 |
| --- | --- |
| [主线](../games/skyway/route-input.json)，1,918 帧 | 0 → 2 → 4 → 6 → 8 → 6 → 4 → 2 → 0。检查卸载重访、碰撞重新绑定、角色身份、HLOD、UAF 跑跳、重生、通关、重开和退出 |
| [组合动作](../games/skyway/traversal-input.json)，1,487 帧 | 镜头避障、动作窗口、消耗和恢复。暂停中返回检查点时，区块、姿态和 HUD 必须同帧更新 |

两条录像以 60 Hz 注入逻辑事件，经真实交换链呈现，不写世界位置。资源轮核对创建与销毁相等、存活和故障为零，正常负载无溢出、丢弃、缺页烘焙或跳过切换。画面轮单独读回。旧版出现过采样编号在变、角色仍停在待机的错误。[验收脚本](../games/skyway/verify.ps1)同时检查片段、关节摆幅、腾空和落地时序及屏幕腿部覆盖。

### 组合动作关键帧

| 关键帧（从 1 起） | [自动断言](../games/skyway/check-traversal.ps1)和目视检查 |
| --- | --- |
| 39、42、84、92 | 蓝色窗口、冲刺跳、落地滑行与滑跳。关注水平速度和实际扣除的体力 |
| 204、249 | 两面墙分别反向起跳，第二次付半格且高度衰减 |
| 352–377 | 攀上 1.5 m 台面，检查 UAF 手脚轨迹和出沿滑行 |
| 510–520、556 | 低梁下松开蹲键并尝试跳跃，胶囊保持低姿，镜头先压低再恢复。第 515 帧抽样检查头部遮挡 |
| 601–653、833–855 | 手柄逻辑事件触发空中跳、冲刺与下冲。下坡滑行获得加速 |
| 1,059–1,101、1,180、1,282、1,410 | 跑出边缘仍能冲刺跳。过早按跳、体力不足、直立碰低梁都不能穿透或错误发动 |
| 1,430–1,437 | 暂停状态按手柄 Back 返回检查点，核对第 1,431 帧角色和六个部件同帧跨区、进度条归零、历史只重置一次。第 1,436 帧继续，下一帧才推进固定步 |
| 1,452、1,480、1,487 | 重开清计数、暂停菜单和正常退出 |

## 如何复验

发布后保留变量 `$game`。每轮用新的报告目录，检查 `summary.json`，按帧号回查 `frames.jsonl` 和截图。下例在 PowerShell 7 中串行执行。不能提供硬件路径的机器要单列缺项。

```powershell
$logs = Join-Path $PWD "target/tmp/skyway-$(Get-Date -Format yyyyMMdd-HHmmss-fff)"
function Invoke-SkywayRun([string]$Name, [string[]]$Options) {
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/$Name" @Options
    if ($LASTEXITCODE -ne 0) { throw "Skyway failed in $Name" }
}
$cache = @('-Cache', "$logs/cache")
Invoke-SkywayRun 'cold' $cache
Invoke-SkywayRun 'readonly' @('-NoCache', '-Validate')
foreach ($mode in 'hybrid','screen','vsm','hardware') {
    $options = $cache + @('-Profile', $mode)
    Invoke-SkywayRun "check-$mode" ($options + '-Validate')
    Invoke-SkywayRun "gpu-$mode" ($options + @('-GpuStride','24'))
    Invoke-SkywayRun "images-$mode" ($options + '-Capture')
}
foreach ($backend in 'khr-tlas','khr') {
    $options = $cache + @('-RayBackend',$backend)
    Invoke-SkywayRun "check-$backend" ($options + '-Validate')
    Invoke-SkywayRun "gpu-$backend" ($options + @('-GpuStride','24'))
}
Invoke-SkywayRun 'actions' ($cache + @('-Traversal','-Validate'))
Invoke-SkywayRun 'actions-images' ($cache + @('-Traversal','-Capture'))
Invoke-SkywayRun 'actions-gpu' ($cache + @('-Traversal','-GpuStride','12'))
```

资源校验、抓图、GPU 采样和普通吞吐分轮。性能比较先预热，再交替运行各配置至少五对，例如 `Invoke-SkywayRun 'perf-hybrid-1' ($cache + @('-Profile','hybrid'))`。主线取第 181–1,836 帧，组合取 181–1,449 帧。记录首帧、P50、P95、最长帧和超过 16.67 ms 的位置。稀疏时间戳可能漏掉尖峰，并发队列不可相加。

## 交互与回放的边界

```powershell
. ./games/skyway/player-process.ps1
& (Get-InstalledPlayer $game) --report "$logs/foreground" --validate | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Foreground test failed' }
```

按[操作说明](game-projects.md)实际拖动、滚轮缩放、经过门架、跳跃、暂停、重开、折返、通关、退出。切出时检查松键，切回重新按键，另测手柄断开和重连。核实 `run.json` 的 `replay=false`、`frames.jsonl` 中的 `input_active`、`controller`、`events`、`game` 与 `validation.json`。手柄连接标志或逻辑回放无法证明操作过实体设备。

## 维护与导出复验（2026-12-31）

以下是有版本依据的历史参考，机器和渲染对照见[引擎实测](validation.md#渲染与着色器复验2026-12-31)。

- `5bdb6b86`，`relay-v2`，1280×720。仓库外含中文与空格的路径，索引覆盖 167 个文件、9 个区块、145 份 DAG、116 个流送页、1 张虚拟纹理。主线第 705 帧卸载，1,529 帧预载，1,632 帧激活，1,799 帧重新接地，1,837 帧通关。暂停回传修正后第 1,431 帧玩家与六个部件迁回原区，进度从 9.28 m 归零，固定步保持 1,423。
- 该版主线 `hybrid / screen / vsm / hardware` 和 `hybrid` 下两种 KHR 后端均通过资源校验。`screen` 的硬件 GI 和硬件阴影查询均为 0，屏幕 GI 峰值 76,802。`hardware` 的硬件 GI 和阴影查询峰值为 231,168 和 614,596。`vsm` 脏页峰值 46。峰值可能分属不同帧，仍需图和画面判定反射。
- 同版热缓存单轮，主线和组合动作稳态墙钟 P50 / P95 / 最大值为 4.16 / 5.29 / 8.55 和 4.22 / 5.21 / 8.88 ms。主线第 3 帧达 64.70 ms。另开时间戳后图形队列 P50 / P95 分别为 4.35 / 5.22 和 4.29 / 4.97 ms，两条路线各有一个稳态墙钟长帧。另一次无录像前台运行 8,818 帧，以系统合成键鼠验证交互和暂停回传。
- 渲染修订 `e64378bc` 的 EXE 与包索引 SHA-256 前缀为 `AD00A370D06D`、`C8E12A837013`。两条路线各完成资源和画面轮，主线有 19 个迁移帧、69 个 HLOD 切换帧、8 次完整跳跃。

## 剩余缺口与优先级

| 优先级 | 还需验证或实现 |
| --- | --- |
| P0 发行前 | 实体键鼠和手柄的完整前台路线、热插拔和失焦。另在没有 Rust 与仓库的 Windows 机器验证冷启动和受限缓存目录。曾在 D 盘遇到系统错误 5，已验证只读降级 |
| P1 运行与规模 | 首次管线创建和运行尖峰。无光追及其他厂商设备、慢盘、小预算、多角色跨区。样例未耗尽池容量 |
| P1 内容与发布 | 样例按名称重建关卡对象，跨场景存档需要稳定标识和编解码。Rust 直接打开的文件需显式登记。目录导出未包含签名、增量更新或安装器 |
| P2 宿主 | 目前使用 Windows x64、固定窗口、静态链接玩法和单入口场景。其他平台、窗口模式和热加载按实际项目扩展 |
