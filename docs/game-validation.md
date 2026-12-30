# 独立游戏的发布验收与缺口

[项目开发与导出](game-projects.md)维护项目接口与构建步骤。本页记录 Skyway Relay 的复现实验。[底层引擎基线](validation.md)另行维护。

## 如何复验

在 Windows x64 开发机用 PowerShell 7 发布到仓库外的新目录。下列命令在同一个 PowerShell 进程、仓库根目录逐条执行。每次报告使用独立的新目录。缓存可共享，第一次与后续运行需分开解释。

```powershell
$game = Join-Path $env:LOCALAPPDATA "Programs/NewRustEngine-Games/Skyway-$(Get-Date -Format yyyyMMdd-HHmmss)"
$logs = Join-Path $PWD "target/tmp/skyway-$(Get-Date -Format yyyyMMdd-HHmmss)"
pwsh -NoProfile -File scripts/export-game.ps1 -Project games/skyway/game.json -Assets assets -Destination $game
if ($LASTEXITCODE -ne 0) { throw 'Export failed' }
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/cold" -Cache "$logs/cache"
if ($LASTEXITCODE -ne 0) { throw 'Cold launch failed' }
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/resources" -Cache "$logs/cache" -Validate
if ($LASTEXITCODE -ne 0) { throw 'Resource test failed' }
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/readonly" -NoCache -Validate
if ($LASTEXITCODE -ne 0) { throw 'Read-only archive test failed' }
foreach ($mode in 'hybrid','screen','vsm','hardware') {
    if ($mode -ne 'hybrid') {
        pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Profile $mode -Report "$logs/check-$mode" -Cache "$logs/cache" -Validate
        if ($LASTEXITCODE -ne 0) { throw "Resource test failed for $mode" }
    }
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Profile $mode -Report "$logs/$mode" -Cache "$logs/cache" -GpuStride 24
    if ($LASTEXITCODE -ne 0) { throw "GPU test failed for $mode" }
}
foreach ($backend in 'khr-tlas','khr') {
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -RayBackend $backend -Report "$logs/check-$backend" -Cache "$logs/cache" -Validate
    if ($LASTEXITCODE -ne 0) { throw "Resource test failed for $backend" }
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -RayBackend $backend -Report "$logs/$backend" -Cache "$logs/cache" -GpuStride 24
    if ($LASTEXITCODE -ne 0) { throw "Backend test failed for $backend" }
}
foreach ($mode in 'hybrid','screen','vsm','hardware') {
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Profile $mode -Report "$logs/images-$mode" -Cache "$logs/cache" -Capture
    if ($LASTEXITCODE -ne 0) { throw "Image test failed for $mode" }
}
foreach ($round in 1..5) {
    $modes = if ($round % 2) { 'hybrid','screen' } else { 'screen','hybrid' }
    foreach ($mode in $modes) {
        pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Profile $mode -Report "$logs/perf-$mode-$round" -Cache "$logs/cache"
        if ($LASTEXITCODE -ne 0) { throw "Performance test failed for $mode" }
    }
}
```

[验收脚本](../games/skyway/verify.ps1)先复制纯输入记录，在 EXE 所在目录启动进程。子进程 PATH 只保留 Windows 系统目录，启动前后分别核对安装内容。设备不支持硬件光追或 CLAS 时要列出缺失分支，不能把屏幕回退算作硬件命中。

## 交互与回放的边界

手动在安装目录双击程序，拖动鼠标观察门架遮挡、滚轮调距离、键鼠和手柄分别完成跳跃。切出窗口后检查松键，切回时重新按键，再测试断连、暂停、重开、折返、通关、退出。按键见[操作说明](game-projects.md)。

用无回放模式记录前台操作。启动后会持续写入日志，请在完成路线后退出。查看 `run.json` 的 `replay`、`frames.jsonl` 的 `input_active`、`controller`、`events` 和 `game`，以及退出时的 `validation.json`。单有连接标记无法确认使用了该设备。

```powershell
$play = Join-Path $logs 'foreground'
& (Join-Path $game 'SkywayRelay.exe') --report $play --validate | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Foreground test failed' }
```

