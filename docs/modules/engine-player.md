# `engine-player` — 独立游戏的装载、发布与窗口

- **所属层级**　Layer 4
- **Crate 路径**　`crates/engine-player`
- **实现入口**　[运行入口](../../crates/engine-player/src/lib.rs) · [清单](../../crates/engine-player/src/project.rs) · [发布与校验](../../crates/engine-player/src/package.rs) · [游戏线程](../../crates/engine-player/src/session.rs)

## 职责与边界

宿主将一个静态链接的 [GameProject](../../crates/engine-sim/src/game.rs) 与项目清单、窗口、缓存和运行时连接。它独立成包，便于 Windows 构建只引入原生设备和渲染依赖，避免把工作台、录屏器或样例逻辑带进游戏。项目持有玩法与资源声明。新增游戏不在这里写分支。

## 数据流与生命周期

1. [命令行](../../crates/engine-player/src/cli.rs)区分开发、发布、校验与运行。开发从明确给出的清单读取。已发布应用从当前 EXE 的位置解析 `package.json`，对 EXE 和 `data` 下的文件逐项比对后才打开项目。
2. 发布者先验证源文件与场景引用，调用 CPU 场景构建器、区块和 HLOD 烘焙器以及 `OfflineBaker`。在同卷临时目录重开项目，逐区解码并验证系统图。目标目录必须尚不存在。失败时移除本次暂存，原项目不变。
3. [窗口线程](../../crates/engine-player/src/desktop.rs)在显示前仅解除此游戏 HWND 的输入法上下文，再安装单窗口输入钩子，创建 Surface，持续处理消息。独立游戏只接收动作，避免输入法把移动键和空格组合成文字。解除失败会写入诊断。不会更改系统输入法或 Studio 文本窗口。游戏线程持有运行时、时钟、输入消费者和场景音频。每帧只提交动作和帧计划，读取 `GameFlow`。动作表的 `r` 与 `ctrl` 是不同的键，绑定语义与连按判断归项目。设备复位随 `GameInput` 交给系统。最小化时停止推进且不在恢复时补算暂停时长。
4. 原生关闭、退出动作或测试帧数上限结束循环。先停止输入反馈并排空 GPU，游戏线程退出后再销毁 HWND。开启资源校验时在设备释放后核对生命周期。
5. [帧报告](../../crates/engine-player/src/report.rs)仅在指定输出目录时启用。渲染、反馈和提交各有帧号。帧报告按行序列化，写入换行后即刷新用户态缓冲，外部输入测试可在进程运行期间读取完整行。写入或刷新失败会中止本轮报告。一次同步取图可以跳过上个异步回复的展示，资源校验在读回前单独检查该回复。

[运行入口](../../crates/engine-player/src/lib.rs)为安装包配置只读几何目录。可写目录通过创建并删除临时文件检查。默认用户缓存不可用时保留安装包读取，禁用派生文件和管线缓存写入。开发运行或显式指定的目录失败时返回错误。报告头用 `packaged` 和 `writable_cache` 标记实际设置。

## 修改与扩展

- 清单、索引、回放各自带版本。新增字段同步[格式表](../data-structures-and-abi.md)、[发布脚本](../../scripts/export-game.ps1)及旧版本处理。输入设备映射归 [engine-input](engine-input.md)，动作与时间语义归 [engine-sim](engine-sim.md)。
- 支持新文件类型时补齐外部依赖收集、同名冲突、越界和损坏用例。项目自定义 Rust 代码读取的文件须显式列出。索引检查完整性，不提供发行者签名。
- 变更渲染选项时检查 [RenderOptions](../../crates/engine-render-api/src/config.rs) 的实际选择及硬件能力。用同路线的 GPU Pass 和反馈数据核对实际执行路径。

## 验证与排障

```powershell
cargo test --locked -p engine-player --lib
cargo tree --locked -p engine-player -e normal
```

用[发布与独立启动步骤](../game-projects.md)复验只读目录、无工具链环境、无缓存启动及显式输出错误。项目找不到时区分开发清单路径与安装目录，文件哈希不符时重新发布完整目录。首帧慢先分离驱动管线编译、缓存初始化与逐帧时间。实测范围见[游戏验收](../game-validation.md)。
