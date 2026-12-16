# render-geometry · 可见性缓冲、两阶段裁剪与光栅

[运行手册索引](../modules.md) · [包清单](../../crates/render-geometry/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`add_visibility_systems` 注册的 `VisibilityStage` 系统接收相机、GPU Scene 表、历史层级深度和虚拟几何页地址。输出反向 Z 深度、可见性缓冲和供后续帧使用的层级深度。材质求值和阴影裁剪各有独立的后续阶段。

## 执行顺序

1. `GpuSceneDirtyScatterPass` 应用实例变动，初始化可见性和本帧工作计数。传统实例单独裁剪。`ClusterInstancesSeedPass` 读取[按类别和 Morton 键排序的索引](../../crates/engine-render-core/src/gpu_scene/instances.rs)，按子组、实例和部件测试，把根切分直接交给候选范围或启动遍历。
2. [共享 BVH8](../../shaders/ndag.slang) 根据队列长度自适应展开一层或两层。缺少细节页时保留可用父级，只有实际通过可见性检测的簇发出 GPU 请求。深度分桶与前缀和产生不同光栅路径的间接参数。
3. 第一次可见性绘制组合传统几何、簇和体素工作。硬件路径执行深度绘制，软件路径处理分派列表。中间 Hi-Z 从本帧已绘制结果建立，提供比上一帧更及时的遮挡依据。
4. `GpuCullPass2_RecoverDisoccluded` 重查传统实例。`ClusterBvhRecover*` 重查延后的 NDAG 根和子树，`ClusterOcclusionPass2` 处理恢复的范围和延后单簇。最后建立完整 Hi-Z 链，材质分桶可以读取最终可见样本。

## 细化与分区

World 分别选择实体与静态表示页。主视图根据[烘焙误差](engine-assets.md#三角形与体素的切换误差)选择三角形或体素，阈值为 1.65 像素乘运行时误差系数。[几何页预取](engine-render-core.md#几何页预取)提前准备可能需要的页。风动树在远景仍能显示三角形。`Static blocks` 看提交行与表示选择，实际绘制量看 `Meshlet+Bricks`。普通网格的两阶段间接绘制使用[独立的批次表](engine-render-core.md#大批量传统网格的可见性)，不会生成虚假的几何页请求。

## 系统粒度

`InstancePatches`、清零、实例裁剪和根种子各自声明输出。主视图和恢复阶段按 `Phase` 复用遍历、遮挡、前缀、软硬分发、硬件绘制、软件三角形和体素光栅逻辑。`HiZMid` 只依赖首轮深度，`HiZFinal` 依赖恢复结果。派发轮数按当前场景所需深度变化。双层组可以在一次 `ClusterBvhLevel*` 内消化两层。Hi-Z 仍逐层记录。空场景仍清理可见性及历史。修改层级上限时同步更新间接参数布局和着色器偏移。

## 追踪一块消失的几何

1. `InstanceCull` 处理传统实例，[ClusterSeed](../../shaders/cluster_instances.slang) 给簇路径准备根。模型从这一层就没进入列表时，先核对实体是否驻留、几何策略、参考原点、包围球和实例标记。
2. [簇遍历](../../shaders/cluster_bvh.slang)按组处理误差和驻留。父级显示得太久时，分别查几何页是否已读、依赖是否安装、父子修补是否生效。页缺失时显示粗级可能让树冠轮廓变化。
3. [簇遮挡](../../shaders/cluster_occlusion.slang)区分首轮和恢复轮。`Two-Pass Hi-Z` 的 `Pass1 Culled` 包含稍后恢复的对象。比较 `Pass2 Recovered`、相机切换和冻结镜头，避免把首轮延后数量当成最终丢失数量。
4. 按 `Meshlet+Bricks` 区分硬件三角形、软件微三角形和体素砖。对象进入了绘制列表但着色异常时，继续查 Vis64 解码、材质桶和阴影路径。若强制完整三角形也缺失，回到源几何和包围体检查。

提高内部尺寸会同时增加像素量和投影误差，可能触发更多几何细化。做消融时分别固定相机、页热度、阴影和人数，记录实际三角形与砖数。示例见[树木和聚合切换实验](../afterlight.md#切换连续性)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-geometry/src/schedule.rs) · [lib.rs](../../crates/render-geometry/src/lib.rs) · [culling.rs](../../crates/render-geometry/src/culling.rs) · [raster.rs](../../crates/render-geometry/src/raster.rs) · [push.rs](../../crates/render-geometry/src/push.rs)

## 排查和验证

快速转向时出现空洞，分别核对首次裁剪、恢复候选、页面请求和父级可用性。某一路径的分桶起始偏移与间接参数必须属于同一阶段。

[详细流程与测量](../ndag-culling.md)给出了 `--dag-hiz`、`--dag-expand`、软硬件分流阈值和 Vis64 逐像素验证的用法。

用巡游基准检查 `VisibilityGeometryPass1`、恢复阶段和最终 Hi-Z 的队列与耗时。`--dag-hiz all` 与 `--dag-hiz none` 只切换 NDAG 的遮挡检查。对比普通 Mesh、三角簇和体素时分别读取对应计数。

```powershell
cargo check --locked -p render-geometry
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-geometry.csv --gpu-overlap
```
