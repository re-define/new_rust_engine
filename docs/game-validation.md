# 独立游戏的发布验收与缺口

[项目开发与导出](game-projects.md)维护项目接口与构建步骤。本页记录 Skyway Relay 的复现实验。[底层引擎基线](validation.md)另行维护。

## 如何复验

在 Windows x64 开发机用 PowerShell 7 发布到仓库外的新目录。下列命令在同一个 PowerShell 进程、仓库根目录逐条执行。每次报告使用独立的新目录。缓存可共享，第一次与后续运行需分开解释。

```powershell
$game = Join-Path (Split-Path $PWD.Path) 'SkywayRelay'
$logs = Join-Path $PWD "target/tmp/skyway-$(Get-Date -Format yyyyMMdd-HHmmss)"
pwsh -NoProfile -File scripts/export-game.ps1 -Project games/skyway/game.json -Assets assets -Destination $game
if ($LASTEXITCODE -ne 0) { throw 'Export failed' }
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/resources" -Cache "$logs/cache" -Validate
if ($LASTEXITCODE -ne 0) { throw 'Resource test failed' }
foreach ($mode in 'hybrid','screen','vsm','hardware') {
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Profile $mode -Report "$logs/$mode" -Cache "$logs/cache" -GpuStride 24
    if ($LASTEXITCODE -ne 0) { throw "GPU test failed for $mode" }
}
foreach ($backend in 'khr-tlas','khr') {
    pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -RayBackend $backend -Report "$logs/$backend" -Cache "$logs/cache" -GpuStride 24
    if ($LASTEXITCODE -ne 0) { throw "Backend test failed for $backend" }
}
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/images" -Cache "$logs/cache" -Capture
if ($LASTEXITCODE -ne 0) { throw 'Image test failed' }
pwsh -NoProfile -File games/skyway/verify.ps1 -Game $game -Report "$logs/performance" -Cache "$logs/cache"
if ($LASTEXITCODE -ne 0) { throw 'Performance test failed' }
```

[验收脚本](../games/skyway/verify.ps1)先复制纯输入记录，在 EXE 所在目录启动进程。子进程 PATH 只保留 Windows 系统目录，启动前后分别核对安装内容。设备不支持硬件光追或 CLAS 时要列出缺失分支，不能把屏幕回退算作硬件命中。

## 交互与回放的边界

手动在安装目录双击程序，拖动鼠标观察门架遮挡、滚轮调距离、键鼠和手柄分别完成跳跃。切出窗口后检查松键，切回时重新按键，再测试断连、暂停、重开、折返、通关、退出。按键见[操作说明](game-projects.md)。

自动回放用 [route-input.json](../games/skyway/route-input.json) 在逻辑输入边界提交按钮、摇杆与鼠标增量。它经过完整窗口、游戏线程、物理和渲染路径，不写世界位置。它无法证明实体按键、焦点切换或物理手柄已经实测。
