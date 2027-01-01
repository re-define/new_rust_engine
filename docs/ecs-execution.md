# ECS 查询执行与局部修改

从 [Schedule 注册入口](../crates/engine-world/src/ecs/schedule.rs)声明系统读写。调度器按组件类型推断依赖，整池只读访问 `sparse_read` 和稀疏条件也会等待同型写入。数值列和同型资源有独立的访问域。一个系统同时声明写列与同型整池读会在注册时报错。

## 页与行的可见性

[绑定计划](../crates/engine-world/src/ecs/schedule/binding.rs)只缓存当前世界的布局、列槽号与过滤条件。新增原型时只检查新布局。换世界重置系统上次运行刻度，换存储策略重新绑定。结构操作完成后每次执行重新获取地址，跨帧不保留页指针。

- 需要表列时按原型和稳定页号升序访问。[页目录](../crates/engine-world/src/ecs/pages.rs)分别记录已安装页和至少有一个仿真活跃行的页。全组系统都有模拟域限制时只绑定活跃页。隐藏构建不会进入目录，退役时先清位再复用槽。
- 仅需稀疏组件时从最小的必需池开始，按带代次实体 ID 关联其余列。纯排除条件遍历已发布的存活句柄，也覆盖没有表行的实体。只有资源或可选整池读的系统执行一次。
- [执行器](../crates/engine-world/src/ecs/schedule/execute/views.rs)对模拟域、存在性、增改刻度与启用条件取交集。筛选后只向回调提供所有列顺序一致的连续区间。一个物理页可能多次调用回调，`ids`、组件切片、刻度与 `matching_indices` 均以当前区间为准。写稀疏列的系统在节点内串行运行，互不冲突的系统仍可并发。
- 声明写权限不会改动行刻度。获取可写切片时会标记整个切片，即使用户最终没有改变值。需要对单个实体精确标记时用 `component_mut` 或按 ID 选择。读写同一行的刻度和数据时应先复制所需旧刻度。

[直接查询](../crates/engine-world/src/ecs/archetype/world_ops.rs)中，`query2`、`query3`、`query_mut` 和 `for_each_mut_with` 均支持表与稀疏存储。按行迭代 `query_mut` 时只对交出的可写行记录变化。需要稠密表切片时用 `query_batches`。混合列可写关联复用按实体选择的校验与刻度规则，有临时工作列表开销。

## 组件存在、启用与模拟域

[World::set_component_enabled](../crates/engine-world/src/ecs/enabled.rs)切换已有组件的运行时启用位。实际翻转产生一次 Changed，不移动行、不触发增删钩子。重复设置保持原刻度。缺失或失效的句柄返回 false。表列搬迁与稀疏池交换删除会一并转移有效位。移除后重新插入默认启用，休眠恢复后由项目重设临时开关。

普通 `query` 和 `with` 仍判断存在性。仅需启用行时用 `query_enabled::<T>()` 或 `QueryBuilder::enabled::<T>()`。模拟域与区块驻留保持各自的筛选规则，见[世界模块](modules/engine-world.md)。

## 批量结构提交

已知一组改动可以批量应用时，用 [Commands::insert_bundle_batch](../crates/engine-world/src/ecs/bundle.rs) 将整批元组作为一条命令提交。逐行重验代次，同批重复句柄按输入顺序处理。普通表列按来源原型和元组类型复用目标原型与列槽号。含稀疏列、依赖、钩子或相应观察者的批次沿用结构作用域内的逐组件插入，保留事件顺序。已有的独立命令不会自动合并。

## 验证与排障

在仓库根运行 `cargo test --locked -p engine-world --lib ecs::` 和 `cargo test --locked -p engine-world --doc`。筛选外的行或未借用的列出现修改时，先检查回调使用的区间及列刻度。跨区后缺行时，核对激活状态、代次与页目录。

运行 `cargo run --release --locked -p engine-world --example query_bench -- 100000 240` 测量八种表布局下的串行调度。分别预热八轮，再测全活跃、集中活跃和分散活跃三种分布。计时不包含世界创建、活动设置与逐实体结果校验。输出单位为微秒，结果只代表当前机器上的合成负载。
