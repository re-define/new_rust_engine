# 从项目到独立游戏

一个游戏由项目库、可执行入口、`game.json`、场景和显式资源组成。[Skyway Relay](../games/skyway/game.json) 是可运行的参考实现。下面的命令在 Windows x64 的 PowerShell 7 中从仓库根目录执行。编译环境见[项目入口](../README.md)。

## 先跑通一个项目

```powershell
cargo test --locked -p game-skyway --lib
cargo run --locked --release -p player-skyway -- --project games/skyway/game.json --assets assets
```

沿中心线穿过门架，在橙色边缘前约 1–2 米起跳。经过最远的橙色门架时相机会自动掉头。继续向前穿过来时的门架，回到起点完成 192 米标称路线。掉落会回到最近的检查点。

| 操作 | 键盘和鼠标 | XInput |
| --- | --- | --- |
| 相机相对移动 | WASD、方向键 | 左摇杆 |
| 转动、调节距离 | 左键或右键拖动、滚轮 | 右摇杆转动 |
| 跳跃，空中再按可二段跳，靠墙再按可蹬墙 | 空格 | A |
| 地面或空中冲刺 | Shift | LB |
| 冲刺跳 | 体力条变蓝时按空格 | 体力条变蓝时按 A |
| 蹲下，高速或下坡时滑行 | 按住 Ctrl | 按住 RB 或 X |
| 滑跳 | 滑行中按空格 | 滑行中按 A |
| 空中快速下冲 | 双击 Ctrl | 双击 RB 或 X |
| 攀上台面，到顶时按住蹲键可滑出 | 朝台面移动并按住空格 | 左摇杆朝台面并按住 A |
| 回到检查点 | Q 或 N | Back |
| 暂停或继续 | P | Start |
| 从起点重开 | R | B |
| 暂停或完成时退出 | E、F 或 Tab | Y |
| 随时退出 | Esc、窗口关闭 | 暂停后按 Y |

