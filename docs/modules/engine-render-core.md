# engine-render-core · 渲染快照、GPU 场景与渲染图

[运行手册索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

游戏线程输出 `RenderSnapshot`。渲染线程只借用该帧及共享资产。`RenderScene` 把实例、批次、灯光和骨骼数据从相机状态中分离。GPU 布局由布局常量、Rust 结构和 Slang 声明共同约束。

## 执行顺序

1. `ExtractionCache` 持有 `RenderWorld`，按独立游标读取渲染覆盖的移除与变更。灯光、物理显示姿态和角色蒙皮切片按当前帧采集。过滤可见性并计算组合体边界。
2. `RenderScene::instance_batches()` 将静态共享页和临时切片按遍历顺序交给 GPU Scene 与光追场景。GPU Scene 元数据直接借用实例。按场景原点计算常驻实例位置，按当前相机原点计算动态上一帧矩阵和光追变换。
3. 几何和虚拟纹理分别处理退役帧的请求、预算、物理槽位及上传。几何保留常驻根，纹理维护 mip 页表。阴影深度页在 GPU 分配，三个系统不共用物理页号。
4. `build_frame_graph` 通过黑板连接阶段。`RdgBuilder::compile` 从外部输出反查存活 Pass，推导资源状态、子资源屏障、跨队列依赖及可合并的渲染段。线程完成读取后才能回收快照向量。

## 角色蒙皮切片

[SkinSlices](../../crates/engine-render-core/src/snapshot/skin_slices.rs) 分别索引当前与上次显示姿态。每 256 个实体索引共用一个页，只有出现角色或其部件时才分配。页表给出稠密行号，访问切片时再检查该行的完整实体 ID。清空帧内 ID 列即可使旧映射失效，代次复用不会继承旧骨骼偏移。主控实体和外观子网格共享一份调色板。提取器通过 `SkinLookup` 读取切片，离线调用仍可直接使用哈希表。

## 页生命周期和运动历史

- 空间来源为蓝图且没有动态状态的块可以保留为 `Arc<[ExtractedRenderItem]>`。块号相同仍要比较世界编号、槽位、块版本和驻留层。资产修订号或风场调色板偏移改变时重建静态页。渲染覆盖变化会标记对应块，稳定后可以再次共享。
- 每帧发布完整批次目录。未访问的页从 `RenderWorld` 退役。旧快照独立持有引用，卸载和跳过中间快照都无需重放增量。消费完成后 `into_buffers` 释放引用并返回临时向量。页只复用 CPU 提取结果，RT 仍遍历可见实例准备 GPU 数据。
- `model_at`、`previous_model_at` 和 `bounds_center_at` 先以双精度减去目标原点。动态历史只取紧邻上一帧真正输出的完整实体 ID。漏帧、隐藏再显示、代次复用、资产覆盖切换或上帧骨骼数不符时拒绝不可靠历史。静态页的风场蒙皮仍引用当前和上一帧各自的调色板。
- 用 `RenderWorld::stats()` 检查本帧新建、替换、回收与命中页数。`page_count()` 给出当前投影保留页数，旧快照延长的引用寿命另计。详见[Highpass 对照](../highpass-p03.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-world](engine-world.md) |
| 上层使用者 | [render-geometry](render-geometry.md)、[render-material](render-material.md)、[render-shadow](render-shadow.md)、[render-lighting](render-lighting.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-post](render-post.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md)、[scene-highpass](scene-highpass.md)、[citadel-studio](citadel-studio.md) |

[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) · [snapshot/extract.rs](../../crates/engine-render-core/src/snapshot/extract.rs) · [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs) · [modules.rs](../../crates/engine-render-core/src/modules.rs) · [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) · [rdg.rs](../../crates/engine-render-core/src/rdg.rs) · [paging.rs](../../crates/engine-render-core/src/paging.rs) · [geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs) · [virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs) · [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) · [cluster_templates.rs](../../crates/engine-render-core/src/cluster_templates.rs) · [layout.rs](../../crates/engine-render-core/src/layout.rs)

## 排查和验证

增加一个可渲染 ECS 字段时，要同时定义投影规则、影响的块、运动历史连续性和移除语义。新增 GPU 写入也要在 RDG 声明，否则编译器可能剔除该 Pass 或错排屏障。

检查 `ecs_projection_replaces_cached_geometry`、`skin_motion_reprojects` 和 RDG 的跨队列及别名测试。结合[渲染排查](../rendering.md)区分资源缺页、遮挡恢复和时间历史问题。

```powershell
cargo test --locked -p engine-render-core
```
