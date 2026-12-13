# render-geometry · 可见性缓冲、两阶段裁剪与光栅

[运行手册索引](../modules.md) · [包清单](../../crates/render-geometry/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`add_visibility_systems` 注册的 `VisibilityStage` 系统接收相机、GPU Scene 表、历史层级深度和虚拟几何页地址。输出反向 Z 深度、可见性缓冲和供后续帧使用的层级深度。材质求值和阴影裁剪各有独立的后续阶段。

## 执行顺序

1. `GpuSceneDirtyScatterPass` 应用实例变动，初始化可见性和本帧工作计数。实例裁剪建立根候选，`ClusterInstancesSeedPass` 为按层级展开的簇准备输入。
2. 逐层遍历 BVH 并根据屏幕误差、驻留和遮挡决定是否细化。缺少细节页时保留可用父级并发起反馈。深度分桶与前缀和产生不同光栅路径的间接参数。
3. 第一次可见性绘制组合传统几何、簇和体素工作。硬件路径执行深度绘制，软件路径处理分派列表。中间 Hi-Z 从本帧已绘制结果建立，提供比上一帧更及时的遮挡依据。
4. `GpuCullPass2_RecoverDisoccluded` 重查可能刚显露的对象，恢复通道复用对应类型的列表。最后建立完整 Hi-Z 链，材质分桶可以读取最终可见样本。

## 系统粒度

`InstancePatches`、清零、实例裁剪和根种子各自声明输出。主视图和恢复阶段按 `Phase` 复用遍历、遮挡、前缀、软硬分发、硬件绘制、软件三角形和体素光栅逻辑。`HiZMid` 只依赖首轮深度，`HiZFinal` 依赖恢复结果。层数按帧变化，BVH 和 Hi-Z 的每一层都有独立 GPU 工作与计时。空场景仍清理可见性及历史。修改层级上限时同步更新间接参数布局和着色器偏移。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-geometry/src/schedule.rs) · [lib.rs](../../crates/render-geometry/src/lib.rs) · [culling.rs](../../crates/render-geometry/src/culling.rs) · [raster.rs](../../crates/render-geometry/src/raster.rs) · [push.rs](../../crates/render-geometry/src/push.rs)

## 排查和验证

快速转向时出现空洞，分别核对首次裁剪、恢复候选、页面请求和父级可用性。某一路径的分桶起始偏移与间接参数必须属于同一阶段。

用巡游基准检查 `VisibilityGeometryPass1`、恢复阶段和最终 Hi-Z 的队列与耗时。`--pcg off` 可减少林地几何，便于区分角色蒙皮和植被开销。

```powershell
cargo check --locked -p render-geometry
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-geometry.csv --gpu-overlap
```
