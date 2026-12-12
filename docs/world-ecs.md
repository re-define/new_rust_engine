# 世界分区与 ECS

[首页](../README.md) · [模块索引](modules.md) · [Highpass 验收](highpass.md)

## 从一个角色理解存储边界

`World` 协调三种地址。`EntityRegistry` 维护带代次的实体编号到块和行的映射。`WorldPartition` 维护分区源、候选索引和准备队列。`Components` 只为有可选组件的实体分配原型表行。实体还可通过 `SceneGraph` 建立父子关系，父子链接独立于空间块与组件表。

| 操作 | 必须变化的内容 | 保留的内容 |
| --- | --- | --- |
| 跨越空间边界及迟滞带 | 迁移块行、修正被交换行及注册表 | 完整 ID 和可选组件 |
| 添加或删除一种组件 | 转移原型表中的共有列，回填换行索引 | 空间块、变换、实体代次 |
| 替换已有值 | 直接写入列中的原位置 | 两种行索引 |
| 暂停 NPC | 关闭模拟标记、撤销碰撞体 | 控制器、动画实例、最后显示姿态 |
| 销毁实体 | 退役编号、清空组件、解除关系和发出退出事件 | 下次复用编号时用新代次 |

空间列按 64 KiB 块分配，常驻层另存双精度位置。附加组件的类型集合排序后作为签名。类型切换边可双向复用，空签名不占实体行。`insert_batch` 依次检查句柄并复用转换路径，依然按行迁移。`query_batches` 暴露对齐的 ID 和数据切片，`query2`、`query3` 在每张匹配表中按相同行号连接。删行用末行补位，禁止把遍历顺序当作身份。

## 在场景包中添加一个系统

```rust
use engine_render_core::RenderComponent;
use engine_runtime::scene::SceneBuilder;
struct Fade(f32);

fn install(scene: &mut SceneBuilder<'_>) {
    scene.systems().add_write::<Fade>(|_, fade, ctx, _| {
        fade.0 = (fade.0 + ctx.dt).min(1.0);
    });
    scene.systems().add_with::<RenderComponent, Fade>(|_, draw, fade, _, _| {
        draw.tint = Some([fade.0, fade.0, fade.0, 1.0]);
    });
}
```

实体要同时附有 `Fade` 和 `RenderComponent` 才会进入第二个系统。注册阶段从回调类型推导访问集。连续且无冲突的系统组成一组，可共用只读列，每个可写列在同组只有一个所有者。读后写、写后读、写后写都会开始下一组。`add_system` 获取整个世界，单独占一组。工作池按系统分发任务，一个系统内部仍按表顺序迭代。分组保证数据依赖，跨线程的外部副作用仍需由调用方控制。

直接修改的组件在后续组可见。`Commands` 分别记录各系统的增删、生成和变换，末尾按注册顺序提交。新实体初始化器在分配成功后执行。提交出错时已有变更保留，其余命令被丢弃。`Schedule::run` 和 `run_parallel` 共用此语义。

## 一帧内谁写变换

1. [Runtime](../crates/engine-runtime/src/runtime.rs) 收取上一份物理输出。模拟位置写回 World，显示插值进入临时表。
2. [分区](../crates/engine-world/src/world/partition.rs) 先处理脏迁移，再按最近模拟中心和当前、预测视点决定目标。已驻留集合也进入候选，确保大跳转能卸载旧区域。
3. 提交场景系统后，`AgentActivity` 重建池下标并统一角色、物理和动画启停。`AgentPart` 标记随角色销毁的外观实体。普通父子链接只表示关系。
4. `BodyBindings` 汇总进入、离开和资产重试。未到达查询快照的新碰撞层会阻止角色提前迈步。Mover 更新根位置，物理后端接收运动学目标。
5. UAF 求值后，`BoneCollider` 根据源姿态更新运动学骨骼或驱动动力学关节。混合结果写显示矩阵。完成后再迁移当帧移动实体、发送物理包并提取快照。

## 人群更新与快照复用

`AgentPolicy.enabled` 允许停用控制器。`max_pose_hz` 限制非关键姿态，跳跃、受击等关键状态优先。`parallel_safe` 仅供不依赖其他角色更新顺序的行为使用。可变的 Mover 和 UAF 实例仍位于运行时连续池，组件保存激活决策和可校验的池下标。

[快照提取](../crates/engine-render-core/src/snapshot/extract.rs) 按原型表读取 `RenderComponent` 和 `LightComponent`，把影响范围投影到空间块。每帧重算受影响块，未变化的静态块可复用。`RenderComponent` 可覆盖可见性、网格、材质、染色及投影。显式网格优先于组合体。移除覆盖时恢复基础列。灯光单独打包，隐藏外观不会自动关灯。

`RenderSnapshot` 保存帧号、摄像机、上一帧矩阵和选择状态。`RenderScene` 保存实例、连续批次、灯光及来源 ID 和蒙皮矩阵。渲染线程没有 World 引用。换网格、材质或重新显示会使运动历史失效，单独改变染色仍可保留运动。静态复用会按新相机原点重算相对坐标。物理骨骼的历史来自上次显示姿态，避免反馈进入下一帧动画源数据。

## 大世界的适用范围

`set_simulation_origins` 替换所有额外中心，空切片清除它们。`EngineRuntime.simulation_origin` 是主模拟中心的可选覆盖，默认跟随镜头。所有中心都在同一世界中计算 XZ 距离并使用退出迟滞。多中心仍共用一套单精度 Rapier 求解器和一个浮动原点，不能保证相隔很远的模拟岛同时具有近原点精度。CPU 分区和 GPU 页缓存分别管理。Highpass 的蓝图在建场时生成，外部分区文件路径另见[场景加载](scenes.md)。

## 验证

```powershell
cargo test --locked -p engine-world -p engine-runtime -p engine-render-core
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```

第一组覆盖原型表换行、共享只读列、顺序提交、12,000 个分区的索引对照、缓存失效与蒙皮重投影。第二组需要 Vulkan 和场景资产。
