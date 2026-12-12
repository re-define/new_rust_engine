# scene-shared · 日夜状态与场景灯光控制

[运行手册索引](../modules.md) · [包清单](../../scenes/shared/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

`SceneLightRig` 是场景构建器交给 Studio 的日夜状态。它保存太阳、天空补光和可选局部灯的带代次句柄、时刻、周期和审计镜头。共享层不创建道路、角色或实体布局。

## 执行顺序

1. 调用 `update_day_night` 时优先使用指定小时。启用昼夜循环才按 dt 和周期推进时间，并回绕到一天。录像可先通过 `apply_video_duration` 单独设置周期。
2. `sample_celestial` 从当前时刻得到太阳、月亮、主光方向、颜色和强度等 `CelestialFrame` 数据，供相机和灯光在同一帧使用。
3. 根据方向更新主光世界旋转，再通过 `component_mut::<LightComponent>` 修改主光和补光。失效句柄不会取得可写灯光。局部灯按各自组别应用亮度系数。
4. Studio 把天空结果传入摄像机和帧调度。快照按主投影光的标记选择方向光。点灯单独保留所属实体 ID，供检查器或渲染诊断使用。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-world](engine-world.md) |
| 上层使用者 | [scene-highpass](scene-highpass.md)、[citadel-studio](citadel-studio.md) |

[lib.rs](../../scenes/shared/src/lib.rs) · [day_night.rs](../../scenes/shared/src/day_night.rs)

## 排查和验证

若相机天空和物体阴影方向不一致，检查两者是否来自同一时刻的采样。固定太阳只冻结日夜推进，运行中的 NPC、粒子和风场仍会改变画面。

运行 `--flicker-audit` 对照固定太阳和变化太阳，再关闭人群和粒子以隔离动态物体贡献。记录镜头进度与初始小时，确保两次测量可比。

```powershell
cargo check --locked -p scene-shared
cargo test --locked -p engine-runtime
```
