# `engine-parkour` — 可选的固定步跑酷移动策略

- **Crate 路径**　[`crates/engine-parkour`](../../crates/engine-parkour/Cargo.toml)
- **实现入口**　[角色策略](../../crates/engine-parkour/src/lib.rs) · [速度与接触](../../crates/engine-parkour/src/kinetics.rs) · [移动回归](../../crates/engine-parkour/src/tests.rs)

## 职责与边界

项目选择要接入的角色。用 `Parkour::controller(entity, feet, rotation)` 创建带预设的 [Mover](engine-mover.md#项目移动策略)。已有角色可以通过 `set_policy(Some(Box::<Parkour>::default()))` 只安装策略，沿用原来的胶囊和速度。引擎默认移动、场景和独立宿主均不自动安装本包。

预设使用 0.33 米半径、0.49 米胶囊半高、7.5 米每秒跑速、6.4 米每秒起跳速度和 −18 米每二次方秒重力加速度。碰撞体应与胶囊保持一致。场景、按键映射、相机、HUD 和动画资产由调用者提供。

## 数据流与生命周期

将世界空间移动意图写入 `MoverInputCmd.move_intent`，静止冲刺使用 `look_dir`。用 `cmd.actions.set(slot, held, pressed)` 分别提交按住和按下。依照以下槽位映射动作，避免同一输入重复驱动内置跳跃或滑行。

| 槽位 | 地面 | 空中 |
| --- | --- | --- |
| `JUMP` | 普通跳、滑跳或冲刺跳 | 接近墙面时蹬墙，否则可用一次二段跳。持续按住并前进可申请攀爬 |
| `DASH` | 冲刺，保留一次接跳机会 | 一次空中冲刺，继承部分水平速度 |
| `DUCK` | 蹲伏、高速滑铲、下坡加速或攀爬后滑行 | 短时间内双击可下冲一次 |

`plan` 每固定步推进一次。体力上限三格，每 4.5 秒恢复一格。地面冲刺、冲刺跳、二段跳和空中冲刺各耗一格。下冲耗半格。每次腾空首次蹬墙免费，后续每次耗半格，连续蹬墙的垂直速度受疲劳影响。落地重置空中次数，保留剩余体力。60 Hz 下冲刺接跳允许第 18 至 29 步，提前按跳会锁定本次机会。

`velocity` 可在一步内重算。Mover 负责扫掠、净空、攀爬准入与根运动。蹬墙需要物理查询，攀爬需要接入项目提供可用的翻越轨道。`clear_input` 丢弃待处理按键和双击历史。传送重置策略，回滚使用完整 `MoverCheckpoint`。

## 修改与扩展

`mover.policy::<Parkour>()` 只读访问当前角色，`stamina_bars()` 和 `can_dash_jump()` 可供界面取样。修改费用和时窗时同步检查首次按下、边界步、落地和回滚。调整速度或坡面响应时保持速度提案无副作用。

## 验证与排障

运行 `cargo test --locked -p engine-parkour`。检查 30、60、144、240 Hz 呈现下的最终位姿、速度、体力与回滚重放一致。蹬墙失败先查碰撞体类型与躯干高度的射线，低顶无法起跳时先查胶囊起身净空。