自动回放用 [route-input.json](../games/skyway/route-input.json) 在逻辑输入边界提交按钮、摇杆与鼠标增量。它经过完整窗口、游戏线程、物理和渲染路径，不写世界位置。它无法证明实体按键、焦点切换或物理手柄已经实测。

## 只读安装包与可写缓存

首次 D 盘发布出现缓存创建错误。对照同一程序在两个位置的行为，原先启动时把全部几何和纹理复制到用户目录，启动依赖写入成功。现在两个加载器都优先从只读安装目录打开归档。发布版在默认用户缓存不可写时报告降级，显式传入的缓存和报告仍严格核对。

在原先写入受限的 D 盘同一父目录下新建发布目录复验。默认缓存仍然返回系统错误 5。新版按预期打印一次降级原因，先完成 240 帧无回放提交，再用输入录像完成 1,918 次提交并正常退出。该轮 1,727 项资源全部回收，检查 1,445,788 次引用，零故障。该位置无法输出逐帧报告，详细检查另在可写报告目录用 `-NoCache -Validate` 完成。两次试装均未修改系统写入策略。

## 独立程序首轮实测

2026-12-31，代码 `b4286928`，Windows x64，Ryzen 7 9700X，RTX 5070 12 GB，驱动 621.47，Rust 1.101.0。Windows MSVC Release 使用静态运行库，程序目标 `player-skyway`。清单版本 1，逻辑 `relay-v1`。固定下午 16 时、1280 × 720 原生 TAA 和项目跟随相机。除单独注明，走真实 Win32 窗口、交换链与逻辑输入录像。锁屏状态的 Present 记录表示引擎交付图像，不等于观察了显示器输出。

### 玩法与流送

以 `hybrid / auto / --validate` 为准。录像按 60 Hz 步进，未锁定实际呈现帧率。第 1,918 帧由项目退出动作主动结束，早于 1,930 帧上限。窗口提交 1,918 帧，记录 1,916 份分辨率匹配的异步 Present 回执。游戏、渲染、GPU 反馈和 RHI 回执各有帧号，异步统计不会强制补齐最后几个延迟回执。

| 验收对象 | 实测证据 |
| --- | --- |
| 导航和按钮 | 去程使用键盘、鼠标和滚轮，折返时先复位，再用摇杆与手柄按钮的逻辑事件。第 105–139 帧暂停，期间短按没有起跳。第 1,878 帧重开，第 1,905 帧暂停，最后按退出 |
| 遮挡 | 第 40 帧立柱使镜臂从 5.70 m 收到 2.37 m。第 160 帧横梁使镜臂收到 3.81 m，第 177 帧已恢复。折返、重生和重开均在事件当帧切断旧历史 |
| 跳跃、失败与终点 | 8 次跳跃、8 次落地。去程故意漏跳，脚底低于 −4 m 后第 514 帧回到 2 号平台，真实支撑点位于 z = −18 m。检查点依次为 0 → 2 → 4 → 6 → 8 → 6 → 4 → 2 → 0，第 1,083 帧折返，第 1,837 帧完成标称 192 m 路线 |
| ECS 与动画 | 玩家句柄始终 `(1,1)`，经历 19 个迁移帧。每次根实体与 6 个蒙皮部件同步迁移，共 133 行。UAF 记录 372 个不同的姿态样本。另用 30 Hz 测烘焙往返、144 Hz 测高频反向和向已卸载起点重开 |
| 激活、重访与支撑 | 9 个区块均有实际平台支撑。起点第 705 帧卸载，第 1,529 帧预载，1,632 帧重新激活，1,799 帧再次支撑。平台 `(14,1)` 已换成 `(14,3)`。所有 1,563 帧脚下查询命中的平台同时出现在激活集合和可见页来源中，未出现需要跨越地面缺口才能继续加载的阻塞 |
| 预算与连续性 | 路线沿 9 个 12 m 区块，周边 7 × 15 个空间格组织街区静态页。激活峰值 6 块、32 个实体。单帧最多提交 5 行，上限 128。14 帧存在延后请求，12 次加载、11 次卸载，待取数据峰值 997 B，阻塞刷新为 0 |
| HLOD | 可见页 18–51，预热页 345–533。75 帧发生 142 次切换，过渡行峰值 695。原始页回退峰值 18，跳过过渡为 0。回退是等待目标页时保留覆盖，仍需结合快照和图像核对 |
| Cluster DAG 与虚拟纹理 | 活跃实例峰值 90、选中组峰值 229、主视图有效集群三角形峰值 184,618。DAG 缓存累计 109 次命中、0 未命中。根页最多 38/512，流送页 60/256，反馈请求峰值 22。有 1 张流送虚拟纹理，实传 85 块，最大 85/2,352，单帧最多 40 块 |

