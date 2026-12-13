# scene-shared · 日夜状态与场景灯光控制

[运行手册索引](../modules.md) · [包清单](../../scenes/shared/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`SceneClock` 是 Studio 与场景共用的时钟。它保存时刻、周期、录制时长换算与审计镜头，输出 `CelestialFrame`。太阳和补光实体由具体场景拥有。

## 执行顺序

1. 清单构建器返回时钟。录像可调用 `apply_video_duration` 将周期设为录制秒数乘节奏系数，并按场景最短周期限制。
2. 每帧调用 `publish_daylight`，指定时刻优先，否则在循环启用时根据 `dt` 和周期推进，按 24 小时回绕。
3. `sample_celestial` 一次性求出太阳、月亮、主光方向、颜色、强度和相位。把结果插入或更新到 World 的 `CelestialFrame` 资源，同时返回同一份采样供相机使用。
4. 场景系统按自己的标记查询灯光并提交变换和组件更新。Highpass 的 `Daylight` 在 `StreamingCommit` 与 `PreSimulation` 之间执行。之后的快照提取再选择主投影光。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[scene-highpass](scene-highpass.md) |

[lib.rs](../../scenes/shared/src/lib.rs) · [day_night.rs](../../scenes/shared/src/day_night.rs)

## 排查和验证

若相机天空和物体阴影方向不一致，检查两者是否来自同一时刻的采样。固定太阳只冻结日夜推进，运行中的 NPC、粒子和风场仍会改变画面。

运行 `--flicker-audit` 对照固定太阳和变化太阳，再关闭人群和粒子以隔离动态物体贡献。记录镜头进度与初始小时，确保两次测量可比。

```powershell
cargo check --locked -p scene-shared
cargo test --locked -p engine-runtime
```
