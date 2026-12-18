# engine-world · 分区、组件页和阶段提交

[模块索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [World ECS 专题](../world-ecs.md)

一个送货机器人从车站跑向桥头，身后的街区随即卸载。希望它保留当前动作和派送任务，也希望街区里的路灯能整批退出。World 为此把**空间归属、组件布局、活动范围和显示表示**拆开维护。它们共享实体身份，变化的时机各不相同。

## 一个实体有两个位置

[EntityLocation](../../crates/engine-world/src/world/registry.rs#L6)把完整的实体身份关联到两套地址。第一套找空间块，第二套找可选组件。两边各自压紧，行号不要求相同。

```mermaid
flowchart LR
    I["实体号和代次"] --> R["注册表校验"]
    R --> S["分区坐标、块号、空间行"]
    R --> C["组件签名、页、组件行"]
    S --> X["变换、标签与空间索引"]
    C --> Y["同类组件的连续列"]
    C --> A["物理、动画、移动、AI 活动掩码"]
```

[空间行](../../crates/engine-world/src/block_soa.rs)把常用字段分列放在块中，迁移时重算分区局部位置。[组件页](../../crates/engine-world/src/ecs/pages.rs#L95)按组件类型组合建立布局，用行宽估算页容量。场景提供的行可由来源区块拥有整页，运行时行则在相同签名下共享空间。遍历组件只需要匹配签名和页，卸载静态内容也不必逐个穿过整张组件表。

| 动作 | 哪些位置会变 | 调用者应保留什么 |
| --- | --- | --- |
| 修改已有列的值 | 通常行不变，变化时间更新 | 实体号和读者自己的游标 |
| 增删组件 | 可能迁到另一签名，旧页末行补位 | 重新定位需要的组件。批量修改走[批量绑定](../../crates/engine-world/src/ecs/bundle.rs#L36) |
| 运行时角色跨街区 | 更新空间地址。首次从场景层独立出来时还会改变组件归属 | 保留完整身份，不能缓存上一次的空间行 |
| 卸载或销毁 | 回收行、页或实体槽，旧代次失效 | 在应用迟到的异步结果前重新验证身份 |

## 镜头接近车站时

1. **登记来源。** [蓝图与文件](../../crates/engine-world/src/world/partition.rs#L130)提供内存或文件来源。登记后可规划需求，世界里还没有因此出现一整批活跃实体。
2. **计算三种选择。** [视图计划](../../crates/engine-world/src/streaming/view.rs#L124)结合来源、视图和预测判定需要哪些实体层。[独立活动范围](../../crates/engine-world/src/streaming/activation.rs#L29)控制各模拟域。[表示树](../../crates/engine-world/src/representation.rs#L163)选择原始或聚合表示及预热范围。站上天台时能扩大视野覆盖，远楼不必同步开启全部模拟。
3. **准备。** [逐帧入口](../../crates/engine-world/src/world/partition.rs#L185)消费完成的请求、更新目标并安排后续工作。[准备队列](../../crates/engine-world/src/streaming/queue.rs)使用有额度的 IO。读完的行先进入待提交状态。需要确定性定位时另有 `stream_sync_view`。
4. **构建但暂不发布。** [Build::step](../../crates/engine-world/src/world/partition/build.rs#L74)按可用行数和时间分批填写新层。实体号只是预留，组件列仍在构建对象内。时间条件在批内检查，不能把它当成操作系统保证的硬截止。若镜头又转走，[取消](../../crates/engine-world/src/world/partition/build.rs#L62)归还预留对象和块。
5. **完整交接。** [提交层](../../crates/engine-world/src/world/partition.rs#L321)等新层准备好，再按涉及的层替换旧内容。[发布](../../crates/engine-world/src/world/partition/build.rs#L126)建立正式地址、交付组件列并汇入物理事件。此时系统才应查到新对象。某个 IO 请求已完成，不能推出街区已经可见。

这解释了为什么“每秒读了多少字节”和“新街区何时出现”会相差很多。一批内容可能在等构建额度、层交接，或者已经发布但几何资源尚未就绪。逐层检查方法见[流式加载](../streaming.md)。

## 角色离开原区后为何不会消失或复制

[migrate_dirty](../../crates/engine-world/src/world/spatial.rs#L155)收集发生移动的候选。[迁移](../../crates/engine-world/src/world/spatial.rs#L166)复查实体代次和来源，先在目标块创建空间行，再从旧块移除，必要时把末行补到空位并修正被挪动实体的索引。

第一次跨区还有额外工作。原来由场景拥有的角色会记录**来源区、所属层和原始行**，转为运行时持有，并通过 `PromotedActor` 让可选组件脱离原区。以后普通跨区只更新空间位置。旧区卸载时不会带走它，原区重新加载时也能跳过对应的那一行。共享层和覆盖层可能恰好有相同行号，因此来源键必须带层。

[流送顺序](../../crates/engine-world/src/world/partition.rs#L424)还先处理已移动对象的归属，再退役旧来源。否则刚刚应用的物理结果可能把角色带过边界，紧接着旧区卸载又把它删除。[场景挂接](../../crates/engine-world/src/scene_graph.rs)则是独立关系，父子变换不能从同一个分区或组件页推断。

## 谁在本帧执行

[SystemActivity](../../crates/engine-world/src/streaming/activation.rs#L49)分别记录物理、动画、Mover 和 AI。进入和退出可以使用不同距离，避免在边界反复开关。即使刚体求解休眠，只要 Mover 仍需扫掠，[静态碰撞体](../../crates/engine-world/src/streaming/activation.rs#L72)仍可保持供查询使用的物理标志。

[query_domain](../../crates/engine-world/src/ecs/archetype.rs#L350)以及[系统过滤](../../crates/engine-world/src/ecs/schedule.rs#L165)利用页级掩码跳过无工作页。[阶段调度](../../crates/engine-world/src/ecs/schedule.rs#L453)把同阶段任务按显式依赖、组件和资源访问划成可并行批次。独占任务与页作业分开处理。页间可以独立执行，命令按系统和页的稳定顺序合回。

例如 A 修改已有速度列，B 在依赖 A 的下一批读到新速度。若 A 通过 `Commands` 请求创建另一名角色，B 在本阶段尚看不到它。延迟命令在[阶段末](../../crates/engine-world/src/ecs/schedule.rs#L489)才应用。直接修改已有数据和排队改变结构有两种可见时机。

### 在同一批次里只修改需要的第三列

`World::select_pair_with_mut::<A, B, C>(&ids, include)` 按调用方顺序返回两列必需组件和一列可选组件。例如角色移动需要控制器和 Mover，只有把图接到固定步的角色还需要借用动画状态。[稀疏选择](../../crates/engine-world/src/ecs/select.rs)先检查实体代次与可变别名，再按页处理，用页内行掩码记录满足谓词的第三列。缺少任一必需列会跳过该实体。缺少可选列或者谓词返回假时，前两列照常返回，第三列没有写标记。这样其他动画角色的增量消费者不必因为一次移动查询重建缓存。

## 怎样维护一份可靠的增量索引

第一次读取保存世界身份，做全量投影，并记录 `change_tick`。以后从同一游标读[新增、修改和移除](../../crates/engine-world/src/ecs/changes.rs#L118)，对同一实体在窗口中被删又被加的情况，按当前存在性决定最终记录。完成整次更新后再推进自己的游标。

`removed_since` 返回空迭代表示没有删除，返回 `None` 表示漏过删除历史。后一种情况或世界身份已变化时，重建投影。两个读者即使消费同一类型，也不应该替对方推进游标。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |

## 验证

[构建取消](../../crates/engine-world/src/world/partition/build.rs#L199)检查半成品没有提前暴露。[相同来源行号](../../crates/engine-world/src/world/partition/build.rs#L319)验证角色迁出不会吞掉另一层对象。[延迟提交顺序](../../crates/engine-world/src/ecs.rs#L274)和[删除日志丢失](../../crates/engine-world/src/ecs/changes.rs#L145)覆盖时序与游标。

```powershell
cargo test --locked -p engine-world
```