这条路线验证了主动卸载、重新激活、视觉切换和角色支撑。没有耗尽几何或纹理池，不能据此宣称极限显存、超大城区或多玩家传送也会无缝。

### 渲染路径对照

每轮完整执行同一份录像，单独以 `--gpu-stride 24` 在第 181–1,836 帧取各 69 个时间戳样本。表中为各队列同帧批次用时合计的 P50 / P95，单位 ms。队列可重叠，不将各列相加估算整帧。每组一轮，不能据几个百分点的差距给硬件后端排固定名次。

| 配置 | 生产路径证据 | 图形 | 异步计算 | 传输 |
| --- | --- | ---: | ---: | ---: |
| `hybrid / auto` | `MegaGeometryBuildPTLAS`、`MegaGeometryRayShadows`、混合反射 | 3.870 / 4.798 | 0.782 / 1.099 | 0.0052 / 0.0059 |
| `screen / auto` | `VsmRasterDirtyPages`、`ScreenReflections`、屏幕 GI。硬件动态实例为零 | 2.327 / 3.086 | 0.323 / 0.438 | 0.0047 / 0.0053 |
| `vsm / auto` | 主光 VSM，局部接触阴影，保留 PTLAS、硬件 GI 和混合反射 | 3.932 / 4.390 | 1.038 / 1.471 | 0.0051 / 0.0061 |
| `hardware / auto` | 硬件交点、PTLAS、主光及局部硬件阴影 | 3.815 / 4.573 | 0.787 / 1.080 | 0.0052 / 0.0056 |
| `hybrid / khr-tlas` | `ClasPageBuildImplicit` 和 `MegaGeometryBuildTLAS` | 3.836 / 4.607 | 0.786 / 1.019 | 0.0053 / 0.0059 |
| `hybrid / khr` | `RaySceneBuildKhrBLAS` 和 `RaySceneBuildKhrTLAS` | 3.739 / 4.236 | 0.751 / 0.887 | 0.0052 / 0.0061 |

- 六组均观察到集群种子与遮挡测试、`MegaLightsDirect`、`GiScheduleRays`、`Gi12Resolve`、反射合成、`TaaResolvePass`、`CasBloomAcesTonemapPass` 和 `HudComposite`。默认资源校验轮的实时直接光新接收点峰值 652,834。屏幕路径的 GI 屏幕命中峰值 53,735，硬件路径的 GI 主查询峰值 230,912。两组 VSM 请求和脏页更新峰值分别为 54 和 48。
- [反射追踪](../shaders/effects/reflections_rt_trace.slang)在默认配置先测屏幕，低置信度再走硬件查询。`HybridReflections` 与 `HybridReflectionsShade` 均有时间戳。报告的 `reflection_hits` 对应[交点着色](../shaders/effects/reflections_rt_shade.slang)中的 `FB_CACHE_REFLECTED`，只计有效命中后复用表面缓存的子集。默认时间戳轮峰值 248,250。角色有 7 个动态光追实例，不能从总计数推断某个像素看到了角色。
- 默认路径按帧汇总同名 Pass 的 P50 以 `DenoiseAtrousPass` 0.818 ms、`MegaGeometryRayShadows` 0.351 ms、`HybridReflections` 0.285 ms 和 `MegaLightsDirect` 0.256 ms 较高。屏幕路径的 `ScreenReflections` 为 0.130 ms。两种配置也改变了阴影、GI 和加速结构，整帧差值不能归于单个效果。

### 画质与资源回收

四个配置各抓取 17 帧。验收脚本检查分辨率、HUD 强调色、采样亮度和对比度。下表是各帧采样值的范围，按输出 RGB 码值加权，范围 0–255。未换算场景亮度或显示器亮度。

