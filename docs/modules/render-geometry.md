# render-geometry · 从相机能看到什么到像素属于哪块几何

[模块索引](../modules.md) · [包清单](../../crates/render-geometry/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [NDAG 专题](../ndag-culling.md) · [渲染总览](../rendering.md)

镜头从立柱背后向右移，上一帧被挡住的招牌应当露出来。如果完全相信上一帧的深度，它会晚出现。如果把所有物体都重新画一遍，又浪费了历史信息。这里先画最可能看见的部分，用这一帧的结果再判断那些暂时没画的物体。

最终交给 [材质系统](render-material.md) 的关键结果是 `Vis64`。它为每个像素保留胜出的深度和几何标识。此时可以回答“招牌的哪块表面挡住了墙”，颜色、法线纹理和光照要到后续阶段才求出。

## 先读清一轮需要哪些列表

[add_visibility_systems](../../crates/render-geometry/src/schedule.rs#L23) 在渲染系统图中登记实例补丁、清零、传统实例裁剪、簇遍历、遮挡、分桶、绘制和分层深度。[Phase](../../crates/render-geometry/src/lib.rs#L21) 将主轮和恢复轮的列表、间接参数、阶段位和名称绑定在一起。恢复轮用错列表时，屏幕上的深度可能正确，后续解析却指向另一块几何。

[实例补丁](../../crates/render-geometry/src/lib.rs#L123) 将 GPU Scene 的变化散写到实际槽。清零阶段准备可见性、计数、深度桶和反馈。普通网格与层级网格在这里开始分流。

- [普通网格](../../shaders/cull_frustum.slang#L68) 排除装配和有簇资源的实例，先用包围球做视锥测试。通过的实例再与上一轮历史深度比较。没有被挡住的写进对应绘制批次，被判遮挡的记录实例号，留给恢复轮。
- [层级网格入口](../../shaders/cluster_instances.slang#L24) 解析网格或装配部件，判断当前视锥和历史是否可用。条件合适时把同组实例包成更大的范围做整体测试，随后处理单个实例。能在根层确定的直接进入候选，其余送入层级遍历。可能被旧深度挡住的根也有恢复记录。

[启用条件](../../crates/render-geometry/src/schedule.rs#L158) 同时检查设备 Mesh Shader 能力和实际实例数量。看不到簇工作时，先确认帧里确有走该路径的实例，再查剔除。不能把一个普通索引网格当作簇队列丢失的样本。

## 层级遍历怎样决定细到哪一级

想象远看一棵树时，叶丛的整体轮廓已足够。走近后，合并细枝造成的轮廓偏差会放大到好几个像素。烘焙时记录的几何误差要结合实例缩放、投影和离相机的距离，才能判断当前近似是否合适。

[几何容差](../../crates/engine-render-core/src/geometry_streaming.rs)的主视图基础值是 0.375 个渲染像素。它判断估算的屏幕简化偏差是否需要继续细分，不能用来限制每条三角形边的长度。流送压力上升时 GPU 可以放宽容差，CPU 预取在估算值达到基础值的 1/1.2 时请求可能会用到的页面。阴影按各自投影计算阈值。

1. [遍历录制](../../crates/render-geometry/src/culling.rs#L95) 按场景允许的层级组织间接派发。[工作分配](../../shaders/ndag.slang#L131) 看当前队列长度和展开预算，小队列用整个工作组多展开一层。密集队列为每个输入节点分配八条通道，按[烘焙映射](../ndag-culling.md#自适应-bvh8-遍历)把部分小子树放进空位。[遍历边界](../../shaders/ndag.slang#L144) 处理深浅不一的子树，提前遇到的叶子只消费一次。
2. [节点测试](../../shaders/cluster_bvh.slang#L68) 在节点最大误差已足够小时停止继续寻找更细结果。其余节点还要通过视锥和启用的层级遮挡测试。对运动部件，历史测试需要能还原上一姿态。首次判定遮挡时保存受影响的子树，避免恢复时重复遍历全部兄弟节点。
3. [蒙皮包围体](../../shaders/ndag.slang#L228) 把可能影响顶点的骨骼变换纳入边界，同时保留原始包围盒以覆盖无权重顶点。骨架超出掩码能可靠表示的范围时扩大检查范围。树冠或手臂只在某个姿态消失，应同时检查当前包围体和历史骨骼切片。
4. 到达叶子后，先检查实际能读到的页。[保留流送叶子](../../shaders/ndag.slang#L194) 防止把仍需代替缺页子簇的父级整体跳过。[簇级测试](../../shaders/cluster_occlusion.slang#L88) 再逐簇判断误差、替代关系和遮挡。只有通过这条可见性路径后才会 [标记页使用并请求更细页](../../shaders/cluster_occlusion.slang#L123)。切面交接使用共享的 LOD 球，排队则使用眼前这个簇的中心深度和直径，避免一组范围很大的簇挤满最高优先级。另有 [CPU 预取](engine-render-core.md#几何页预取) 可以提前准备。

因此，屏幕误差说明“希望再细一些”，页驻留说明“能否安全画得更细”。World 切换原始表示和聚合表示还在更上游。观察树冠跳变时应分别记录三个环节。

## 三角形与体素砖怎样争同一个像素

[烘焙上限](../../crates/engine-assets/src/dag_bvh/limits.rs)同时生成着色器常量。每簇最多 128 个顶点和 128 个三角形。主视图和阴影的网格着色器各有 32 条通道，按步长循环写出。计算光栅的 64 条通道先把顶点分批变换到共享内存，再同步并处理三角形。七位局部三角形编号能表示最后一个三角形，簇内索引仍使用一个字节。

[分发策略](../../shaders/cluster_occlusion.slang#L137) 在发出更细页的请求之后检查当前像素中心。假设远处一根细杆的投影完全落在相邻两列采样中心之间，这一帧可以跳过光栅，下帧相机抖动让它覆盖采样点时还应有可用的细节。简单刚性簇用球和随实例转动的包围盒共同保守判断，蒙皮和位移不复用刚性盒。

两个直径相同的簇，许多短三角形和几根斜长三角形占用的包围盒循环数可能相差很大。因此[离线估计](../../crates/engine-assets/src/dag_paging/raster.rs#L12)还考虑最长边和面积。[运行时](../../shaders/common.slang#L1086) 用当前投影换算工作量，投影直径不超过 64 像素、代价足够小、完全在近裁面前且无需透明裁剪的三角形才走计算着色器。这里的“软件光栅”仍在 GPU 执行，与 GI 是否使用硬件光追是两个独立选择。

[硬件列表](../../shaders/cluster_occlusion.slang#L52) 共用一个容量计数。完全不透明的簇从前往后写，需要透明测试或 HLOD 交接掩码的从后往前写。[绘制录制](../../crates/render-geometry/src/raster.rs#L118) 让第一组在片元着色前测试深度。第二组必须允许透明孔洞露出后面的物体，不能提前写深度。

体素砖先估算屏幕覆盖，再选择硬件或计算路径。[深度桶前缀](../../shaders/brick_depth_prefix.slang) 将每桶计数转为列表起点，[重排](../../shaders/brick_depth_scatter.slang) 让靠近相机的工作优先。[计算光栅](../../shaders/brick_soft_rast.slang) 与 [硬件片元](../../shaders/brick_frag.slang) 从砖内占用求出实际命中。体素是几何数据的一种表示，硬件与计算是执行方式，两者不能互相代指。

[传统三角形写入](../../shaders/geometry_vis.slang#L79) 和 [微三角形写入](../../shaders/cluster_soft_rast.slang#L125) 都把反向 Z 深度放在高位、标识放在低位，用原子最大值竞争同一个像素。较近的表面深度更大，深度与编号一起更新，避免一个线程留下深度、另一个线程留下编号。光栅结果中还需要保存能找到正确阶段和列表的信息。[微三角形的公共边](../../shaders/cluster_soft_rast.slang#L110) 约定一条边上只有一方可以写入，插值时去掉这项偏置，否则两个路径会对同一平面算出不同深度。

同一三角形的深度只相差一个浮点最低位，就可能改变与共面表面的竞争结果。[插值](../../shaders/cluster_soft_rast.slang#L122) 先按固定顺序累加相对第三个顶点的两个小偏移，最后只加一次基准深度。[普通和审计入口](../../crates/engine-render-core/shader_catalog.rs#L54) 都明确使用[精确浮点编译](../../crates/engine-render-core/build.rs#L232)，限制编译器自行合并乘加。验证时对相同相机和驻留集合逐位比较深度，再单独检查有无覆盖空洞。列表槽号可随压紧顺序变化，不能用整段 Vis64 相等替代这两个判断。

## 为什么要建两次 Hi-Z

[深度金字塔](../../shaders/hiz_build.slang) 从统一可见性缓冲提取深度，因此能同时看见硬件和计算光栅的贡献。用于遮挡剔除的粗层保留下层区域**最远**的深度。在反向 Z 中取最小值。若门框只挡住区域的一半，另一半露出背景，用最近深度会把整块都当成门框。用最远深度更保守，宁可进入下一步细查。

- 中间金字塔来自本帧首轮。[普通实例复查](../../shaders/cull_frustum.slang#L43) 重新看延后的实例。[层级复查](../../shaders/cluster_bvh.slang#L47) 重测延后的根与子树，簇级候选也会再做遮挡测试。
- 恢复轮保留首轮结果，将露出的招牌补进同一个可见性缓冲。[最终金字塔](../../crates/render-geometry/src/raster.rs) 根据合并后的结果更新历史，写下对应相机信息。空视图可以只建一次，仍须保留这份跨帧输出。
- [按需写入的最近深度](../../crates/render-geometry/src/raster.rs#L244)在反向 Z 中取最大值，供[屏幕射线](../../shaders/screen_depth_trace.slang#L57)判断何处需要细查。最近深度只能指示区域内可能相交，确认还要返回满分辨率的可见性缓冲。它不会替换剔除用的最远深度。

所以 `Pass1 Culled` 不能直接当作最终省掉的绘制量。还要结合恢复数量、列表容量与实际像素归属判断。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[几何诊断开关](../../apps/citadel-studio/src/cli.rs#L378) 可以关闭 NDAG 的层级遮挡做对照。两次都保持相同相机路线、分辨率和场景，预留一致的流送预热过程。

```powershell
cargo check --locked -p render-geometry
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --dag-hiz all --gpu-profile target/geometry-hiz.csv
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --dag-hiz none --gpu-profile target/geometry-no-dag-hiz.csv
cargo test --release --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture ndag_
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --raster-audit
```

巡游和设备测试需要 Vulkan 和场景资产。[像素中心回归](../../apps/citadel-studio/src/capture/tests/ndag.rs#L178) 在固定驻留集合下切换样本剔除，比较不同抖动位置的逐像素深度与覆盖。[满簇回归](../../apps/citadel-studio/src/capture/tests/ndag.rs#L310)验证硬件和计算路径都能显示全部 128 个三角形。审计命令用于统计工作量，计时请移除 `--raster-audit`。关闭 NDAG 遮挡仍保留普通实例路径。若只有快速转向缺块，先追首轮延后与恢复队列。若静止也缺块，逐级核对实例槽、包围体、父子页修补、队列溢出和 Vis64 解码。若像素归属稳定但明暗跳动，继续查 [复现与定位](../lighting/validation.md)。
