# scene-shared · 旧场景怎样共用时钟、景物和角色装配

[当前模块索引](../modules.md) · [当前场景 Afterlight](../modules/scene-afterlight.md) · [历史包清单](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/Cargo.toml)

> 本文记录 [`15b50f0`](https://github.com/re-define/new_rust_engine/tree/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared) 的实现。这个包已从当前工作区移除。下文源码链接固定在该版本，实验结果以各报告标注的版本为准。

旧版的 Highpass、Greenreach 与 Switchyard 都需要日夜变化、地面和能播放动作的角色。这个包把几种重复的装配方法集中在场景层。读旧报告时最有用的是分清**谁给规则、谁持有状态、谁执行模拟**。可以从下面三个对象开始。

## 一轮日夜为什么只采样一次

[SceneClock](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/lib.rs#L26) 接收游戏时间增量。指定时刻时直接采用覆盖值，否则在开启循环时按周期推进并回绕。视频可以改变一轮昼夜占用的时长。[天体采样](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/day_night.rs#L28) 同时算出太阳、月亮和这次要用的光照参数。发布函数将结果写入 World 的 `CelestialFrame`，还把同一次采样交给相机。

[Daylight 系统](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/lib.rs#L102) 在流送提交之后、预模拟之前读取这份资源。场景创建的主光与天空补光带不同标记，系统按标记提交旋转、颜色和强度。相机看到的天体方向与投影使用的光源因此来自同一时刻。修改时间倍率时，先比较两处输入，再判断是采样不同步还是着色差异。

当前 [通用场景时钟](../../crates/engine-runtime/src/scene/clock.rs#L17) 保留了推进和发布职责，具体采样函数由场景给出。[Afterlight 天空](../../scenes/afterlight/src/sky.rs) 使用自己的方向光和环境参数，不能拿旧版两盏光的结构推算当前光源数。

## 一棵树为何需要两件网格

[Tree::load](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/landscape.rs#L88) 分开读树干与树冠，先合并边界，再用同一高度和半径生成风动权重。否则两件网格各自使用自己的底部和高度，树枝可能与叶片分离。[plant](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/landscape.rs#L131) 把期望树高换成统一缩放，并按模型底部修正树脚。两件部件共享变换，同时保留独立材质。

树干和树冠都进入共享行，保留风动、投影和簇级细节资格。[区块目录](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/landscape.rs#L48) 另有仅在细节层出现的景物。由此可以区分“这棵树是否还能被表示”和“这一帧画的是哪些簇”。[历史回归](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/landscape.rs#L172) 检查了共享资源和标记。高处树冠切换的实验见 [Greenreach](scene-greenreach.md#树木切换对照)。

## 看见四件外壳，为什么只更新一次动画

[Courier 装配](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/couriers.rs#L14) 先读取共享动作库并创建 [角色骨架与外壳](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/mannequin.rs#L8)，再向场景提供的回调索取出生位置、配色和行为。第一个可见实体持有角色控制器和动画实例，其余部件挂到主体，使用主体的骨骼姿态。四个外观部件可以形成四个渲染实例，却共用一份移动状态和姿态求值。

第一名角色还有一项专门验证。[手臂碰撞与关节](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/couriers.rs#L94) 用运动学父体跟随骨骼，动态子体通过关节锚点相连，再把反应部分混回姿态。后续一部分角色带普通姿态频率上限。因此从旧报告中的角色数不能直接推出刚体数、求值次数或绘制数。

## 如何复核这段历史

旧版 [确定性随机序列](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/random.rs#L2) 便于重现景物分布。对照 [Highpass](scene-highpass.md) 看路线和动态道具，对照 [Switchyard](../traversal.md) 看动作触发。当前等价的多部件示例是 [Pico 外壳共享姿态](../../scenes/afterlight/src/dispatch.rs#L158)，但角色、骨架和路线已经改变。

在任意包含此提交的本地仓库中可以直接读取实现，无需切换当前分支。

```powershell
git show 15b50f0:scenes/shared/src/lib.rs
git show 15b50f0:scenes/shared/src/couriers.rs
```