| 配置 | 输出均值 | 输出标准差 |
| --- | ---: | ---: |
| `hybrid` | 131.32–165.21 | 51.61–61.68 |
| `screen` | 128.80–168.33 | 53.14–61.59 |
| `vsm` | 130.90–166.59 | 51.45–61.56 |
| `hardware` | 131.32–165.23 | 51.62–61.68 |

68 张均通过检查。另逐图查了默认路线的暂停、起跳、重生、折返、重新激活和终点。第 700 帧四种配置的角色和跑道位置一致，VSM 的门架阴影边缘较平滑，硬件阴影边缘有细颗粒。第 514 帧重生和第 1,083 帧折返时噪点更明显，重生后第 520 帧已收敛许多。抽查帧未见持续的前一视角轮廓或成片缺失的平台。这组离散抓帧不能排除相邻帧闪烁，静态页来源检查也无法验证每个屏幕像素。

资源检查单独启动，每组跑完 1,918 次提交。六组均满足 `live = faults = 0`，每帧 DAG 溢出、阴影重试和丢弃、光追动态实例丢弃均为零。下列引用数是本轮异步回执的观测值，不作为下次运行必须完全相同的阈值。

| 配置 | 分别创建和回收的资源数 | 检查引用数 |
| --- | ---: | ---: |
| `hybrid / auto` | 1,729 | 1,445,794 |
| `screen / auto` | 1,161 | 1,175,592 |
| `vsm / auto` | 1,829 | 1,514,845 |
| `hardware / auto` | 1,729 | 1,445,794 |
| `hybrid / khr-tlas` | 1,715 | 1,434,578 |
| `hybrid / khr` | 3,907 | 1,843,657 |

### 帧时间和长帧

先跑完两种模式各自的预热路线，再交替测量五对。每轮去除开头 180 帧和完成后的停留，在第 181–1,836 帧保留 1,656 个样本。开启逐帧 JSON 报告，关闭额外校验、截图和 GPU 时间戳。表内为每轮 P50 / P95 在五轮中的中位数，单位 ms。墙钟间隔取相邻两次游戏循环入口的差值，包含上一帧报告等开销。子系统计时嵌套或在不同线程并行，禁止逐项累加。

| 项目 | `hybrid` | `screen` |
| --- | ---: | ---: |
| 墙钟间隔 | 3.528 / 4.369 | 2.862 / 3.506 |
| 游戏线程 | 0.106 / 0.185 | 0.103 / 0.183 |
| 流送 | 0.039 / 0.074 | 0.039 / 0.075 |
| 迁移 | 0.0054 / 0.0105 | 0.0053 / 0.0102 |
| 移动 | 0.011 / 0.020 | 0.010 / 0.020 |
| 动画 | 0.023 / 0.038 | 0.022 / 0.037 |
| 提取 | 0.020 / 0.037 | 0.019 / 0.036 |
| 渲染线程录制 | 0.583 / 0.780 | 0.502 / 0.693 |
| 等待可复用的 GPU 帧槽 | 2.913 / 3.690 | 2.302 / 2.912 |
| RHI 提交 | 0.635 / 0.873 | 0.508 / 0.783 |

- 两条路线的墙钟 P50 范围为 3.515–3.567 和 2.840–2.884 ms。P99 中位数 4.800 和 3.699 ms，最长 10.303 和 4.021 ms。稳态合计 16,560 个样本均未超过 16.67 ms。锁屏、交换链、日志和固定步均影响结果，不能直接作为玩家可感知帧率或输入延迟。
- 默认配置的主要等待发生在 GPU 帧槽。屏幕配置缩短了这部分等待。设备本地内存的引擎峰值分配中位数分别为 1,986.2 和 1,032.9 MiB，默认配置最高一轮为 2,002.0 MiB。没有计入驱动和系统的全部显存开销。
- 预热后仍有启动长帧。两组每轮第 3 帧的间隔分别为 68.27–70.19 和 61.82–64.80 ms。首轮导出程序用新用户缓存启动时，第 3 帧 340.14 ms，第 947 帧 84.09 ms。后者附近未发生迁移、HLOD 切换或阻塞刷新，流送不超过 0.102 ms，后续十轮未复现。现有数据不足以归因。
- 开发早期的首次窗口试跑曾记录第 3 帧约 14.29 秒。当时的二进制及驱动缓存状态与交付轮不同。没有清空全局驱动缓存，也没有确认是编译、文件读取或其他等待造成。应在干净机器上独立测首次启动。

