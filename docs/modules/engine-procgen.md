# engine-procgen · 散布、地貌与离线几何生成

[运行手册索引](../modules.md) · [包清单](../../crates/engine-procgen/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

该包接收种子、地形采样器、物种或地质配方，返回位置集合、网格、组合体或烘焙结果。场景决定哪些结果成为可流送实体。

## 执行顺序

1. `PointPattern::offset` 为逻辑格内的点给出偏移。`Scatter` 采用调用方提供的扰动，`Grid` 取格心。固定种子和遍历顺序便于复现。
2. 更完整的 `evaluate_pcg_chunk` 接受 `BiomeLayerRule`，针对分区生成候选、应用地形约束并进行层内竞争，输出 `PcgChunk`。启用它需由场景提供地形规则。
3. 树木生成器根据 `FoliageRecipe` 生成可蒙皮树木或重复部件的组合体。地质生成器根据 `GeologyRecipe` 产生岩体。生成后要用实际边界进行空间裁剪。
4. `bake_cluster_lod_and_voxels` 把几何准备成虚拟几何所需的数据。烘焙和资产缓存可以脱离逐帧渲染执行。屏幕上的 GPU 粒子使用渲染效果模块自己的点缓冲。

## 与两套 ECS 的关系

场景将生成的位置、网格、材质和投影策略写入来源格，构建结束后由引擎拆分。有碰撞、层级和可查询身份的对象保留实体，纯视觉对象可直接进入静态页。渲染图中的 `WorldScatter` 输出仅在当帧黑板上共享，`ParticleSplat` 可消费这些点。

## 区分离线布景、运行时规则和 GPU 点缓冲

Afterlight 由 [Blender 脚本](../../scenes/afterlight/blender/district.py)按固定种子布置楼宇和植物，再交给引擎打包。相机只改变已有位置的需求。要改变树木分布，应修改生成规则、重建 Blender 资产和 `static.rpack`。

[通用生物群落接口](../../crates/engine-procgen/src/biome.rs)由调用方传种子、规则和地形采样，适合需要按规则筛选候选的场景。渲染端的 [WorldScatter](../../crates/render-effects/src/particles.rs) 写 GPU 点缓冲，供粒子使用。需要碰撞、交互或保存实体状态的对象应由 CPU 场景装配。

调用方新增规则时，先在固定世界坐标比较两次生成的落点、缩放与朝向，再反转分区加载顺序。边界重叠要检查候选归属和邻格范围。跨版本比较同时记录种子和生成规则，防止老的 `.wcell` 覆盖新蓝图。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md) |
| 上层使用者 | 无工作区上层使用者 |

[biome.rs](../../crates/engine-procgen/src/biome.rs) · [foliage.rs](../../crates/engine-procgen/src/foliage.rs) · [geology.rs](../../crates/engine-procgen/src/geology.rs) · [baker.rs](../../crates/engine-procgen/src/baker.rs)

## 排查和验证

分区重建要维持稳定的随机序列。若同一分区重载后树木位置变化，应检查种子如何从世界坐标推导、过滤条件是否改变了随机调用次数。

运行地形约束和种子测试。`--pcg scatter`、`--pcg grid` 和 `--pcg off` 在当前场景改变 GPU 散布输入。由 Blender 导出的树、装饰和楼宇在这三种模式下都保留。

```powershell
cargo test --locked -p engine-procgen
```
