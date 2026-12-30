# `player-skyway` — Skyway Relay 可执行入口

- **所属层级**　Layer 5
- **Crate 路径**　`games/skyway/player`
- **实现入口**　[main.rs](../../games/skyway/player/src/main.rs) · [Cargo.toml](../../games/skyway/player/Cargo.toml)

## 职责与边界

此二进制只将 [Skyway](game-skyway.md) 静态链接到 [engine-player](engine-player.md)。独立编译目标把应用入口与纯 CPU 玩法库隔开，保持玩法测试无需打开设备。Windows Release 使用图形子系统，双击游戏不会额外开启控制台。

## 数据流与生命周期

`main` 选择项目类型并返回宿主退出码。入口不分发设备事件、不推进 ECS，也不猜测目录。发布时按 `game.json` 的 `export.executable` 复制和命名，磁盘文件名必须与索引一致，Windows 字母大小写差异可接受。无参数启动出错时宿主显示错误窗口，带参数时可捕获标准错误和退出码。

## 修改与扩展

新应用可以直接仿照这个包，依赖自己的游戏库和 `engine-player`。把应用包名登记到工作区和清单 `export.package`，二进制目标使用同名。共享功能放入对应的通用包，场景注册、动作和规则放入项目库。脚本、清单及路径要求见[新建项目](../game-projects.md)。

## 验证与排障

```powershell
cargo build --release --locked -p player-skyway
cargo tree --locked -p player-skyway -e normal
```

用[发布脚本](../../scripts/export-game.ps1)生成静态 MSVC 运行库版本。若打包后启动失败，先运行 `--verify`，再查系统 Vulkan 驱动和缓存写权限。合格标准包括仓库外运行、窗口实际出图、通关和退出，见[独立游戏验收](../game-validation.md)。
