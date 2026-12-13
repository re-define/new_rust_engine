# engine-render-core · 列式快照、渲染 ECS 与 GPU 图

[运行手册索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`ExtractionCache::extract` 读取 World、资产表及 `SnapshotInput`，只发布本帧的 `RenderSnapshot`。渲染线程收到快照后通过 `RenderSystemGraph::record` 组织渲染数据，最终产出 `RhiFramePacket`。着色器可见的字段布局由 Rust、生成的布局文件与 Slang 共同约束。

## 执行顺序

1. `RenderWorld` 根据组件的写入和删除游标更新渲染绑定。`BoundsPool` 维护共享的局部包围体。替换网格或装配件时，通过资产到块的反向索引使对应静态页失效。受影响的实例在重载帧丢弃运动历史。`RenderScene::instance_batches` 按顺序提供静态页和临时列范围，`instances` 提供逐行视图。
2. `FeedbackReceive` 读取已退役帧的反馈，`AssetChanges` 比较资产修订。`GeometryPool` 和 `SurfacePool` 维护共享资源，`SkinUpload`、`LightUpload` 和 `InstanceSync` 分别更新矩阵、灯和稠密实例表。`ViewUniforms` 构造相机常量。
3. `SceneTransfer` 提交必需的表更新。`TextureStreaming` 与 `GeometryStreaming` 按各自预算调度页，`StreamingStats` 汇总状态。`RayScene` 按需准备加速结构。`BindTargets` 建立帧资源和黑板。
4. [功能系统](../../crates/engine-runtime/src/render_systems.rs)消费只读 `RenderContext`，按依赖写入 `GpuSystemGraph`。`FrameOutput` 标记外部输出和回读。GPU 编译器校验资源，反向裁剪未使用工作，跟踪每个 mip 的访问，按队列生成批次，再降为 RHI 屏障、等待、渲染段和命令。
5. 快照消费完成后可以回收临时列。GPU 实际使用的物理页、表范围、加速结构和上传内存分别遵守时间线与在飞帧限制。

## 身份、池和历史

- `RenderColumns` 保存实体、几何、表面、变换、包围体、蒙皮和可选历史。只读 `RenderView` 的行号在同一批次对齐。静态块共享 `Arc<RenderColumns>`，动态列逐帧更新。每帧目录完整，旧快照可在分区退役后继续读取。
- `FrameColumn<T>` 将实体索引每 256 个分组，稀疏页定位稠密值，读取时再检查完整 ID。`SkinSlices` 特化为矩阵首项和数量。角色和外观可共用调色板。两帧相减先统一相机参考原点，漏帧、代次复用、几何和姿态来源改变会切断运动历史。
- 实例槽优先保留本帧范围内仍存活的旧映射，再填空位。压紧表后根据目的槽的旧数据发送补丁。实体 ID 与 GPU 槽分离。追踪 GPU 页 IO 还要携带资产槽代次，迟到的请求不能写入已复用的槽。
- 材质以基础 ID、参数集和纹理集为键。颜色覆盖属于实例列。几何键还包含簇和体素策略。同一网格可同时走传统与簇路径。见[材质池和历史](../rendering.md)与[系统图](../system-graphs.md)。

## GPU 编译边界

命名系统决定逻辑产物和注册关系。编译 GPU 指令时还须逐项声明图像、缓冲区和加速结构的真实访问，避免遗漏着色器设备地址访问。`GpuCommand` 中的复制、填充、间接参数自动补齐相关依赖。别名生命周期影响跨队列排序。异步工作若无法满足队列约束会回退到图形队列并重新计算批次。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md)、[scene-highpass](scene-highpass.md) |

[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) · [snapshot/columns.rs](../../crates/engine-render-core/src/snapshot/columns.rs) · [snapshot/frame_column.rs](../../crates/engine-render-core/src/snapshot/frame_column.rs) · [snapshot/extract.rs](../../crates/engine-render-core/src/snapshot/extract.rs) · [snapshot/extract/bindings.rs](../../crates/engine-render-core/src/snapshot/extract/bindings.rs) · [snapshot/extract/geometry.rs](../../crates/engine-render-core/src/snapshot/extract/geometry.rs) · [systems.rs](../../crates/engine-render-core/src/systems.rs) · [context.rs](../../crates/engine-render-core/src/context.rs) · [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) · [gpu_scene/systems.rs](../../crates/engine-render-core/src/gpu_scene/systems.rs) · [gpu_scene/instances.rs](../../crates/engine-render-core/src/gpu_scene/instances.rs) · [gpu_scene/surfaces.rs](../../crates/engine-render-core/src/gpu_scene/surfaces.rs) · [rdg.rs](../../crates/engine-render-core/src/rdg.rs) · [rdg/plan.rs](../../crates/engine-render-core/src/rdg/plan.rs) · [rdg/batches.rs](../../crates/engine-render-core/src/rdg/batches.rs) · [rdg/lower.rs](../../crates/engine-render-core/src/rdg/lower.rs) · [rdg/capture.rs](../../crates/engine-render-core/src/rdg/capture.rs) · [paging.rs](../../crates/engine-render-core/src/paging.rs) · [geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs) · [virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs) · [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) · [cluster_templates.rs](../../crates/engine-render-core/src/cluster_templates.rs) · [layout.rs](../../crates/engine-render-core/src/layout.rs)

## 排查和验证

增加一个可渲染 ECS 字段时，要同时定义投影规则、影响的块、运动历史连续性和移除语义。新增 GPU 写入也要在 RDG 声明，否则编译器可能剔除该 Pass 或错排屏障。

检查 `ecs_projection_replaces_cached_geometry`、`skin_motion_reprojects` 和 RDG 的跨队列及别名测试。结合[渲染排查](../rendering.md)区分资源缺页、遮挡恢复和时间历史问题。

```powershell
cargo test --locked -p engine-render-core
```
