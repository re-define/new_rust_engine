# render-shadow · 主光可见性、簇光追与虚拟阴影页

[模块索引](../modules.md) · [包清单](../../crates/render-shadow/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

先把光源分清。本包为**主方向光**写 `ShadowMask`。只要表面着色能读到该处能看见多少主光，就可以独立改变太阳颜色和材质。路边小灯的可见性属于[局部灯样本](../lighting/direct.md)，离屏墙面的直射在[间接光入口](../lighting/hit-lighting.md)计算。切换主光后端后，画面里仍可能有别的光追工作。

## 谁决定光向和后端

[ShadowView](../../crates/engine-render-core/src/snapshot/shadow.rs#L13)把方向灯的射线方向换成朝向光源的基，先在高精度坐标中对齐投影，再传相机相对量。天空和投影使用同一主光。若日出时太阳和影子方向相反，先核对这两个方向的定义和实际入选的灯。

[系统注册](../../crates/render-shadow/src/schedule.rs#L6)同时列出两条生产路径。[硬件入口](../../crates/render-shadow/src/lib.rs#L141)申请主光查询，[实际需求](../../crates/engine-render-core/src/config.rs#L276)结合配置和能力决定是否启用。[页表入口](../../crates/render-shadow/src/lib.rs#L229)在投影开启且主光未走硬件时录制。支持普通索引网格的阶段和需要簇、网格着色器的阶段另有各自条件。后端选择举例见[装配与执行](../lighting/frame.md)。

## 硬件查询怎样变成掩码

1. 渲染核心把[簇模板](../../crates/engine-render-core/src/cluster_templates.rs)和当前几何组织成[光追场景](../../crates/engine-render-core/src/ray_scene.rs)。模板能重用拓扑。移动实例改变变换，蒙皮或近处风动还会改变顶点以及依赖这些顶点的加速结构。
2. [方向光查询](../../shaders/ray_shadow.slang#L16)从当前可见性恢复接收面。依据材质和正背面跳过无贡献的工作，在主光圆盘内取样，偏移起点后测遮挡。双面叶片不能直接套用单面不透光材料的背光早退。
3. [候选覆盖](../../shaders/ray_coverage.slang#L42)在需要裁切时恢复 UV 和遮罩。表面查询和投影使用不同掩码，发光物可以出现在倒影里又不遮光。原始掩码可由[主光时域滤波](render-denoise.md)稳定后交给直接光。

## VSM 怎样找到该画的投射体

**先看接收面。** [页请求](../../shaders/vsm_mark.slang#L21)由屏幕重建地面位置，选取近级，在混合区域附近还要申请相邻级。远图保留接收位图，以便近页不可用时回退。移动、蒙皮和材质变化会让部分已有页不可复用。分配阶段合并请求和失效结果，得到映射与脏页。

**再从光源方向找遮挡。** [保守覆盖](../../shaders/shadow_views.slang#L40)为偏移和过滤留边。能从太阳方向投到目标区的屋檐即使在相机外也要保留。[簇层级遍历](../../shaders/shadow_nodes.slang#L29)带着近远级掩码下行，[录制剔除](../../crates/render-shadow/src/culling.rs)生成三角簇与体素砖任务。普通网格走[索引批次剔除](../../shaders/shadow_indexed.slang)。两条路径在深度绘制处汇合。

**最后提交完整的一组工作。** 近景与远景各有砖和三角簇两类队列。[容量检查](../../shaders/cluster_shadow_cull.slang#L189)发现某一组装不下时，不能直接绘制队列开头那一截，否则同一片屋檐可能随机缺边。

* 最终输出溢出时，仅重试受影响的近景或远景组。若共享遍历阶段已经丢数据，则近远都需重试。
* [重试](../../shaders/cluster_shadow_cull.slang#L155)改用根层完整覆盖，必要时撤销本次近景静态缓存有效性。仍放不下时跳过受影响的整组，保留失败统计。
* [光栅化](../../crates/render-shadow/src/raster.rs)更新近处脏页和远处深度，合并页面后由[可见性解析](../../shaders/shadow_mask.slang)在接收面比较深度。过滤和回退的细节见[阴影](../lighting/shadows.md)。

## 怎么读一次异常

报告出现 `overflow_frames` 时先看最终 `dropped`，区分触发过重试和重试后仍无完整结果。稳定镜头下页反复重画，要查投射体的旧范围、新范围、实例身份和几何变更。硬件模式下若人一多就变慢，分开看蒙皮顶点、加速结构更新和最后的 `MegaGeometryRayShadows`。只看最后一项会漏掉建场景的时间。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[过载恢复](../../apps/citadel-studio/src/capture/tests.rs#L245)覆盖近远组独立重试。[槽重用与重载](../../apps/citadel-studio/src/capture/tests.rs#L543)检查投射体换位后的缓存。两者均需要设备及场景资源。

```powershell
cargo test --release --locked -p citadel-studio vsm_ -- --ignored --test-threads=1
```
