# `player-skyway` — Skyway Relay 可执行入口

- **所属层级**　Layer 5
- **Crate 路径**　[`games/skyway/player`](../../games/skyway/player/Cargo.toml)
- **实现入口**　[main.rs](../../games/skyway/player/src/main.rs) · [Cargo.toml](../../games/skyway/player/Cargo.toml)

## 职责与边界

此二进制只将 [Skyway](game-skyway.md) 静态链接到 [engine-player](engine-player.md)。独立编译目标把应用入口与纯 CPU 玩法库隔开，保持玩法测试无需打开设备。Windows Release 使用图形子系统，双击游戏不会额外开启控制台。

## 数据流与生命周期

`main` 只调用 `engine_player::run::<game_skyway::Skyway>()` 并返回退出码。[宿主](../../crates/engine-player/src/project.rs)先把[游戏清单](../../games/skyway/game.json)的 `logic` 和动作名与[已链接项目](../../games/skyway/src/lib.rs)的 `LOGIC`、`ACTIONS` 核对，再调用 `Skyway::register`。此时[入口场景](../../games/skyway/route/scene.json)的 `builder` 才能找到 `relay` 构建器。构建器安装关卡、角色、系统和 HUD，二进制入口无需知道 ECS 或设备事件的顺序。

发布时宿主按 `export.executable` 复制和命名，磁盘文件名必须与索引一致，允许 ASCII 字母大小写差异。无参数启动出错时宿主显示错误窗口，带参数时可捕获标准错误和退出码。

## 修改与扩展

新应用可以直接仿照这个包，依赖自己的游戏库和 `engine-player`。把应用包名登记到工作区和清单 `export.package`，二进制目标使用同名。共享功能放入对应的通用包，场景注册、动作和规则放入项目库。脚本、清单及路径要求见[新建项目](../game-projects.md)。

## 验证与排障

```powershell
cargo build --release --locked -p player-skyway
cargo tree --locked -p player-skyway -e normal
cargo run --locked -p player-skyway -- --project games/skyway/game.json --assets assets --verify
```

开发校验应输出 `Verified skyway with relay-v2`。逻辑或动作不匹配时先确认游戏库、清单与动作资源来自同一版本。用[发布脚本](../../scripts/export-game.ps1)生成静态 MSVC 运行库版本。独立目录下直接给 EXE 传 `--verify` 会额外核对发布索引，全程无需窗口或 GPU。通过后仍需在仓库外启动窗口，检查实际出图、通关和退出，见[独立游戏验收](../game-validation.md)。