### 部署与负例

- 由安装目录启动，正常依赖树没有 Studio、GPUI 或评测宿主。静态运行库版 EXE 的直接导入表只有系统 DLL，Vulkan 仍依赖本机驱动。交付目录 151 个文件，合计 55,700,645 字节。索引覆盖 EXE 和数据共 150 项，另有索引自身。包括 9 个区块、132 个几何 DAG、116 个流送页和 1 张虚拟纹理。
- 把 ZIP 解压到带空格和中文的另一目录。修改区块且保持长度、删除区块和使用不匹配的 EXE 名均按预期拒绝。还原后使用小写程序路径校验通过。给解压内容的所有文件设只读，使用独立缓存和校验模式完成全程。仅用包内 EXE 和 `data/game.json` 再发布，原版、解压版和再发布版的 `package.json` SHA-256 一致，为 `76F01FFA718C35CEA7D02E6318FABAFF0DBE5B847D2CDF09789C4C62AFD478D8`。
- 把项目源码和所需资产复制到独立 Cargo 工作区，使用自己的锁文件和引擎路径依赖。独立构建、两项玩法测试、默认和自定义 Cargo 清单发布、新包的 1,918 帧校验通过。
- **有一次部署位置失败**。从 D 盘仓库旁的独立目录运行，`--verify` 通过，但创建缓存时系统返回错误 5。默认用户缓存和显式指定的 C、D 盘缓存均受影响。相同文件放在本机用户临时目录和 LocalAppData 的 Programs 目录可运行。未变更访问权限或系统保护。尚未确认具体原因，文件校验本身无法证明可写目录可用。
- 首轮安装版另以默认用户缓存启动 600 帧，不传录像和固定频率，真实提交 600 帧，检查 477,204 次引用，资源创建与回收均为 1,235，零故障。系统锁屏，所有帧 `input_active = false` 且未报告活动手柄。原生窗口消息测试及逻辑录像已通过，前台实操仍待验证。

## 本次接入修正了什么

开发基线为 `4c3e8479`。先用原有场景和模拟入口跑样例，再以首个可运行的导出包查找缺口。以下记录描述问题发生时的版本。

| 复现与证据 | 修正与覆盖 |
| --- | --- |
| 初版从当前可见的注册表烘焙，第一份独立包出现 49 次几何缓存未命中。再从已烘焙场景发布时，产物数目与开发源发布不同 | 从暂存目录重新装载最终场景，离线展开所有冷聚合并验证区块，再用最终注册表烘焙。拒绝损坏的远景几何，测试二次烘焙的逐文件一致性。游戏运行时仍按需调入 |
| 从大小写不同的 Windows 路径启动，程序名与索引的字符串比较失败 | 入口文件名允许 ASCII 大小写差异，仍核对所有文件的长度和 SHA-256。保留缺失、同长度改写、错误入口名与额外数据测试 |
| 第一版只有立柱阻挡镜头。抬高视角穿越门架时横梁挡住整个角色 | 使用与画面一致的横梁碰撞代理。相同位置旧镜臂长 5.70 m，新版缩到 3.81 m，越障后恢复。CPU 先验证俯仰变化，再查收回和恢复。窗口录像第 160 帧检查横梁 |
| 早期录像只在首帧重置渲染历史。掉落、折返和重开在时钟发放后决定，旧帧错误参与重投影 | 提取前消费 `GameFlow.camera_cut`，同步时钟、快照和游戏回复的历史代次。检查切换帧和后续连续帧 |
| 视口默认将手柄 A 合入空格、Y 变成工作台快捷键，项目无法分别绑定 | 游戏保留独立按钮，按动作合并多个来源。项目系统用 `PlayerInput::pulse` 交付跳跃。保留工作台键位、失焦复位、热拔插及缓冲溢出检查 |
| 独立宿主若沿用 Studio，会引入工作台、双窗口和开发目录依赖 | 独立 Win32 宿主复用原生输入、音频、GPU 表面和帧提交。发布脚本静态链接 MSVC 运行库，使用单独工作区的入口清单也能构建 |

