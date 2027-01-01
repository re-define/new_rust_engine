# 从仿真帧到只读渲染快照

[帧入口](../crates/engine-sim/src/sim_runtime/frame.rs)在迁移屏障后确定相机和历史代次。当帧发生的相机切换在提取前生效。场景、插件和宿主都在游戏线程写入本帧数据。渲染线程只接收封存成功的帧。

## 一次准备，多次投影

1. [`PreparedFrame::prepare`](../crates/engine-sim/src/extractor.rs) 独占世界，同步挂接特效、采样丝带、推进一次 VFX 并取走一次 RVT 编辑。返回值持有该世界的只读借用和准备好的两个共享包。在最后一次投影前，调用方不能以可变方式访问该世界。
2. `PreparedFrame::project` 为每次投影建立独立的配置副本和扩展表，按注册顺序调用 `WorldExtractor::extract(&mut self, world: &World, ...)`。旧提取器中的实体编辑要移到 ECS 系统。提取失败时会报告生产者名称，丢弃本次配置副本与扩展表。准备阶段已经推进的仿真状态不会回滚。
3. [宿主](../crates/engine-runtime/src/runtime.rs)通过 `SimRuntime::step_frame_composed` 追加 HUD。没有宿主叠加时使用 `step_frame` 或 `step_cpu`。随后提取缓存统一选择灯光，完成视图投影。相机、配置、批次和扩展都准备好后再封存。

[`ExtractionCache::extract_views`](../crates/engine-sim/src/extract.rs) 接收同一仿真帧的多个 `(u64, SnapshotInput)`，按输入顺序返回构建器。视口编号不能重复。各视口共享当前和上一帧的骨骼切片表及植被偏移，分别提供相机、前帧矩阵和扩展。视口 0 与单视口 `extract` 共用历史，省略的视口会退役其历史。每个构建器都要单独调用 `finish`。

多视口调用一次 `PreparedFrame::prepare_for_views(&mut world, dt, &primary, &[secondary.world_pos])`，然后分别对各相机调用 `project`。准备阶段按主相机和所有附加原点的视距并集激活特效。普通 `prepare` 仅用主相机决定激活范围。投影时再增加的相机可以看到已激活的特效，无法追补此前被视距裁剪的发射。

主原点重复投影共享同一个 VFX 包。其他原点复用[同一份发射结果](modules/engine-vfx.md)，从双精度世界坐标重新编码发射器、地面、吸引点和丝带，按观察方向重建闪电的朝向。粒子预算和种子在准备阶段确定，动态灯保持世界坐标。RVT 编辑包对所有相机共享，自动预热使用主相机。每个视口应独立维护设备历史，同一粒子池每步只能执行一次模拟。

## 修改权限与合并

[`SnapshotExtensions`](../crates/engine-render-api/src/extractor.rs) 按具体类型区分槽位。单一生产者用 `insert` 或 `insert_arc` 并用 `?` 传播错误。重复写入会保留首包并报告冲突类型。需要替换时先显式 `remove`。动态灯光和 [HUD](modules/engine-hud.md) 使用 `merge::<T>()` 追加。已被其他所有者持有的载荷在首次写入时复制，追加不修改正在渲染的旧包。

[`RenderSnapshotBuilder::finish`](../crates/engine-render-api/src/snapshot.rs) 消费构建器，检查视口尺寸、相机与环境输入、批次覆盖、各列行数、蒙皮范围、灯光预算和索引、静态页行数及交接下标。普通瞬态批次按行连续覆盖动态列。共享列页不分配运动历史，冻结时计算蒙皮矩阵所需上界，后续每帧按页核对。发布后保留 `frame.scene` 等只读字段访问方式。修改实体、材质或配置要从下一次构建的生产者入口发起。

[渲染工作线程](../crates/engine-runtime/src/render_thread/worker.rs)完成 CPU 读取后调用 `RenderSnapshot::into_buffers`。归还时先释放共享页引用，骨骼缓冲带来源帧号。无设备调用方可在消费结束后用 `SimRuntime::recycle_snapshot_buffers` 归还。GPU 资源继续按设备完成时间线回收。

## 验证

在仓库根目录用 PowerShell 7 运行下列检查。

```powershell
cargo test --locked --offline -p engine-render-api -p engine-sim -p engine-vfx --lib
cargo test --locked --offline -p engine-render-api -p engine-sim --doc
```

[封存反例](../crates/engine-sim/src/extract/tests/static_pages.rs)核对损坏批次、列、蒙皮和索引在发布前报错。[灯光和准备测试](../crates/engine-sim/src/extract/tests/lights.rs)核对多生产者顺序、一次推进、异地投影精度和 RVT 编辑共享。[FastGeo 测试](../crates/engine-sim/src/extract/tests/fast_geo.rs)核对静态列不带运动历史，旧帧在卸载和槽位复用后仍可读。设备上的 HUD 与诊断叠加走[串行 GPU 套件](automation.md)。
