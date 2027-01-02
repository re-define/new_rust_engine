# 从项目到独立游戏

引擎提供项目接口、可链接的 [Windows 宿主](modules/engine-player.md)和发布工具。场景、逻辑、按键、资产和具体可执行文件由各项目维护。检查这条接口链可以直接在引擎根目录运行 `cargo test --locked -p engine-player --lib`。[测试夹具](../crates/engine-player/src/package/tests.rs)在临时目录中创建数据、验证和销毁。

## 建立项目

1. 新建 `game-*` 库和 `player-*` 二进制包。库依赖 `engine-sim`。入口只链接项目库与 `engine-player`，`main` 返回 `std::process::ExitCode`，直接调用 `engine_player::run::<项目类型>()`。
2. 在库中实现 [GameProject](../crates/engine-sim/src/game.rs)。`LOGIC` 是静态链接逻辑标识，`ACTIONS` 列出必需动作，`register` 向空的 `SceneRegistry<SceneClock>` 登记场景构建器。重复注册会报错。可选 `inspect` 只在记录帧时读取世界。
3. 创建 [game.json](../crates/engine-player/src/project.rs) 和 [scene.json](../crates/engine-sim/src/scene/project.rs)。`logic` 必须等于项目的 `LOGIC`。`entry` 指向子目录中的 `scene.json`，其 `builder` 必须已注册。`export.package` 和 Cargo 二进制目标同名。字段和版本规则见[格式说明](data-structures-and-abi.md)。
4. 在场景构建器中创建实体、组件和资源。用 [Schedule](../crates/engine-world/src/ecs/schedule.rs) 声明控制、流送提交、移动意图、接触处理和跟随相机的时序。每帧从 `GameInput` 取动作，经世界消息传递结果，写 `GameFlow` 控制暂停、镜头历史和退出。
5. 需要流送的场景将内容交给 `publish_cells`。使用 `needs_source_cells` 判断是否还要生成蓝图。烘焙包运行时仍须用稳定标识注册材质、模型与碰撞形状。对重新发布的实体重装玩法组件。不能把初次加载的实体句柄固定为检查点。
6. 使用 `WorldExtractor` 向快照追加 [HudFrame](modules/engine-hud.md)。不要直接访问 GPU 设备。音频片段和定时事件声明在[场景音频计划](modules/engine-audio.md)中。没有音频片段时宿主不开设备。
7. 先做 CPU 回归，再发布到新目录。用操作序列覆盖真实移动、卸载重返和退出。把项目专属断言留在项目目录。随引擎维护的项目还要更新[模块索引](README.md)和[分层检查](../crates/engine-runtime/tests/module_boundaries.rs)。

### 项目外部依赖

游戏可以有自己的 Cargo 工作区和锁文件。独立工作区用相对路径引用所需的引擎包，保持 `engine-player` 与项目使用的 `engine-sim` 来自同一个引擎版本。依赖版本可参考[引擎的工作区根清单](../Cargo.toml)。独立工作区必须在自己的根清单中同步 `[patch.crates-io]` 的 `ash` 来源，Cargo 只使用当前工作区根的补丁。首次运行 `cargo generate-lockfile` 后将项目的 `Cargo.lock` 纳入版本控制，发布时保持 `--locked`。无需把游戏加入引擎的成员表。

### 动作和移动

动作由 [Binding](../crates/engine-sim/src/game.rs) 的蛇形命名值组成。例如 `"jump": ["space", "pad_a"]` 允许键鼠和手柄分别触发跳跃。按住任意一个来源时，松开另一个不会提前结束。可以把 `pad_a` 与 `space` 拆给不同动作。左摇杆提供 `stick_up/down/left/right` 四个正向分量。相机直接读取每帧的 `look` 和 `wheel`，右摇杆已按视图时间积分。焦点丢失或事件缓冲溢出时清空状态。

如需冲刺、滑铲和蹬墙，项目库可以单独依赖 [engine-parkour](modules/engine-parkour.md)。项目把动作映射到槽位，将世界空间输入方向、朝向和按键一同交给移动器。角色模型、骨架和 [UAF 动作库](modules/engine-uaf.md)由项目选择。

### 资源如何纳入发布包

