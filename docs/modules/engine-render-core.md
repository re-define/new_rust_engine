# engine-render-core · 渲染快照、GPU 场景与渲染图

[运行手册索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

游戏线程输出 `RenderSnapshot`。渲染线程只借用该帧及共享资产。`RenderScene` 把实例、批次、灯光和骨骼数据从相机状态中分离。GPU 布局由布局常量、Rust 结构和 Slang 声明共同约束。

## 执行顺序

1. 先从 ECS 原型表找出受覆盖组件、灯光、显示插值或骨骼切片影响的块。过滤可见性，计算组合体界限，生成相机相对模型与历史矩阵。静态缓存校验块槽位、版本、驻留层、资产修订与风场偏移。
2. `instance_batches` 提供分区连续切片。GPU Scene 用实例下标建立资源元数据与脏范围，准备灯光、骨骼、间接绘制参数和本帧资源。光追场景读取同一组实例并展开需要的组合体部件。
3. 几何和虚拟纹理分别处理退役帧的请求、预算、物理槽位及上传。几何保留常驻根，纹理维护 mip 页表。阴影深度页在 GPU 分配，三个系统不共用物理页号。
4. `build_frame_graph` 通过黑板连接阶段。`RdgBuilder::compile` 从外部输出反查存活 Pass，推导资源状态、子资源屏障、跨队列依赖及可合并的渲染段。线程完成读取后才能回收快照向量。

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
