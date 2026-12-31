# `engine-player` — 独立游戏的装载、发布与窗口

- **Crate 路径**　[`crates/engine-player`](../../crates/engine-player/Cargo.toml)
- **实现入口**　[运行入口](../../crates/engine-player/src/lib.rs) · [清单](../../crates/engine-player/src/project.rs) · [发布与校验](../../crates/engine-player/src/package.rs) · [游戏线程](../../crates/engine-player/src/session.rs)

## 职责与边界

宿主将一个静态链接的 [GameProject](../../crates/engine-sim/src/game.rs) 与项目清单、窗口、缓存和运行时连接。它独立成包，便于 Windows 构建只引入原生设备和渲染依赖，避免把工作台、录屏器或样例逻辑带进游戏。项目持有玩法与资源声明。新增游戏不在这里写分支。

## 数据流与生命周期

1. [命令行](../../crates/engine-player/src/cli.rs)区分开发、发布、校验与运行。开发时从指定的 `game.json` 读取项目。发布后从 EXE 旁读取 `package.json`。动作表和文件索引都拒绝重复的 JSON 键。宿主核对逻辑标识、动作名与绑定后，调用项目的 `register` 在新注册表中查找入口场景的构建器。
2. 发布者按[场景加载器](../../crates/engine-sim/src/scene/project.rs)的顺序查找场景目录、相对搜索目录和全局资产根。全局根即使位于场景目录内，其回退资源仍发布到 `data/assets`。显式声明 `kind = model` 的资源也收集 glTF 外部缓冲与贴图，已有同文件的普通拷贝记录仍须补齐依赖。CPU 场景构建器和烘焙器生成区块、HLOD、几何及纹理归档。发布前在同卷临时目录重开项目，逐区解码并验证系统图。目标目录必须尚不存在。失败时移除本次暂存，原项目不变。
3. [窗口线程](../../crates/engine-player/src/desktop.rs)在显示前仅解除此游戏 HWND 的输入法上下文，再安装单窗口输入钩子，创建 Surface，持续处理消息。独立游戏只接收动作，避免输入法把移动键和空格组合成文字。解除失败会写入诊断。不会更改系统输入法或 Studio 文本窗口。游戏线程持有运行时、时钟、输入消费者和场景音频。每帧只提交动作和帧计划，读取 `GameFlow`。动作表的 `r` 与 `ctrl` 是不同的键，绑定语义与连按判断归项目。设备复位随 `GameInput` 交给系统。最小化时停止推进且不在恢复时补算暂停时长。
4. 原生关闭、退出动作或测试帧数上限结束循环。先停止输入反馈并排空 GPU，游戏线程退出后再销毁 HWND。开启资源校验时在设备释放后核对生命周期。
5. [帧报告](../../crates/engine-player/src/report.rs)仅在指定输出目录时启用。渲染、反馈和提交各有帧号。帧报告按行序列化，写入换行后即刷新用户态缓冲，外部输入测试可在进程运行期间读取完整行。写入或刷新失败会中止本轮报告。一次同步取图可以跳过上个异步回复的展示，资源校验在读回前单独检查该回复。

### 安装校验和可写目录

发布后复核、安装版启动和安装版 `--verify` 共用一次磁盘遍历的校验逻辑。宿主先检查索引文件本身，再遍历实际的 `data` 目录和 EXE，拒绝链接和 Windows 重解析点。每个文件先匹配索引键及长度，再按块计算 SHA-256。核对过程只消耗本次读取的内存索引，残留条目代表缺失文件。整包通过后才读取项目清单。安装索引不含自身，不能验证发行者身份。

[运行入口](../../crates/engine-player/src/lib.rs)为安装包保留只读归档目录。启动工作线程前，在缓存根和已有的 `baked_dags`、`baked_dags/hlod`、`baked_vtex`、`pipeline_cache` 目录逐一检查实际落点，创建并删除临时文件。缺失的子目录仍按需创建。默认用户缓存不可用时保留安装包读取，禁用派生文件和管线缓存写入。开发运行或显式指定的目录失败时返回错误。报告头用 `packaged` 和 `writable_cache` 标记实际设置。

### 回放和窗口输入

[游戏线程入口](../../crates/engine-player/src/session.rs)在开窗前用同一文件句柄检查录像长度并限制读取量，与解析器共用 `Replay::MAX_SOURCE_BYTES`。解析和请求的截图帧号全部通过后，才采用录像的频率和结束帧。回放时每帧仍排空原生输入，只有录像事件进入 `GameInput`。关闭窗口和 Esc 仍由窗口线程处理。事件单位、时钟范围和容量见[数据布局](../data-structures-and-abi.md#游戏清单安装索引与输入录像)。

[发布准备](../../crates/engine-player/src/package.rs)构建源场景时按已注册骨架收集动作库的相对输入，按路径去重。暂存副本再走相同的加载入口，比较输入集合、绑定次数、长度与 CRC-32，防止漏包后悄悄改用默认图。安装完整性仍由包索引的 SHA-256 校验。仅在游戏回调里动态读取、未注册到场景的文件仍需显式列入清单。

## 修改与扩展

- 清单、索引、回放各自带版本。新增字段同步[格式表](../data-structures-and-abi.md)、[发布脚本](../../scripts/export-game.ps1)及旧版本处理。输入设备映射归 [engine-input](engine-input.md)，动作与时间语义归 [engine-sim](engine-sim.md)。
- 支持新文件类型时补齐外部依赖收集、同名冲突、越界和损坏用例。项目自定义 Rust 代码读取的文件须显式列出。新增磁盘缓存时同步检查启动前探测的目标目录。
- 变更渲染选项时检查 [RenderOptions](../../crates/engine-render-api/src/config.rs) 的实际选择及硬件能力。用同路线的 GPU Pass 和反馈数据核对实际执行路径。

Windows 图形进程可能活得比启动它的输出管道更久。退出时先完成资源检查并写出请求的 `validation.json`，再向控制台报告。已断开的输出管道只影响提示，不能中断窗口销毁或掩盖原始退出码。显式指定的报告与缓存路径失败仍返回错误。[导出门禁](../../games/skyway/check-export.ps1)会关闭标准输出，在独立窗口检查四帧提交、引用和退役。

## 验证与排障

```powershell
cargo test --locked -p engine-player --lib
cargo tree --locked -p engine-player -e normal
```

[CPU 用例](../../crates/engine-player/src/package/tests.rs)用独立的数据项目检查清单、模型依赖和索引损坏，在 Windows 下还检查目录冲突及缓存隔离。用[发布与独立启动步骤](../game-projects.md)复验只读目录、无工具链环境、无缓存启动及显式输出错误。项目找不到时区分开发清单路径与安装目录，文件哈希不符时重新发布完整目录。首帧慢先分离驱动管线编译、缓存初始化与逐帧时间。实测范围见[游戏验收](../game-validation.md)。