- 项目代码直接读取的模型和其他文件列在 `game.json` 的 `assets` 中。角色动作库通过 `MotionBank::load_from_assets(资产根, 相对目录)` 加载并注册到场景，导出器自动收集它实际读取的文件，见[发布契约](modules/engine-player.md)。发布脚本的 `-Assets` 选择开发资产根，省略时取项目清单旁的 `assets` 目录。应用代码必须使用传入的根目录。
- 场景声明的资源按场景目录、相对 `asset_roots` 和全局资产根解析。模型的外部图像和缓冲区由[共同的 URI 解析器](../crates/engine-assets/src/gltf_loader.rs)收集。场景音频文件由烘焙器按相对路径复制。
- 引用必须在所属目录内，不能用盘符、网络 URI、上级路径或 Windows 设备名。暂存目录中会重建 CPU 场景，解码全部区块和远景归档，再按最终资产注册表生成 `.ndag` 和 `.vtex`。暂存失败时不发布半成品。
- 自定义逻辑可以任意打开文件，工具无法静态推断所有条件分支。对延迟读取的文件也要显式登记，并在脱离开发目录后触发对应动作。

## 发布 Windows x64 目录

[发布脚本](../scripts/export-game.ps1)从清单读取 Cargo 包名，只构建对应二进制。构建指定 MSVC x64、静态 C 运行库、Release 和已锁定依赖。已备齐依赖可加 `-Offline`。发布目标须使用新目录，脚本不会覆盖已有安装。成功时输出 `Ready` 和程序位置。脚本默认用项目旁的 `player/Cargo.toml`，可用 `-CargoManifest` 指向其他入口。[发布构建](../scripts/release-binary.ps1)只采用本次 Cargo 返回的唯一同名二进制，支持自定义构建目录。

在外部项目根目录执行以下命令，假定引擎位于同级的 `new_rust_engine` 目录，清单旁有 `assets` 和 `player`。

```powershell
$game = Join-Path $env:LOCALAPPDATA "Programs/MyGame-$(Get-Date -Format yyyyMMdd-HHmmss)"
pwsh -NoProfile -File ../new_rust_engine/scripts/export-game.ps1 -Project ./game.json -Destination $game
if ($LASTEXITCODE -ne 0) { throw 'Game export failed' }
```

| 位置 | 内容 | 谁写入 |
| --- | --- | --- |
| 开发目录 | Rust 项目、场景清单、素材和测试录像 | 项目开发者 |
| 安装目录根 | 项目清单 `export.executable` 指定的程序和 `package.json` 文件清单 | 发布时一次生成 |
| 安装目录下的 `data` | 游戏清单、区块、静态渲染归档、声明的模型和动作库、几何与虚拟纹理预烘焙数据 | 发布时生成，游戏只读 |
| 本机用户缓存 | LocalAppData 下的 `NewRustEngine`、项目 ID、`cache` 三级目录。存放管线及安装包未包含的派生资源 | 可写时按需生成。安装包已有的几何和纹理直接读取 |
| 测试报告 | 独立的新目录，含参数、帧序列、可选 GPU 时间戳、截图和校验计数 | 仅显式测试时写入 |

把**整个安装目录**复制到其他位置。运行机需要 Windows x64 和[满足能力要求的 Vulkan 驱动](modules/engine-rhi-vulkan.md)。双击 EXE 使用项目默认值。无需工作区、Rust、GPUI、Slang 编译器或开发资产目录。`--verify` 可以在无渲染设备的环境检查文件和 CPU 装载。

开发二进制也能用 `--project` 配合 `--export` 发布，但普通的动态 MSVC 构建可能依赖额外的运行库。正式交付使用上面的脚本。安装清单检查丢失和改写，不承担发行签名责任。

`--verify` 不创建运行缓存。发布版直接从安装包读取烘焙数据。默认缓存不可写时，程序输出诊断并只使用包内归档和内存，下一次启动可能需要重建管线。开发模式没有已验证的安装包，默认缓存失败会报错。

手动提供 `--cache` 时程序会检查目录能否创建、写入并清理临时文件。若报错，检查当前账户的可写路径。`--no-cache` 可单独关闭派生缓存的写入。显式指定的 `--report` 仍需可写目录。两种输出均须位于安装目录之外。

## 发布验收

1. 在引擎工作区检查 [CPU 测试](../crates/engine-player/src/package/tests.rs)。覆盖清单版本、动作绑定、模型与动作依赖、文件丢失或改写、缓存和输出目录冲突。
2. 项目在仓库外发布到新目录，确认脚本已对安装的 EXE 成功执行 `--verify`。移动完整目录后从无关工作目录再验一次，检查是否仍依赖开发资产。
3. 在目标设备启动窗口，分开验证冷缓存、热缓存和 `--no-cache`。用 `--validate` 检查资源引用和退出退役，用新的 `--report` 目录保存帧与截图。单独覆盖标准输出关闭和只读安装目录。
4. 在项目仓库维护玩法回放和预期结果。记录项目版本、设备、驱动、命令、实际渲染路径及失败记录。键鼠、实体手柄和自动回放分别报告。CPU 校验无法证明窗口、输入设备或画面已通过。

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
