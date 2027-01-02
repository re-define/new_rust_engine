# NewRustEngine

NewRustEngine 用 Rust 2024、Vulkan 和 Slang 构建实时大世界。可以开发独立游戏，在 Studio 检查场景，或用无界面工具烘焙资源和测量画质。

[开发与导出](docs/game-projects.md) · [架构与单帧交接](docs/architecture.md) · [模块与契约](docs/README.md) · [实测记录](docs/validation.md) · [本地检查与运维](docs/automation.md)

## 开发环境

在 Windows x64 的 PowerShell 7 中进入仓库根目录。需要 MSVC、[指定的 Rust 工具链](rust-toolchain.toml)、Vulkan SDK、兼容驱动和可执行的 `slangc`。设备能力见 [Vulkan 后端](docs/modules/engine-rhi-vulkan.md)。DLSS 的 SDK 是可选项，见 [NGX 接入](docs/modules/render-ngx.md)。

## 开发和导出游戏

仓库提供 [GameProject 接口与 Windows 发布工具](docs/game-projects.md)。独立项目提供自己的入口、场景和素材。[跑酷移动策略](docs/modules/engine-parkour.md)可以单独接入角色，包含冲刺跳、蹬墙、滑铲和体力恢复。

在仓库根目录运行 `cargo test --locked -p engine-player -p engine-parkour`，可用临时数据验证发布完整性，复验固定步移动和回滚。

## 使用 Studio 查看场景

```powershell
cargo run --release --locked -p citadel-studio -- --scene afterlight
```

用 `cargo run --release --locked -p citadel-studio -- --scene forest` 打开[白昼森林](docs/modules/scene-meadow.md#白昼森林)。镜头沿林间小径升至树冠上方，再回到林下。全图共 30 万棵树。按 WASD 接管相机，E 上升、Q 下降，按 F 恢复巡游。

启动后应看到 Vulkan 画面和底部控制台。`meadow` 用于观察植被和地形，`afterlight-combat` 展示战斗变体，`showcase` 用于浏览资产引用。也可传入场景目录或清单路径。`--ui-tab assets` 打开资产面板，`--hud` 开启内置叠加。

### 使用控制台

点击命令行或按反引号键输入，回车执行，上下方向键浏览历史。按 Esc 或点击视口后，键鼠和 XInput 手柄由[视口输入模块](docs/modules/engine-input.md)处理。GPUI 负责工作台。资产预览只移动预览相机。

| 操作 | 命令 |
| --- | --- |
| [查看玩家或选中角色的动画与骨骼求值](docs/modules/engine-runtime.md#查看角色动画) | `anim.inspect`、`anim.inspect selected` |
| 查看帮助、查询面板、关闭侧栏 | `help`、`ui list`、`ui hide` |
| 打开资产、分区、控制、环境、GPU 或时间线面板 | `ui assets`、`ui chunks`、`ui controls`、`ui environment`、`ui gpu`、`ui timeline` |
| 控制内置叠加与分项开关 | `hud on`、`hud off`、`hud stats on`、`hud ecs on`、`hud stream on`、`hud crosshair off` |
| 单次查询帧、实体、流送及 HLOD 解码缓存统计 | `stats`、`ecs.stats`、`stream.stats` |
| 切换巡游、暂停、单步、视图与手柄试振 | `tour`、`pause`、`step`、`view lit`、`rumble` |
| 查看音频片段、状态和定时播放 | `audio list`、`audio status`、`audio at 2.5 bell` |

音频命令中的 `bell` 必须先在场景清单中登记，时间单位为场景开始后的游戏秒。例子见[音频接入](docs/modules/engine-audio.md)。添加血条、准星等叠加见[场景 HUD](docs/modules/engine-hud.md)。

## 按任务选择工具

以下命令分别执行离线烘焙、导出新区块包、固定帧数的资源验证与图像采集。烘焙输出目录需要是新目录。可在 [Studio 手册](docs/modules/citadel-studio.md) 查参数组合，在[采集手册](docs/modules/engine-harness.md)查时钟和输出约束。

```powershell
cargo run --release --locked -p citadel-studio --no-default-features -- --bake-dags
cargo run --release --locked -p citadel-studio --no-default-features -- --scene meadow --cook-cells target/tmp/meadow-cooked
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --validate-resources
cargo run --release --locked -p citadel-studio -- --scene meadow --shots target/tmp/meadow-shots --at 0.06 --at 0.45 --at 0.76
cargo run --release --locked -p citadel-studio -- --scene afterlight --system-graphs target/tmp/graphs
cargo run --release --locked -p citadel-studio -- --scene afterlight-combat --record-video target/tmp/combat.mp4
```

### 流送与迁移对照

[世界模块](docs/modules/engine-world.md) 将 64 KiB 空间块与分页组件分开。可流送动态实体远离后按位置休眠，`ecs.stats` 可查看保存与恢复计数。第一个命令比较流送、卸载和按页查询，第二个反复搬移 19,560 个角色并检查位置、行址与块占用。测量条件和局限见[验证记录](docs/validation.md)。

```powershell
cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell mesh
cargo run --release --locked -p engine-world --example migration_bench
```

## 修改与验证

从[模块索引](docs/README.md)找到责任包，先看[接口契约](docs/contracts-and-interfaces.md)和[数据布局](docs/data-structures-and-abi.md)。改动后按[文档规范](docs/writing-guide.md)同步手册。协作与交付见[工程约定](AGENTS.md)，选用套件和高风险场景的对照方法见[本地验证](docs/automation.md)。

```powershell
pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts
pwsh -NoProfile -File scripts/check.ps1 -Suite All
```

推送前的完整检查在本机执行。新克隆先核对已有钩子，再用 `git config --local core.hooksPath .githooks` 接入。带 SDK 的检查、日志位置与失败处理见[本地自动化手册](docs/automation.md)。
