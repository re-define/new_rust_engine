# engine-core · 公共系统图、身份与块内存

[运行手册索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

World 创建时按容量预留块。实体编号、资源编号和块编号分属不同空间，调用者要带着各自的类型传递。这个包的代码在使用者所在线程执行。

## 执行顺序

1. `EntityId` 把索引和 generation 合成一个可哈希的身份。`to_u64` 用于跨边界传输，例如碰撞体的 user_data。收到旧帧结果时，World 会对照当前代次决定能否写回。
2. `AssetId::from_path` 由资源键建立标识。`AssetHandle<T>` 在编译期约束资源类型，真正的加载状态由注册表维护。没有绑定资源时使用无效标识。
3. `WorldMemoryArena` 以 64 KiB 为分配单位。分配取得空闲块，World 的 SoA 代码按固定偏移访问列，回收后块号可能立即复用。`BlockHeader` 中的版本和槽位用于识别变化。
4. `Transform` 保存平移、四元数和缩放。构造变换时规范化旋转。跨大距离相减先使用双精度，再将局部或相机相对坐标转为单精度矩阵。

## 公共系统图

`SystemGraph<T>` 把系统约定和具体任务分开存放。添加声明或硬边界后，首次请求 `plan()` 重新编译，计划只包含节点下标、拓扑序、依赖和层级。修改执行状态可以保留计划。World 与渲染端各自拥有任务、执行器和帧状态。

`SystemPlan::compile` 先验证名称、显式前后关系和环，再按稳定顺序跟踪资源历史。`AccessHistory` 记录上一次写及后继读者。读等待写，写等待前写及中间所有读。`Dependencies` 去掉重复边，按可就绪节点的编号打破平局。类型化 ECS 作业与每帧 GPU 子资源也使用这些基础结构。

导出时 `GraphSnapshot` 保存节点名、读写、依赖标签、层级、批次和跳过状态。`next_frame` 反馈不参与帧内排序。各执行器提供队列及时间信息，公共层不拥有线程、物理对象或 Vulkan 资源。见[系统图说明](../system-graphs.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | 无工作区内直接依赖 |
| 上层使用者 | [engine-assets](engine-assets.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[scene-highpass](scene-highpass.md) |

[system_graph.rs](../../crates/engine-core/src/system_graph.rs) · [handles.rs](../../crates/engine-core/src/handles.rs) · [arena.rs](../../crates/engine-core/src/arena.rs) · [tags.rs](../../crates/engine-core/src/tags.rs)

## 排查和验证

块剩余数降到零时先检查未被释放的分区和常驻实体。空间耗尽时应把错误返回给调用方。裸块号和行号都不能跨迁移长期保存。

在 arena 测试后再运行 `cargo test --locked -p engine-world failed_deferred_spawn`。关注失败后能否利用空闲槽位继续生成实体。

```powershell
cargo test --locked -p engine-core
```
