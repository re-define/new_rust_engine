# `engine-audio` — 场景音频与游戏时间事件

- **所属层级**　Layer 0
- **Crate 路径**　[`crates/engine-audio`](../../crates/engine-audio/Cargo.toml)
- **实现入口**　[事件协议](../../crates/engine-audio/src/lib.rs) · [清单](../../crates/engine-audio/src/plan.rs) · [时间线](../../crates/engine-audio/src/timeline.rs) · [原生输出](../../crates/engine-audio/src/native.rs)

## 职责与边界

场景作者登记音频和时间，仿真决定哪一帧发送事件，交互宿主控制播放。设备有独立线程、解码依赖与关停顺序，因此协议和输出放在同一独立包中，用 `native` 特性隔离设备。默认构建只保留清单、校验和调度，无工作区依赖。

Studio 的 `ui` 特性和 Windows [独立宿主](engine-player.md)可启用 [Kira](https://docs.rs/kira/0.12.6/kira/) 和 CPAL 默认设备。无界面、烘焙与录屏不会打开声卡或给 MP4 混入音轨。空场景无需音频目录。这里提供立体声播放与声像控制，暂未提供三维声源定位、遮挡计算和房间混响。

## 数据流与生命周期

Studio 在设备异常时记录错误并允许静音操作。独立宿主对已声明的音频要求打开成功，设备、队列或消息丢失会将错误返回游戏进程。两者都在游戏暂停时同步混音器状态。

1. [场景注册表](../../crates/engine-sim/src/scene/registry.rs) 读取清单时检查语法，在装载时解析真实路径并为这个世界安装 `AudioTimeline`。音频文件必须位于场景目录内。直接传入文件名 `scene.json` 时，以当前目录作为场景根。缺文件或路径越界会报告具体片段并拒绝加载。烘焙按相对路径复制，同一文件引用复制一次，最后发布清单。
2. [仿真帧](../../crates/engine-sim/src/sim_runtime/frame.rs) 在游戏时间推进且世界系统执行成功后，将到期的 `AudioEvent` 批量发送到世界消息总线。调度与派发共用绝对游戏秒，舍入到最近的纳秒。`has_due` 只读检查最早事件。`drain_due` 按时间和登记序号从有序表取出截至帧末的全部事件，同一纳秒按登记顺序派发。第一个推进帧包含零点，过去时刻在下一推进帧触发。预热和暂停冻结时间，单步可触发，切镜不重放。
3. [Studio](../../apps/citadel-studio/src/interactive/audio.rs) 和[独立宿主](../../crates/engine-player/src/session.rs) 使用各自的 `MessageCursor`。若丢失历史，Studio 先停止遗留声部，再转交仍在窗口内的事件。独立宿主返回错误。设备回调不访问 ECS。
4. [混音器](../../crates/engine-audio/src/native/mixer.rs) 在打开场景时为每个片段 ID 准备播放参数。短音效按规范文件路径预解码一次，多个 ID 共享采样，各自保留音量、声像、速率和循环设置。流式片段在工作线程接到播放事件时打开文件。播放成功后，[声部](../../crates/engine-audio/src/native/voice.rs) 接管事件的 ID，供后续暂停、跳转和停止操作匹配。手动暂停的片段不会随游戏恢复而误播。
5. 播放线程每批命令前和空闲等待超时后都检查设备错误并回收已完成的声部。空闲时仅在出现错误或声部数量变化后更新共享状态。单个解码错误保留其他声部。队列过载会停止本场景输出，防止丢失停止命令后持续循环。切场景先关闭旧通道并等待工作线程退出，销毁混音器。加载或回滚均重新开始该场景的时间线，旧票据失效。

Kira 0.12.6 的回调分别取出暂停与恢复请求，固定先处理暂停。一次回调前可能送来多批命令。暂停时，声部先用 `resume_at` 的最长相对延迟（`Duration::MAX`）覆盖尚未消费的恢复请求，再发出零时长暂停。`WaitingToResume` 期间采样位置冻结，显式恢复覆盖延迟并按 5 毫秒淡入。已停止的声部不会重新启动。手动暂停只作用于收到命令时已存在的声部，随后新建的同名声部仍受游戏暂停控制。

事件精度为推进游戏时间的帧。缓冲、解码、设备延迟会影响实际听到的时刻。播放速度由 `rate` 决定。游戏暂停时单步触发的声部在恢复后发声。

| 资源 | 限制 | 超限行为 |
| --- | --- | --- |
| 场景片段、待触发事件 | 256 个片段，4,096 个事件 | 清单或新增调度返回错误。取消或派发后释放事件名额 |
| 缓存 | 单文件 16 MiB，场景共 128 MiB，按解码帧估算并复核 | 报告片段错误。长文件使用 `stream: true` |
| 同时播放 | 最多 64 个声部，其中流式最多 8 个 | 拒绝新的播放，已播放声部继续 |
| 交互提交 | 最多积压 8 批，每批至多 4,096 条 | 当前场景停用输出，诊断见 `audio status` |

## 修改与扩展

把自己的 `bell.wav` 放到场景内的 `audio` 目录。将下面对象的 `audio` 成员添加到场景的 `scene.json`，同时保留原有构建器、相机等字段。

```json
{
  "audio": {
    "clips": [
      {"id": "bell", "file": "audio/bell.wav", "gain_db": -9.0, "pan": 0.0, "rate": 1.0, "stream": false, "looped": false}
    ],
    "cues": [
      {"at_s": 2.5, "event": {"op": "play", "clip": "bell"}}
    ]
  }
}
```

每个 `id` 唯一，长度 1–64，只含小写 ASCII 字母、数字、下划线或连字符。路径用 `/`，支持 WAV PCM、MP3、Ogg Vorbis 和 FLAC。`gain_db` 范围 −60 至 0，默认 0 dB。`pan` 从 −1 左到 1 右，默认居中。`rate` 范围 0.25–4，默认 1。`looped` 和 `stream` 默认关闭。清单省略 `audio` 仍可按原方式加载。

游戏逻辑可在已注册 `bell` 的场景中登记和取消事件，或者直接发出即时消息。票据只对尚未派发的事件有效。

```rust
use engine_sim::authoring::{AudioEvent, AudioTimeline, World};

fn enter(world: &mut World) -> anyhow::Result<()> {
    let timeline = world.resource_mut::<AudioTimeline>()
        .ok_or_else(|| anyhow::anyhow!("missing scene audio"))?;
    let ticket = timeline.schedule(8.0, AudioEvent::play("bell"))?;
    if timeline.cancel(ticket) {
        timeline.schedule(9.5, AudioEvent::play("bell"))?;
    }
    world.send_message(AudioEvent::play("bell"));
    Ok(())
}
```

控制台命令与清单操作共用场景片段 ID。多次播放可重叠，片段级控制作用于该 ID 的全部活跃声部。

| 控制台 | 清单事件 `op` | 作用 |
| --- | --- | --- |
| `audio list`、`audio status` | 只读查询 | 查看 ID、游戏时间、活跃声部、启动次数及最近错误 |
| `audio play bell`、`audio at 2.5 bell` | `play` | 即时播放或在游戏时间 2.5 秒播放 |
| `audio pause bell`、`audio resume bell` | `pause`、`resume` | 暂停、恢复这个片段 |
| `audio stop bell`、`audio stop-all` | `stop`、`stop_all` | 停止当前片段或所有声部，保留未来事件 |
| `audio seek bell 0.2` | `seek`，字段 `seconds` | 从片段起点定位，须小于片段时长，最大 86,400 秒 |
| `audio volume bell -12`、`audio master -6` | `volume`、`master`，字段 `gain_db` | 片段音量也作用于后续播放，主音量覆盖整个混音 |

新增事件要同步枚举、边界校验、混音执行和用例。需要控制台入口时再扩展 [命令协议](../../crates/engine-telemetry/src/bridge.rs) 和 [解析器](../../crates/engine-ui/src/studio/console/command.rs)。设备类型留在原生模块。

升级 Kira 时核对 `resume_at` 与 `resume` 是否仍共用一个只保留最新请求的槽、相对延迟是否仍按剩余时长递减。复跑静态和流式混音用例，确认暂停整段静音、恢复后的采样位置和淡入曲线，以及停止后声部回收。

## 验证与排障

- `cargo test --locked -p engine-audio --features native` 检查满队列跨纳秒边界派发和未来票据取消。[内存混音](../../crates/engine-audio/src/native/tests.rs) 验证同批与跨批暂停顺序、静音和恢复淡入、停止后新建同名声部、同文件多 ID 的音量隔离、跳转静音区、循环、并发上限和流式回收。此套件无需声卡。
- `cargo test --locked -p engine-sim` 使用本页的示例清单测试烘焙与重载，验证游戏时钟和上面的 Rust 示例。
- 在有输出设备的机器上，用自己的短测试片段执行 `cargo run --locked -p engine-audio --features native --example audio_probe -- path/to/short.wav`。探针以 −36 dB 播放两次，各自在 0.25 秒触发，要求 15 秒内自然结束。两次均须 `starts=1`、`playing_or_paused=0`、`errors=0`。
- 听不到声音时先检查 `audio list`，再用 `audio status` 核对游戏时间、是否暂停和解码错误。若更换输出设备，重载场景重新打开默认设备。参见[实测记录](../validation.md)和[仿真手册](engine-sim.md)。