## 清理范围与保留依据

- [场景画质基线](../apps/citadel-studio/src/packages.rs)移到应用装配处。评测框架只接收具名参数，保留原机位、顺序、亮度、对比度和抖动阈值。缺失、重复和非法参数仍要失败。
- [相机准备](../crates/engine-sim/src/camera/view.rs)由交互宿主、离线评测和测试共用。删除评测包里的重复入口。导入与打包共用 glTF/GLB 外部依赖解析，静态快照和交接共用来源页解析。
- 对照全部 Rust 测试函数，检查相同正文、仅数字差异、空断言和调用点，并复核局部相似的测试。保留接收通道断连与工作线程崩溃、超限断言、文档示例、GPU 不同 Pass 和设备恢复等不同失效条件。重复的是夹具和扫描操作，未靠删掉测试、调整容差或关闭功能来通过门禁。
- 旧的单步表面构造器仅供交换链测试调用，跨线程传递了裸窗口句柄。移除该入口，让[交换链测试](../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction/present.rs)在窗口线程准备表面，再在运行线程验证八帧重构、完整图像和资源回收。仓库卫生测试共享一次只读源码扫描，各条规则及其反例仍单独执行。

## ECS 与分区回归

2026-12-31，本机 Windows x64，Ryzen 7 9700X，Rust 1.101.0，Release。对照开发基线 `4c3e8479` 和本次交付代码 `b4286928`。基线从提交归档隔离构建，核对两个基准源文件仅工作树行尾不同。先后两批各预热一对，再交替执行 8 对和 32 对，合计 40 个测量对。未主动清空文件缓存。窗口、GPU 回归与 CPU 基准串行运行。

下面是各轮指标的中位数，括号是单轮收敛的范围。固定 16 个区块、10 万行、4 个 I/O 线程和每帧 2,048 行提交上限。先核对完整查询的实体 ID 和顺序，再交替测量 31 次。下表所有左右列均按旧版本、当前版本排列。

| 项目 | `4c3e8479` | `b4286928` |
| --- | ---: | ---: |
| 网格收敛 ms | 16.089（14.494–19.821） | 15.943（14.616–19.561） |
| 网格提交调用 P95 ms | 0.578 | 0.586 |
| 网格卸载 16 块 / 最慢单块 ms | 5.241 / 0.525 | 5.291 / 0.537 |
| 全激活逐行 / 按页查询 µs | 1152.35 / 31.80 | 1157.45 / 31.60 |
| 18,750 行激活时逐行 / 按页查询 µs | 1148.40 / 6.60 | 1156.55 / 6.60 |
| 共享父级收敛 ms | 16.173（14.774–18.954） | 15.980（14.667–20.700） |
| 共享父级提交调用 P95 / 卸载 16 块 ms | 0.589 / 37.213 | 0.594 / 38.704 |
| 19,560 个实体迁移屏障 P50 / P95 ms | 1.314 / 1.558 | 1.313 / 1.618 |
| 迁移含写入 P50 ms / 峰值占用块 | 1.593 / 25 | 1.595 / 25 |

共享父级卸载的中位数增大约 4%，两边每轮范围 31.04–49.60 与 32.56–52.75 ms，40 对中 20 对当前版较慢。迁移屏障中位数近似相同，P95 有波动。这个样本无法确认持续退化。大量关系拆除仍明显贵于普通网格卸载。按页查询保留了分区选择优势，以上时间不能换算成游戏帧率。

单独做 8,192 次迁移采样，另有 4 次预热。每轮迁移 19,560 个实体，共 160,235,520 次，逐个核对代际句柄、位置、原型行址与网格。迁移后最多 25 个块。134–14,837 ms 期间的 129 次进程采样中，私有字节均为 13,615,104，工作集 13,402,112–13,463,552 字节。该结果覆盖这条往返路径，无法排除更长时段或其他工作负载中的瞬时分配和碎片。

```powershell
cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell mesh
cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell linked
cargo run --release --locked -p engine-world --example migration_bench -- 40
cargo run --release --locked -p engine-world --example migration_bench -- 8192
```

