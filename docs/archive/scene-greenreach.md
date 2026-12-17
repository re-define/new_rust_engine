# scene-greenreach · 用河谷和桥上人群分离远景、流送与模拟

[当前模块索引](../modules.md) · [当前场景 Afterlight](../modules/scene-afterlight.md) · [历史包清单](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/Cargo.toml)

> 本文记录 [`15b50f0`](https://github.com/re-define/new_rust_engine/tree/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach) 的实现。这个包已从当前工作区移除。下文源码链接固定在该版本，实验结果以各报告标注的版本为准。

在河谷里，贴着桥面看不到山脊后的树林。升到高空后，远处山坡进入视野，但桥上行人的活动范围不该随之扩展。Greenreach 当时用一条升降路线同时检查这两个目标。本文解释观察方法，版本、设备和数值保留在 [同期实验原表](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/docs/modules/scene-greenreach.md#L41) 与 [分区验证](../partition-validation.md)。

## 为什么同一个镜头里有三套空间规则

[构建入口](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/lib.rs#L24) 先创建河谷，再生成森林和桥面，最后发布区块并安装日夜系统。

1. **河谷提供连续的底面。** [地形与河面](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/basin.rs#L102) 生成常驻网格。[树脚高度](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/basin.rs#L38) 找出实际网格单元中的三角形，插值根部高度。如果直接在树脚处重新求连续地形函数，陡岸上得到的高度可能偏离实际画出来的平面。
2. **树林跟随视野。** [固定候选格与局部种子](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/forest.rs#L75) 让一棵树的位置不依赖区块大小、遍历顺序或角色总数。候选先避开水道、道路和建筑，再按岸线、高度与疏密选择岩石、松树、榕树或留空。近地灌木和主树使用的发布层不同，镜头拉远后能留下主轮廓。
3. **桥上人群跟随模拟中心。** [Runner](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/avenue.rs#L18) 计算角色相对桥中线或端点的径向偏差，取切向前进并向目标跑道修正，形成往返环路。[额外模拟中心](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/avenue.rs#L290) 仅在有人群时设置，镜头移开后仍能覆盖桥面。把人数直接设为零，也会移除这两个中心，不能把两组差值全归给骨骼求值。

[旧清单](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/scene.json) 将高空远景、视野预取、表示层级和各模拟系统的进入退出范围分开配置。高空扩展按视点和预测位置的高度增加远景覆盖，超过上限后停止扩大。镜头横移还受前向覆盖和保留时间影响。只看相机与某棵树的直线距离，无法还原整次选择。

## 树木切换对照

当时的问题是树木越过区块边界后突然变形。原方案在近处使用带风动的树干和树冠，远处切到另一件静态网格。后续将这两件原始部件放到 [共享层](scene-shared.md)，让簇级系统独立决定细节。这样少了一次整棵树的几何替换，同时增加了远景簇遍历和体素处理工作。

比较时单独放一棵树，固定投影、光照、曝光和风相位，等资源稳定后做两次比较。

| 只改变什么 | 对照内容 | 能区分的原因 |
| --- | --- | --- |
| 区块表示层 | 同位置的细节层和远景层 | 两层若轮廓、风动或材质不同，交接时整棵树会跳变 |
| 几何表示 | 正常混合簇与原始三角形参考 | 同一组实例仍可能因体素占用、深度、法线与覆盖方式发生差异 |

轮廓误差看两张掩码中只有一边覆盖的像素占并集的比例。重叠区域再比较法线与亮度，避免把背景像素当成材质误差。[历史单树结果](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/docs/modules/scene-greenreach.md#L61) 中，换成共享行后，所测视角的两层覆盖一致，混合簇与全三角形之间仍有差异。重叠像素集合也随轮廓改变，不能根据法线误差下降就断言亮度同步改善。

若静止稳定、走近才跳，下一步固定几何页的冷热状态再改变距离。冷启动时先见粗级、随后逐级清晰，涉及请求和安装延迟。资源齐备时仍在固定距离跳变，则继续看投影误差阈值与体素着色。可对照当前 [页预取](../modules/engine-render-core.md#几何页预取) 和 [可见性流程](../modules/render-geometry.md)。

## 如何把升降实验拆开读

- [升高再降回桥面](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/apps/citadel-studio/src/capture/tests.rs#L786) 比较原始页、风动行和活动格。升高时远景应增加，下降并稳定后应收回，桥上模拟不应跟着扩大。
- [密集人群压力测试](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/apps/citadel-studio/src/capture/tests.rs#L914) 使用大量角色网格验证传统实例地址范围。共享森林改用层级几何后，树木数量不再等于普通实例槽数量。
- [巡游轨迹检查](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/greenreach/src/lib.rs#L83) 排除相机插值穿过门楣的情况。镜头未碰到门楣，仍需独立检查深度遮挡、渲染页及历史重投影。

今天可以用 [Afterlight 树冠镜头](../../scenes/afterlight/cameras/canopy.json) 和 [登高测试](../../apps/citadel-studio/src/capture/tests.rs#L676) 复查相同的分离原则。两座场景的资源和路线不同，旧报告的帧率不应作为当前场景的验收线。