第一次练习可在起点朝前冲刺，等蓝色 `JUMP NOW` 出现再跳，落地前按住蹲键滑行，再接一次跳跃。中央通道仍能用普通跳跃完成。面向去程，左侧有蹬墙面和低梁，右侧有攀爬台与坡道。底部显示水平速度和三格体力。暂停面板列出组合键。消耗、时机和调参入口见[移动与体力](modules/game-skyway.md#移动与体力)。

动作由 [Binding](../crates/engine-sim/src/game.rs) 的蛇形命名值组成。例如 `"jump": ["space", "pad_a"]` 允许键鼠和手柄分别触发跳跃。按住任意一个来源时，松开另一个不会提前结束。可以把 `pad_a` 与 `space` 拆给不同动作。左摇杆提供 `stick_up/down/left/right` 四个正向分量。相机直接读取每帧的 `look` 和 `wheel`，右摇杆已按视图时间积分。焦点丢失或事件缓冲溢出时清空状态。

## 角色动作与重建

Skyway 在开发和发布时使用同一套 [UAF 动作与骨架绑定](modules/game-skyway.md#动画从输入到画面)。`game.json` 明确列出模型、动作清单、角色配置、`poses.bin` 以及 `traversal` 下的 `jump.bin`、`dash.bin`、`slide.bin` 和 `mantle.bin`。发布目录已有全部运行数据。只有编辑动作时才需要用 Python 3.10 以上版本从仓库根目录重建，脚本只使用标准库。

```powershell
python -X utf8 games/skyway/bake_motion.py
if ($LASTEXITCODE -ne 0) { throw 'Motion bake failed' }
cargo test --locked -p game-skyway --lib
if ($LASTEXITCODE -ne 0) { throw 'Motion regression failed' }
```

将[动作脚本](../games/skyway/bake_motion.py)和生成到 `assets/skyway/runner` 的七份资源一起维护。游戏和城区只共享角色模型。更换动作后重新发布到新目录，运行 `--verify`，按[窗口验收](game-validation.md)分别跑 `-Capture` 和 `-Traversal -Capture`。独立工作区在游戏目录中执行 `python bake_motion.py`，默认写入当前目录的 `assets`。也可以用 `--assets` 指定与导出脚本相同的开发资产根。旧版发布包需整体替换，单独覆盖 EXE 或动作文件会触发完整性检查。

## 发布 Windows x64 目录

```powershell
$game = Join-Path $env:LOCALAPPDATA "Programs/NewRustEngine-Games/Skyway-$(Get-Date -Format yyyyMMdd-HHmmss)"
pwsh -NoProfile -File scripts/export-game.ps1 -Project games/skyway/game.json -Assets assets -Destination $game
```

[发布脚本](../scripts/export-game.ps1)从清单读取 Cargo 包名，只构建对应二进制。构建指定 MSVC x64、静态 C 运行库、Release 和已锁定依赖。已备齐依赖可加 `-Offline`。发布目标须使用新目录，脚本不会覆盖已有安装。成功时输出 `Ready` 和程序位置。脚本默认用项目旁的 `player/Cargo.toml`，可用 `-CargoManifest` 指向其他入口。[发布构建](../scripts/release-binary.ps1)只采用本次 Cargo 返回的唯一同名二进制，支持自定义构建目录。[窗口验收](../games/skyway/player-process.ps1)在安装目录核对 `data/game.json` 的 `export.executable` 与 `package.json` 的 `executable`，拒绝跨目录路径和链接。

| 位置 | 内容 | 谁写入 |
| --- | --- | --- |
| 开发目录 | Rust 项目、场景清单、素材和测试录像 | 项目开发者 |
| 安装目录根 | `SkywayRelay.exe` 和 `package.json` 文件清单 | 发布时一次生成 |
| 安装目录下的 `data` | 游戏清单、区块、静态渲染归档、声明的模型和动作库、几何与虚拟纹理预烘焙数据 | 发布时生成，游戏只读 |
| 本机用户缓存 | LocalAppData 下的 `NewRustEngine`、项目 ID、`cache` 三级目录。存放管线及安装包未包含的派生资源 | 可写时按需生成。安装包已有的几何和纹理直接读取 |
| 测试报告 | 独立的新目录，含参数、帧序列、可选 GPU 时间戳、截图和校验计数 | 仅显式测试时写入 |

把**整个安装目录**复制到其他位置。运行机需要 Windows x64 和[满足能力要求的 Vulkan 驱动](modules/engine-rhi-vulkan.md)。双击 EXE 使用项目默认值。无需工作区、Rust、GPUI、Slang 编译器或开发资产目录。`--verify` 可以在无渲染设备的环境检查文件和 CPU 装载。PowerShell 下让图形子系统程序经过管道并检查退出码。

```powershell
& (Join-Path $game 'SkywayRelay.exe') --verify | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'Game verification failed' }
```

开发二进制也能用 `--project` 配合 `--export` 发布，但普通的动态 MSVC 构建可能依赖额外的运行库。正式交付使用上面的脚本。安装清单检查丢失和改写，不承担发行签名责任。

`--verify` 不创建运行缓存。发布版直接从安装包读取烘焙数据。默认缓存不可写时，程序输出诊断并只使用包内归档和内存，下一次启动可能需要重建管线。开发模式没有已验证的安装包，默认缓存失败会报错。

手动提供 `--cache` 时程序会检查目录能否创建、写入并清理临时文件。若报错，检查当前账户的可写路径。`--no-cache` 可单独关闭派生缓存的写入。显式指定的 `--report` 仍需可写目录。两种输出均须位于安装目录之外。

## 从样例派生自己的项目

1. 在自己的工作区或引擎工作区添加一个 `game-*` 库以及一个同名主目标的 `player-*` 二进制包。参考[项目依赖](../games/skyway/Cargo.toml)和[入口依赖](../games/skyway/player/Cargo.toml)。二进制只调用 `engine_player::run::<你的项目类型>()`，不注册渲染或窗口回调。
2. 在库中实现 [GameProject](../crates/engine-sim/src/game.rs)。`LOGIC` 是静态链接逻辑标识，`ACTIONS` 列出必需动作，`register` 向空的 `SceneRegistry<SceneClock>` 登记场景构建器。重复注册会报错。可选 `inspect` 只在记录帧时读取世界。
3. 复制[清单](../games/skyway/game.json)和[入口场景](../games/skyway/route/scene.json)，分别填写游戏身份与场景内容。`logic` 必须等于项目的 `LOGIC`。`entry` 指向子目录中的 `scene.json`，其 `builder` 必须已注册。`export.package` 和 Cargo 二进制目标同名。字段和版本规则见[格式说明](data-structures-and-abi.md)。
4. 在场景构建器中创建实体、组件和资源。用 [Schedule](../crates/engine-world/src/ecs/schedule.rs) 声明控制、流送提交、移动意图、接触处理和跟随相机的时序。每帧从 `GameInput` 取动作，经世界消息传递结果，写 `GameFlow` 控制暂停、镜头历史和退出。完整示例见[样例系统](modules/game-skyway.md)。
5. 需要流送的场景将内容交给 `publish_cells`。使用 `needs_source_cells` 判断是否还要生成蓝图。烘焙包运行时仍须用稳定标识注册材质、模型与碰撞形状。对重新发布的实体重装玩法组件。不能把初次加载的实体句柄固定为检查点。
6. 使用 `WorldExtractor` 向快照追加 [HudFrame](modules/engine-hud.md)。不要直接访问 GPU 设备。音频片段和定时事件声明在[场景音频计划](modules/engine-audio.md)中。没有音频片段时宿主不开设备。
7. 先做 CPU 回归，再发布到新目录。用操作序列覆盖真实移动、卸载重返和退出。把项目专属断言留在项目目录。随引擎维护的项目还要更新[模块索引](README.md)和[分层检查](../crates/engine-runtime/tests/module_boundaries.rs)。

### 在引擎仓库外开发

游戏可以有自己的 Cargo 工作区和锁文件。独立工作区用相对路径引用所需的引擎包，保持 `engine-player` 与项目使用的 `engine-sim` 来自同一个引擎版本。依赖版本可参考[引擎的工作区根清单](../Cargo.toml)。独立工作区必须在自己的根清单中同步 `[patch.crates-io]` 的 `ash` 来源，Cargo 只使用当前工作区根的补丁。首次运行 `cargo generate-lockfile` 后将项目的 `Cargo.lock` 纳入版本控制，发布时保持 `--locked`。无需把游戏加入引擎的成员表。样例的 CPU 测试优先使用项目内的 `assets` 目录，在引擎工作区内也可共享仓库资产根。

以游戏目录和 `new_rust_engine` 同级为例，在游戏目录执行下面的命令。开发资产放在本项目 `assets` 内。

```powershell
$game = Join-Path $env:LOCALAPPDATA "Programs/MyGame-$(Get-Date -Format yyyyMMdd-HHmmss)"
pwsh -NoProfile -File ../new_rust_engine/scripts/export-game.ps1 -Project ./game.json -Destination $game
```

### 资源如何纳入发布包

- 项目代码通过资产根读取的模型、动作库和其他文件列在 `game.json` 的 `assets` 中。发布脚本的 `-Assets` 选择开发资产根，省略时取项目清单旁的 `assets` 目录。应用代码必须使用传入的根目录。
- 场景声明的资源按场景目录、相对 `asset_roots` 和全局资产根解析。模型的外部图像和缓冲区由[共同的 URI 解析器](../crates/engine-assets/src/gltf_loader.rs)收集。场景音频文件由烘焙器按相对路径复制。
- 引用必须在所属目录内，不能用盘符、网络 URI、上级路径或 Windows 设备名。暂存目录中会重建 CPU 场景，解码全部区块和远景归档，再按最终资产注册表生成 `.ndag` 和 `.vtex`。暂存失败时不发布半成品。
- 自定义逻辑可以任意打开文件，工具无法静态推断所有条件分支。对延迟读取的文件也要显式登记，并在脱离开发目录后触发对应动作。

## 渲染和诊断

| 参数 | 行为 |
| --- | --- |
| `--profile hybrid` | 默认配置。反射先查屏幕，硬件可用时补查。主光阴影与其他二次射线根据设备选择 |
| `--profile vsm` | 强制主光 VSM，其他路径保留自动选择 |
| `--profile screen` | 主光 VSM、局部接触阴影、屏幕空间 GI、反射和透射 |
| `--profile hardware` | 要求硬件交点及主光、局部光硬件阴影。命中后仍可复用通过验证的屏幕照明 |
| `--ray-backend auto/khr-tlas/khr` | 分别选择设备自动决策、CLAS 配 KHR TLAS、标准 KHR BLAS 与 TLAS。参数值三选一 |
| `--report`、`--capture`、`--gpu-stride` | 新报告目录、逗号分隔的从 1 开始的帧号、采样间隔。后两项需要报告目录 |
| `--validate` | 开启引用和容量检查，退出时检查资源退役 |
| `--cache`、`--no-cache` | 指定可写缓存，或只用包内归档与内存。两者互斥 |
| `--frames`、`--fixed-hz`、`--replay` | 限制时长、指定固定频率，或使用独立的逻辑输入录像。录像自带帧率和结束上限 |

独立导出验收命令、各渲染路径的实测证据、已知限制与优先级集中在[游戏验收](game-validation.md)。不要把命令行选择当作硬件分支已经执行的证据。

## 接入前的能力审查

开始本次接入时的基线为 `4c3e8479`。下表记录先做样例时复用的接口和需要补足的责任。

| 现有入口 | 可以直接用 | 项目缺口 |
| --- | --- | --- |
| [ScenePackage](../crates/engine-sim/src/scene/registry.rs)、[scene.json](../crates/engine-sim/src/scene/manifest.rs) | 验证场景、按注册名构建、CPU 与真机加载共用蓝图 | 场景不描述应用版本、启动入口、按键或导出依赖 |
| [离线烘焙](../crates/engine-baker/src/lib.rs) | 生成几何 DAG。场景包另可生成 wcell 与 rpack | 缺少可分发目录、依赖闭包与异机启动检查 |
| [Schedule](../crates/engine-world/src/ecs/schedule.rs)、[世界图](../crates/engine-sim/src/graph/builtin.rs) | 明确阶段、消息和组件生命周期 | 项目自行注册系统，流送实体的组件要随重新发布恢复 |
| [角色控制](../crates/engine-sim/src/sim_runtime/movement/job.rs) | Mover 固定步胶囊移动、支撑检测、UAF 更新和姿态发布 | 项目负责动作意图、检查点、观察相机和重生 |
| [Input](modules/engine-input.md)、[HUD](modules/engine-hud.md) | Win32 消息、XInput 和快照叠加 | 窗口与设备的装配在 Studio，缺少独立宿主和项目动作映射 |
| [Runtime](modules/engine-runtime.md)、[Studio](modules/citadel-studio.md) | 已有 Surface、交互式帧提交、渲染配置与资源退役 | 游戏需要不依赖工作台的窗口、时钟控制和可写缓存 |