## 清理后复验

执行 `pwsh -NoProfile -File scripts/check.ps1 -Suite All -Dlss -ReportName skyway-all-b`。报告位于 `target/tmp/checks/skyway-all-b`。清理前对照使用 `skyway-all-a` 和同一套门槛。两个批次都通过。以下为清理后结果，重复运行和不同特性的重叠用例不相加。

| 入口 | 通过 | 失败 | 跳过或补跑 |
| --- | ---: | ---: | --- |
| 工作区默认测试 | 698 | 0 | 31 个设备测试默认忽略，已用下列专用入口执行 |
| 架构边界、文档、源码卫生 | 13、8、7 | 0 | 各自独立复核，已包括在工作区统计中 |
| 无界面、原生输入、原生音频 | 7、14、5 | 0 | 输入包括单独和附属 HWND 的窗口消息，XInput 使用模拟设备。音频覆盖引擎入口，样例关卡没有音轨 |
| 真机光学契约与 GPU | 1、30 | 0 | 补齐默认忽略的设备测试。GPU 包含交换链、HLOD 往返和超限恢复 |
| 启用 DLSS 的 GPU 套件 | 32 | 0 | 含上行 GPU 的 30 项。本游戏使用原生 TAA |
| Studio | 两场景画质、两条标准基准、一条 VSM 基准、两个窗口 | 0 | 自动退出。已检查实时画面、资产面板和资源退役，未人工操作面板 |

格式、Clippy 及带特性的构建均通过。三条基准的正常负载 `overflow = 0`、`overflow_frames = 0`，无光追实例丢弃。七项 Studio 运行均为零存活、零故障。最后依照发布命令从源码直接生成新的用户目录，重新校验 1,918 帧和全部 19 个迁移帧。索引与解压版一致。该轮 1,697 项资源全部回收，引用检查 1,445,794 次。

## 剩余缺口与优先级

| 优先级 | 已有证据和边界 | 下一步与原因 |
| --- | --- | --- |
| P0　发行前的前台验收 | 逻辑录像、单窗口消息、真实交换链与游戏闭环已通过。无回放运行没有焦点 | 在解锁的交互桌面复验键鼠、焦点、手柄热插拔、镜头手感与退出。手柄逻辑验证不能替代物理设备 |
| P0　独立机器与安装位置 | 同机跨目录、只读文件、最小 PATH 与重新烘焙通过。D 盘写入仍受限，包内只读路径已通过 | 在无 Rust 和仓库的另一台干净 Windows 机器验证首次启动，复查受限环境的缓存性能。未经确认不要调整安全策略 |
| P1　首帧与运行尖峰 | 帧槽等待占主要部分。存在启动和单次途中长帧 | 分开跟踪设备、管线、首次提交和文件读取。对跳变相机后的阴影噪声做连续帧回归。没有数据能把孤立尖峰归到流送线程 |
| P1　区块玩法组件 | 样例按新增名称恢复平台和检查点，卸载重入已通过 | 扩展到多作者项目时，在场景格式中提供稳定对象标识、组件编解码与版本迁移，避免重命名破坏玩法引用。接入多场景切换、状态存档和恢复后再覆盖跨场景引用 |
| P1　依赖声明与发布维护 | 清单和声明的场景、glTF、音频、烘焙数据都可检查。任意 Rust 代码仍可在运行中打开文件 | 增加内容依赖登记和延迟加载覆盖。外部工作区仍需同步引擎依赖补丁。签名、增量更新和发行安装程序没有纳入目录导出 |
| P1　规模和硬件覆盖 | 单卡实测六个配置，池容量充裕。另有单项大规模迁移压力 | 在无硬件光追的设备与其他厂商上验证自动降级。在低预算、慢盘和多角色同时跨区时复查视觉与碰撞。当前通用 GPU 超限用例不覆盖这些组合 |
| P2　宿主扩展 | 当前使用 Windows x64、固定窗口尺寸、静态链接的 Rust 逻辑和一个入口场景 | 按后续项目需要增加窗口模式、跨平台宿主和可选的热加载扩展。现阶段没有引入脚本语言或商业编辑器 |
