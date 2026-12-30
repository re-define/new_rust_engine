# `game-skyway` — 跨区平台跳跃的玩法库

- **所属层级**　Layer 5
- **Crate 路径**　`games/skyway`
- **实现入口**　[项目注册](../../games/skyway/src/lib.rs) · [关卡](../../games/skyway/src/course.rs) · [玩家和动作](../../games/skyway/src/runner.rs) · [系统](../../games/skyway/src/systems.rs) · [HUD](../../games/skyway/src/hud.rs)

## 职责与边界

[游戏清单](../../games/skyway/game.json)选择 `relay-v1` 逻辑和[路线场景](../../games/skyway/route/scene.json)。本包负责关卡、玩家、动作语义、检查点和 HUD。库只访问 CPU 领域模块，不持有 HWND、GPUI 或渲染设备。独立程序在 [player-skyway](player-skyway.md) 装配。

## 数据流与生命周期

关卡沿负 Z 轴排列九段 12 m 的平台，从首段中心到远端中心 96 m。两侧的楼群、穹顶、地表和平台外观进入静态渲染页。平台、两侧立柱与横梁的碰撞代理随区块激活。角色根实体持有 `Player`、`MoverComponent` 和 `UafInstance`，其他网格通过 `AgentPart` 和 `SkinComponent` 共享根姿态。`Run` 只保存代际句柄与本局状态。

| 阶段与系统 | 生产和消费 |
| --- | --- |
| `PreStreaming / RunControl` | 处理暂停、重开、退出或掉落。传送后等待真实平台，申请重置历史 |
| `StreamingCommit / BindStreamedPlatforms` | 只看新增名称组件，恢复区块所带的 `Platform` 和 `Checkpoint`，重访不沿用旧句柄 |
| `PreMovement / MoveAndJump` | 按相机水平基向量生成运动输入，落地时按跳跃键，通过 `PlayerInput::pulse` 在项目定义的槽位交付动作。Mover 在固定步消费，由物理查询决定支撑 |
| `LateTransform / PlatformContact` | 累积移动事件，角色在激活检查点中心落稳时发布 `Touch` |
| `CheckpointAndGoal` → `FollowCamera` | 独立消息游标推进检查点、折返和完成状态。相机用半径 0.19 m 的扫球避开立柱和横梁，立即收回，离开遮挡后渐进恢复 |
| `RelayHud` | 提取时组合进 `HudFrame`。显示距离、方向、检查点、坠落、暂停与通关 |

## 修改与扩展

- 改关卡先保证可见尺寸与物理形状一致。`DECK` 名称只用于本项目重建组件，不要求引擎认识平台。变更间距后重算两程跳距并调整[输入录像](../../games/skyway/route-input.json)。
- 角色用项目资源里的 glTF、骨架和动作库。更换角色时一起检查关节名、蒙皮姿态、胶囊和脚底高度。
- 新行为在 `register` 里设置阶段及必要顺序。`inspect` 只负责导出可选诊断，不能写游戏状态。调整按键要同步初学者提示和回放。

## 验证与排障

```powershell
cargo test --locked -p game-skyway --lib
```

[CPU 回归](../../games/skyway/src/tests.rs)覆盖烘焙后往返、故意漏跳、真实支撑、高频边界折返和冷区重开。[窗口验收](../../games/skyway/verify.ps1)检查平台代次、缺口、相机、HLOD、预算和退出。丢碰撞时先对齐区块驻留、平台激活位和查询支撑，再检查 Mover 步数。`visual_mask` 按当前可见静态页的原始来源与平台中心计算。CPU 测试单独从实际快照反查，区分渲染选页与碰撞实体。命令和实测见[游戏验收](../game-validation.md)。
