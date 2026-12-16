# render-shadow · 方向光可见性、VSM 与簇光追

[运行手册索引](../modules.md) · [包清单](../../crates/render-shadow/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`RayShadows` 和 `Vsm` 两组系统读取主投影光、相机、表面深度、法线和几何表。输出统一的方向光可见性掩码。实际后端受 `--shadows` 和设备能力共同决定。

## 阴影方向和天空

[ShadowView](../../crates/engine-render-core/src/snapshot/shadow.rs)读当前投影方向光的反向射线向量，生成朝向光源的正交基。世界格位置和相机在光平面上的投影先用 `f64` 取整，再转成相机相对坐标。远级、五层 VSM、体积雾与方向光阴影射线在日出前后也共用同一方向，主光索引来自不可变渲染快照。

[方向光射线](../../shaders/ray_shadow.slang)读取法线和材质类别。自发光材质直接显示自身颜色。单面 PBR、水和地面朝背光面时，直接光函数的方向项为零，可以省掉该像素的阴影射线。叶片有透射，卡通材质的分段着色也需要能见度，二者保留。这个优化利用当前直接光以方向光中心计算 BRDF、只对可见性抖动的约定。替换材料模型时需一起核对。

## 执行顺序

1. 支持簇加速结构及 Ray Query 的路径会准备光追场景，使用已有模板和实例变换，然后通过 `MegaGeometryRayShadows` 写掩码。模板描述几何拓扑，蒙皮和实例变换仍需按当前帧处理。
2. VSM 路径先清动态掩码，使受到移动物体影响的页失效。根据可见面标记需求，再由 `VsmAllocatePhysicalPagesPass` 选择物理槽和需要重画的层。
3. 裁剪按剪贴层与远景组织工作，检查根切分和输出队列容量。必要时回退或重试。只清理、重画脏层，并将近景页和远景结果解析为可见性。
4. 阴影和主视图共享几何资产，观察方向、覆盖范围和工作预算各自独立。局部光不占用方向光 VSM 页。主光 VSM 可以和硬件次级交点同时工作，`--shadows vsm --rays screen --local-shadows contact` 才能明确限制三条查询路径。
5. [覆盖测试](../../shaders/ray_coverage.slang)对镂空实例按图元和 UV 检查覆盖，实心三角形仍交给硬件提交。阴影掩码和表面掩码分开，不投影的发光体可成为倒影或间接光来源。主方向光的可见率在 `TemporalShadow` 后进入直接光。

## 阴影任务的生成和重试

[页标记](../../shaders/vsm_mark.slang) 从可见像素重建世界坐标，按接收点选择第一层。只有落在混合区或距混合区不足法线偏移上限的接收点还请求下一层。远景投影另外记录一张 128×128 位图，每格对应 16×16 个阴影纹素。已有请求缓冲每帧额外清零 2048 字节。全部接收点都标记远景，近景页未分配时仍可回退。

[接收区判断](../../shaders/shadow_views.slang)扩大球体投影，覆盖法线偏移、PCF 和双线性过滤范围。在根部排除整片无关的投射体后，入选远景簇还会复查接收位图。沿光线的深度不参与该测试，屏外物体仍可向屏内投影。普通网格也用同一保守判断。

[ShadowTraversal](../../crates/render-shadow/src/culling.rs) 在近景需求页分配后复用主视图用完的节点和范围缓冲。每条 [BVH 工作记录](../../shaders/shadow_nodes.slang) 带五级近景和一级远景掩码。[ShadowCull](../../shaders/cluster_shadow_cull.slang) 逐视图检查误差和脏页，对同一候选合并几何页反馈。合计 `ShadowInstanceSeed`、`ShadowBvhLevel*` 和 `ShadowCullClipmapsAndHorizon` 才能和改造前的剔除时间对照。见[多视图遍历](../ndag-culling.md#阴影如何共享遍历)。

四个队列按近景和远景分成两组，每组含三角形与体素砖任务。容量检查保留初始需求。若共享节点或范围不足，`shadow_spill` 增加并对两组重试。若仅最终输出超限，则只清空对应组，按溢出位间接调度近景五层、远景一层或全部六层，改用完整根切分。仅近景重试需要使本次写入的静态缓存失效。根切分仍超限时跳过对应整组，统计只计入最终提交的工作。空近景队列也可能是静态页全部命中，需结合命中、重试与丢弃计数判断。

## 用导出图定位问题

`RayShadow` 和 VSM 发布相同的阴影结果。VSM 从标记接收页进入 `VsmAllocate`，再做 `ShadowTraversal → ShadowCull → ShadowCheck → ShadowRetry → ShadowCheckRetry`。重试由 GPU 参数控制，可以零工作组执行。

[IndexedShadowCull](../../shaders/shadow_indexed.slang) 在 `VsmAllocate` 与 `ShadowCheckRetry` 后运行。普通实例按投影档位、静态或动态脏页、远景接收区过滤。近景列表打包实例号和层号，单批只需一次间接绘制。`VsmRasterNear` 等清页与两条路径的列表就绪，`VsmRasterFar` 等两条路径的列表，最后合并并解析。

[失效计算](../../shaders/vsm_invalidate.slang)跟踪完整投影身份、几何版本和变换。移动其他实体导致稠密表换槽时，静止物体可以复用旧页。原 ID 的几何资源重载时必须重新绘制受影响的页。运行 `vsm_cache_tracks_the_caster_across_dense_slot_reuse_and_mesh_reload` 可区分这两种行为。

## 先判断成本来自哪里

| 现象 | 首先比对 | 下一次实验 |
| --- | --- | --- |
| 阴影跳变并伴随 `overflow_frames` | `Shadow jobs` 分别统计近砖、远砖、近三角形、远三角形。检查最终 `dropped` | 降低任务上限复现重试，然后移除限制，核对相同镜头能否恢复 |
| 没有丢任务，但 VSM 很慢 | `VSM Clipmaps` 请求量、命中率、脏页和 `VsmRasterDirtyPages` | 固定光向与相机，分别移动投射体和接收面，分辨页失效与投射体遍历成本 |
| 光追路径随人数变慢 | `MegaGeometrySkinVertices`、`MegaGeometryInstantiateSkinCLAS`、`MegaGeometryBuildSkinBLAS` 和 `MegaGeometryRayShadows` | 同一路径改变人数。把加速结构更新和最终射线查询分开计时 |
| 树叶轮廓和光追阴影对不上 | [光追场景](../../crates/engine-render-core/src/ray_scene.rs)的几何、近处风姿态和覆盖率 | 切换 `--ray-wind near` 与 `static`，然后检查细枝、体素轮廓和透明遮罩 |

[几何模板](../../crates/engine-render-core/src/cluster_templates.rs)允许复用拓扑。模板可复用并不保证本帧无需更新变形后的加速结构。硬件能力和路径限制见[渲染手册](../rendering.md)。本机对照见[性能与改进计划](../engineering-review.md)。

`VsmMark` 在第一次写入页面请求之前清零 `ClearVsmWantedBuf`。关闭 VSM 时几何包无需创建这条清零工作。同步和间接参数仍由 GPU 图根据缓冲访问推导。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-shadow/src/schedule.rs) · [culling.rs](../../crates/render-shadow/src/culling.rs) · [lib.rs](../../crates/render-shadow/src/lib.rs) · [raster.rs](../../crates/render-shadow/src/raster.rs)

## 排查和验证

[帧槽](../../crates/engine-render-core/src/gpu_scene/frame_buffers.rs)在主视图恢复和体素排序后，复用 32 MiB 的 `cluster_deferred_buf` 与 60 MiB 的 `brick_soft_unsorted_buf`。近、远三角形队列各保留 4,194,304 个 8 B 任务。两个体素砖队列每条 16 B，各 524,288 条。原资源句柄参与图编译，写入前等待上个读者。[共享布局](../../shaders/common.slang)第一个字存 17 位实例号和 15 位装配槽加一。第二个字存根页标志、28 位页与簇索引和 3 位层级。`GpuSceneCache` 在编译期核对上限。

[正交采样检测](../../shaders/shadow_views.slang)将簇中心和包围半径投影到近页或远级纹素坐标。在两个方向上都必须有可能覆盖到某个纹素中心，才会生成三角形光栅任务。半径加 4 mm 和 1/16 纹素作为余量，接触余量就保留。它只适用于当前单采样布局，不干扰几何页反馈、误差选择和体素投影。若改用多重采样或保守光栅，需要重算覆盖判据。

排查先记录实际后端。光追模式下 VSM 计数为零可能正常。VSM 下检查 requests、dirty、pool、peaks、dropped 和 overflow_frames，区分页池压力与工作列表越界。

运行 `--shadows vsm --npcs 240 --benchmark 300`，再用 `--shadows auto` 检查实际路径。小队列压力测试见[贡献指南](../../CONTRIBUTING.md)。

```powershell
cargo check --locked -p render-shadow
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-shadow.csv --gpu-overlap
```
