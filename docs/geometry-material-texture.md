# 几何、材质和贴图，下一步先改哪里

[文档索引](README.md) · [渲染架构](rendering.md) · [剔除流程](ndag-culling.md) · [表面求值](lighting/surface.md) · [画面诊断](lighting/validation.md)

本次对照以本项目 [`e5673cc`](https://github.com/re-define/new_rust_engine/tree/e5673cce8d193d22221ffba384ebdbab772e1284) 和本地 UE6 开发分支 [`8c55061`](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Build/Build.version) 为准。虚幻链接需要相应源码权限。性能与视觉验证均在本引擎的 Afterlight 场景完成，未在虚幻中运行等价关卡。下文把观测、源码判断和改造建议分开。

**建议先保证每个像素在切换距离、采样位置或驻留页时，仍代表相近的可见面积和反射能量。** 然后按实际热点改善几何页解码、材质执行和纹理供给。现有普通网格、NDAG、材质实例池、虚拟贴图以及硬件光追可以保留。

| 顺序 | 优先解决 | 通过什么判断有效 |
| --- | --- | --- |
| P0　正确性 | 修复烘焙贴图的页键别名、奇数尺寸 mip 遗漏。把深度和几何类型加入画面审计 | 不同合法页能往返编码。最外一行、一列参与滤波。异常像素可追溯到真实表面 |
| P1　画质 | 细结构覆盖代理、体素与三角形的误差竞争、遮罩保持与法线方差 | 正反向跨过切换距离，轮廓、平均亮度、半影和高光宽度连续 |
| P2　吞吐 | 热门材质程序专用化、几何页编码与分流、贴图分块异步读取 | 相同画质下，长帧、实际读盘量、GPU 执行时间与 CPU 常驻副本下降 |
| P3　规模 | 光追和光栅共享几何版本与需求，分别选精度。按需引入分层材质和稀疏页表 | 跨镜头快速移动和拥挤场景中，几何、阴影、反射与贴图都能在预算内及时到位 |

## 一、先从街边一盏灯找到真正发生变化的量

![市场固定镜头。左侧红树与自动售货机之间有一排小灯笼](media/market-coverage.png)

上图来自 `market.json` 的固定视角。放大画面左边红树下方的小灯笼，再看[同一段的振荡热图](media/market-coverage-heat.png)。[检测算法](../apps/citadel-studio/src/capture.rs#L103)对每个像素计算最终画面亮度。相邻两次变化方向相反时取较小的振幅，再取整段最大的这类振幅。一次性由暗变亮不会被当成连续闪烁。热图也标出轻微变化，表中只计超过 22/255 的像素。

`steady_jitter` 固定模拟和镜头，保留投影抖动，先预热 32 帧，再读 16 帧。下面是 1280 × 720、时间参数 `--hour 20.65`、关闭 NPC 时的独立对照。两组资产变化只在临时诊断程序中改变 `RibbedLamp` 的装配，项目场景、模型和默认渲染路径未修改。

| 同一机位的条件 | 整帧严重振荡像素 | 灯笼附近 |
| --- | ---: | ---: |
| 正常渲染 | 48 | 42 |
| GI 改为 IBL，关闭反射 | 44 | 41 |
| 再切全灯枚举，关闭阴影、透射和粒子 | 37 | 34 |
| 正常渲染，只把灯笼红箍改为普通网格 | 151 | 145 |
| 正常渲染，只去掉灯笼红箍 | 6 | 0 |

局部区域取 `385 ≤ x < 448`、`384 ≤ y < 448`。固定子像素采样位置后，正常渲染的 `held_no_jitter` 对照为零。[可见性读回](../crates/engine-render-core/src/systems/output.rs#L51)和[Vis64 编码](../shaders/common.slang#L501)进一步表明，正常渲染中这 42 个像素全都在普通三角形与 NDAG 三角形之间变化，逆深度相对极差小于 1%。例如 `(428,412)` 的亮度约从 177 降至 52 又回升到 165。读取类型和深度比比较原始槽号更可靠，压紧队列的槽位可以每帧重排。

[灯笼模型](../scenes/afterlight/blender/signage.py#L56)用发光罩和细红箍表现灯笼。[导入规则](../scenes/afterlight/src/library.rs#L225)使此处 508 个三角形的发光罩走普通网格，3,520 个三角形的红箍走簇路径。[相机](../scenes/afterlight/cameras/market.json)使用 60° 垂直视场和 0.065 米近面。按[逆深度投影](../crates/engine-render-core/src/snapshot.rs#L364)估算正对镜头时的尺度，局部朝向和圆柱曲率会进一步改变结果。

```text
视深 ≈ 0.065 / 0.002299 ≈ 28.3 米
每米像素数 ≈ 360 / tan(30°) / 28.3 ≈ 22
红箍直径 ≈ 2 × 0.0095 × 0.74 × 22 ≈ 0.31 像素
排列间距 ≈ 0.061 × 0.74 × 22 ≈ 0.99 像素
```

同一个像素中心轻微偏移，可能从一条暗红色细线落到明亮的发光罩上。将两者都改成普通网格，问题仍在且更强。因此，**红箍覆盖是这个区域的主要变量**。这个实验无法把其余六个像素归为相同成因，也没有证明每次跳动都来自 LOD 切换。

**建议的通用处理**　为共享一块投影面积的细杆、百叶、灯罩骨架、密集叶片提供组级远景表示。离近时保留几何，足迹大到无法解析间距时，按多方向超采样得到覆盖率和条件颜色。例如遮挡比例为 `c`，不透光细杆与后方发光罩的简化出射光为 `c × 杆的出射光 + (1−c) × 灯罩的出射光`。在场景线性空间计算，分开保存发光与受光项。斜视时保留方向相关遮挡，阴影和反射也要读同一组覆盖统计。交接时让原始和简化表示的可见权重互补，避免同一光源发两次光。验收时同时比较振荡、轮廓和区域总亮度，直接隐藏细线只能作为诊断。

## 二、几何，先把误差定义和运行时成本对上

### 从源模型到一帧可见性

普通网格走[实例裁剪](../shaders/cull_frustum.slang)和索引绘制。NDAG 离线把三角形分簇、分组，简化一组得到父层，建立 BVH8 和流送页。运行时[展开节点](../shaders/cluster_bvh.slang)，[判断驻留和可选层级](../shaders/ndag.slang#L170)，再做[簇级筛选与分流](../shaders/cluster_occlusion.slang)。主轮借用上帧的深度，暂缓不确定对象。用新画出的深度建立中间 Hi-Z，恢复轮重测暂缓的内容。两条网格路径共用可见性缓冲，材质解析可以看到一致的深度和几何类别。

对应的虚幻入口是 [层级误差、投影边长与光栅选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteClusterCulling.usf#L255-L310)、[两阶段遮挡控制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteCullRaster.cpp#L3255)和[按材质范围组织光栅工作](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteRasterBinning.usf#L728-L797)。两边都有细粒度裁剪与混合光栅。当前优先级应放在**选哪一层、保留哪些属性、同一批线程处理什么内容**。

### 1　烘焙时比较可见误差

本项目的[边折叠代价](../crates/engine-assets/src/dag_bvh/qem.rs#L347)在两个已有端点评估误差，结合 UV、法线与外观差异。[外观统计](../crates/engine-assets/src/dag_bvh/quality.rs#L68)已考虑面积、法线分布、颜色和发光差异。[方向轮廓](../crates/engine-assets/src/dag_bvh/projection.rs#L93)用三个轴向的投影掩码比较覆盖差和边沿位移。这些都有价值。局限在于只选已有端点会约束新表面的位置，三张轴向掩码也不一定能揭示斜视时的薄片空隙。

[虚幻的三角形简化](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Cluster.cpp#L966-L1146)对不同属性设置代价，锁定组边界，可按选项处理 UV 和保形。[体素分支](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/ClusterDAG.cpp#L1479-L1575)先看模型的保形设置与孩子类型。在能同时尝试两种表示时，它比较体素尺寸和三角形简化误差，并要求候选能满足体素、砖块和拆分限制。选择体素的条件并不等于所有 Nanite 模型必须体素化。

这里的[父层选择](../crates/engine-assets/src/dag_bvh.rs#L2222)在 QEM 不可用或当前层簇数很少时允许体素胜出，即使当前误差比较对它不利。体素比较中总面积和总发光差异的独立代价也被置零，保留了材质与法线项。这样做有原因，体素格面积和三角形展开面积不能直接等价。但对逆光树冠、横向藤蔓、发光格栅，**可见投影的总能量**仍能统一比较。

建议在烘焙器保留两到三个候选。以相同视角、相同像素足迹比较轮廓、空隙率、亮度和方向法线。对枝叶增加斜视和逆光方向，对变形网格补几组代表姿态。有效候选必须满足内存与误差约束，无法继续降面时允许保留较重的切面或改用组级代理。将选择原因记录到烘焙报告。相机向前和向后走同一段路，分别锁页和开放流送，才能区分烘焙误差与页延迟。灯笼的对照证明了细结构问题，不能用来证明体素分支在那一帧执行过。

### 2　保留混合光栅，按真实工作分类

软光栅是 GPU 计算着色器绘制小三角形和体素砖，与软件光线追踪无关。这里仍以硬件作为场景射线求交后端。建议先给[光栅分派](../crates/render-geometry/src/raster.rs)与[小三角形绘制](../shaders/cluster_soft_rast.slang)记录每批候选数、实际覆盖样本、深度测试失败、遮罩采样数和时间。窄长叶片的包围盒可能很大，实际只覆盖少数像素。按最长边单独决定路线，难以预测遮罩、变形与空像素的成本。

用“预计覆盖量、屏幕长宽比、是否求遮罩、是否需要变形”形成少量可解释的档位，先在离线回放中找交叉点。参考[虚幻的工作组计数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteRasterBinning.usf#L303-L342)，仅在同组批量足够大时增加分桶。保留普通网格给小型发光部件、简单索引资产与暂不适合聚簇的程序几何。普通网格和 NDAG 共用同一套覆盖、材质和运动约定，避免把网格类型变成画质设置。

### 3　把磁盘格式、驻留格式和光追几何分开

[几何分页](../crates/engine-assets/src/dag_paging.rs#L511)已有根页、流页、依赖和修补块。[异步读取与 CRC](../crates/engine-render-core/src/geometry_streaming/io.rs)完成后，[安装器](../crates/engine-render-core/src/geometry_streaming/install.rs)按预算处理满足依赖的页。顶点已做八面体法线等打包，页面主体接近 GPU 直接可用的布局。优点是安装简单，代价是磁盘和传输预算仍需要承担许多完整属性。

虚幻可以沿[装页](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodePageAssignment.cpp#L122)、[几何编码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodeGeometryData.cpp#L129-L157)、[三角形索引编码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodeTriStrip.cpp#L47)、[上传与分阶段转码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Nanite/NaniteStreamingPageUploader.cpp#L316-L368)和[父页相关解码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteTranscode.usf#L596)追踪。建议先做独立页内的位置量化、局部索引和重复顶点压缩。用共享量化格点或边界原值确保相邻页共边位置一致。先核算每可见三角形的磁盘字节、解码耗时和首次可绘制延迟，再决定是否引入跨页引用。跨页引用会加重父页锁定与失效恢复。

[光追模板](../crates/engine-render-core/src/cluster_templates.rs#L188)和[实例化](../crates/engine-render-core/src/ray_scene.rs#L342)已有静态、刚性分段、蒙皮和风动路径。模板依据源网格的三角形构建，与当前光栅细节页的选择分开。[虚幻页需求与可选的按需 CLAS](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Rendering/NaniteStreamingManager.cpp#L3921-L3993)展示了如何把流送页状态与光追簇加速结构的构建联系起来。该分支有条件，不能假定每个项目都启用。

建议保留预编译模板，以“资产代次、几何组、形变版本”关联光栅与光追数据。屏幕、反射和阴影分别上报需要的误差。近处光栅细化，离屏反射仍可保留较粗的有效父表示。只有新 CLAS、BLAS 与材质绑定都有效后才更新 TLAS 引用，并等在途帧结束后回收旧版本。这样可以缩小高精度光追工作集，又不会因为相机转身把镜中物体卸掉。

## 三、材质，从着色模型分桶走到按程序执行

### 已经分离了什么

[材质键与实例参数](../crates/engine-assets/src/material.rs)决定对象用哪一组参数和纹理。[材质图编译](../crates/engine-assets/src/material_graph.rs#L304)检查依赖、折叠常量，从输出回溯有效节点，另生成只计算透明度的可见性程序。[程序池](../crates/engine-render-core/src/gpu_scene/programs.rs)按程序内容共享 GPU 常驻数据。实例可以更换贴图或着色参数，没必要让每一个像素携带一份程序。

屏幕先出 Vis64，再由[计数](../shaders/material_bin_count.slang#L28)、[预留](../shaders/material_bin_reserve.slang)和[分发](../shaders/material_bin_scatter.slang#L23)将可见像素送入 PBR、卡通、植被、水、发光、地形六类。[三角形解析](../shaders/material_resolve.slang#L27)重建透视校正的重心和纹理梯度，读取顶点属性。体素命中时校验外观标签，能安全复用才取预烘焙值。[完整材质求值](../shaders/material_eval.slang#L244)也被硬件射线交点使用。

### 1　程序和参数用不同的更新频率

两个像素都属于 PBR，一个只需要常量颜色，另一个要混合多张贴图。六类分桶解决了大类分歧，[表达式解释循环](../shaders/material_ops.slang#L17)依然在 GPU 上读取操作码和寄存器，当前程序规模受 16 个寄存器限制。相同程序对象已经去重，执行指令的工作仍由像素承担。

在 UE6 中先看[新旧翻译器的选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialTranslator.cpp#L196-L222)。走中间表示的路径可以跟到[生成纹理读取代码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialMIRToHLSL.cpp#L2300-L2358)和[导数生成](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialMIRToHLSL.cpp#L2526)。[翻译缓存预取](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialTranslatorDDC.cpp#L308)、[着色器映射身份](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/RenderAssets/Private/Materials/MaterialShared.cpp#L262)分别解决离线产物复用和实际着色程序选择。虚幻存在多条编译路径，不能把一个翻译器当成所有材质的唯一入口。

**建议**　先统计每个程序每帧着色像素数、指令类型、取样数和同一子组内的不同程序数。把表达式分成资产常量、实例参数、每帧公共项与像素项。对高频的程序结构生成专用 Slang 入口，少见组合继续走现有解释器。键包含程序拓扑、静态特性、通道需求、着色阶段、编译器与布局版本。颜色、纹理句柄和可变参数留在数据表。一次换贴图不应触发重编译。缓存未命中时先运行等价的解释路径。

### 2　根据导数需求决定如何派发

[虚幻的着色管线表](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteShading.cpp#L647)和[导数需求分类](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf#L820-L849)能区分独立像素与四像素组。[四像素组写掩码与辅助线程](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf#L672-L706)说明有些线程只为相邻像素提供导数，并不写最终颜色。若一条细线只覆盖一个像素，为它启用整组就有额外成本。

本项目已有解析梯度，普通 UV 变换和常量材质可直接用单像素路径。遇到程序位移、非线性坐标扭曲或复杂分支时，编译器先尝试传播解析导数。确实需要屏幕邻居才使用四像素组，且跨三角形边界时必须从同一基元重建辅助值。按程序分桶的收益要扣掉预留、排序和空线程。先只对像素数足够多且指令显著不同的程序试验。

### 3　让同一个表面经得住四种观察

| 访问者 | 当前入口 | 首先验证 |
| --- | --- | --- |
| 主视图 | [三角形、体素与表面输出](../shaders/material_resolve.slang#L353) | 法线、粗糙度、发光和动态参数在表示切换时是否一致 |
| 遮罩和阴影 | [透明度切片](../shaders/virtual_texture.slang#L375) | 与主视图使用同一裁剪阈值、UV、材质代次和覆盖约定 |
| 硬件射线 | [光束足迹](../shaders/ray_surface.slang#L104)、[透明度判定](../shaders/ray_coverage.slang#L51) | 斜视时的贴图层级以及屏幕外反射读到的细节 |
| 远景烘焙 | [外观指纹和材质采样](../crates/engine-assets/src/appearance.rs) | 参数或贴图变化后，能否及时拒绝不再匹配的烘焙值 |

建议让编译产物声明“需要哪些属性、使用什么坐标、哪些项能离线求值、缺页时能否保守遮挡”。同一份程序按观察需求生成完整着色、覆盖测试、射线命中与远景烘焙四个输出切片。做一块带开孔、涂层和自发光的测试板，让相机、阴影和镜中倒影同时观察它，再切换材质实例。

[虚幻的 Substrate 分类](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Substrate/SubstrateMaterialClassification.usf#L173-L208)提供另一层参考。可以先把清漆、透射、各向异性等附加项按实际需要组织成紧凑数据，简单像素只读基础字段。等多层材质真正成为成本时，再扩展到多层散射分量和专用光照分类。把每张贴图做成可查询的 ECS 实体不会自动改善这些像素成本，资产池与实例引用仍然合适。

## 四、贴图，先修两条能独立复现的边界

### 1　烘焙器能产生反馈键无法表示的页

[分块](../crates/engine-assets/src/bcn.rs#L705)把大于 128 像素的非调色板贴图按 128 像素内区和四像素边界拆页。[CPU 页键](../crates/engine-render-core/src/virtual_texture.rs#L57)和[GPU 反馈](../shaders/virtual_texture.slang#L65)给 X、Y 各留五位，每轴最多 32 页。[运行时生产者](../crates/engine-render-core/src/virtual_texture.rs#L550)限制到 4096，烘焙资源能在这个限制之外产生更多列。这里的限制来自反馈字段，显卡能否创建 8K 图像是另一回事。

用本次构建的资产库烘焙一行像素，再调用实际的页键编码和解码。4096 像素有 32 列，末列 31 能正确还原。4097 像素产生 33 列，末列 32 被还原成 0。8192 像素的末列 63 被还原为 31。行方向相同。**这是可重现的地址别名风险**，无需等到显存耗尽才会发生。当前场景的灯笼问题有自己的几何对照，不能归到这个缺陷上。

建议先让烘焙、注册、页表与着色器共享一套可表示范围，超范围明确报错或改用可用的整图路径。下一步给页键重新分配位宽或编码成“描述符索引加线性虚拟页号”。保留空键，给迟到反馈验证资产代次。同步检查页表容量、页表项、父级寻址和缓存版本。覆盖 4096、4097、8192、纵向长图和 ID 回收，不要只在 CPU 扩大坐标。

### 2　奇数尺寸缩小时末行、末列可丢失

[mip 生成](../crates/engine-assets/src/bcn.rs#L164)对 sRGB 颜色在线性空间求均值，对法线先平均再归一化。这两个方向合理。问题在于目标大小向下取整后，采样固定取 `2x` 与 `2x+1`。当宽度从 3 变到 1，源列 2 完全没有机会入选。

以下最小例子可放在引用 `engine-assets` 的 Rust 测试中复现，数值来自当前库的调用结果。

```rust
use engine_assets::generate_rgba8_mip_chain;

let line = [0u8, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255];
let chain = generate_rgba8_mip_chain(&line, 3, 1, false, false, true);
let red = chain.last().unwrap().2[0];
// 当前读出 0。等面积平均应该得到 85。
println!("{red}");
```

将白点移到前两列任一列，当前结果变成 128。竖向 1 × 3 和 3 × 3 右下角也可复现。正常的 4 × 1 对照得到 64。建议保留标准的 mip 尺寸，改按每个目标像素在上一层覆盖的连续区间积分。例如横向范围是 `[xW/w, (x+1)W/w)`，每个源列乘其重叠长度。偶数尺寸保持快速的四点路径。对线性通道测均值守恒，对 sRGB 比较解码后的能量。更新烘焙版本，避免旧的 `.vtex` 继续命中。

### 3　根据纹理用途改变过滤

截断透明度有个反直觉的性质。一半白一半黑滤成一个 0.5 的像素后，与 0.5 比较只能得到全开或全关。即使均值没有变化，叶片的投影面积和阴影也可能变厚或消失。本项目的[遮罩读取](../shaders/virtual_texture.slang#L245)以第零层为请求入口，依赖已驻留父级，常规贴图也取第零层。完整材质则走梯度选层。[虚幻的覆盖统计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L450)和[按阈值缩放 mip](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L943-L989)提供了可选的保覆盖思路。

建议为遮罩记录实际裁剪阈值，按每层通过比例求缩放，并让主视图、可见性、阴影和光追裁剪共享覆盖约定。若同一贴图被多个阈值使用，按阈值族保存校正关系。极远处只剩一两个像素时仍需要面积表示或稳定的概率测试，硬阈值没有足够分辨率表达半透明覆盖。

法线方向分散时，平均向量会缩短。归一化可以还原方向，却抹掉了分散程度。[现有高光抗锯齿](../shaders/material_resolve.slang#L385)已经合并几何法线变化、烘焙坡度与部分体素信息。可参考[法线长度合成粗糙度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L3250-L3302)，在归一化前取出额外方差，按贴图层级补入粗糙度。明确法线贴图与几何方差各负责哪个尺度，防止重复放宽高光。对金属雨棚、湿砖和植物分别测高光宽度、能量和相机移动时的亮点寿命。

### 4　让虚拟贴图真正按块从磁盘读取

目前[带梯度的采样](../shaders/virtual_texture.slang#L148)根据像素足迹和各向异性估算 mip，向邻层过渡，按时空位置稀疏发反馈。[页表构建](../crates/engine-render-core/src/virtual_texture.rs#L880)令缺页直接指到已驻留祖先，页变细时还有渐变。物理池按格式区分，[烘焙和运行时来源](../crates/engine-render-core/src/virtual_texture.rs#L277)允许文件贴图与程序生产者并存。这些功能应保留。

差距主要在页面到达之前和请求产生之后。

1. **磁盘到 CPU。** [缓存读取](../crates/engine-assets/src/bcn.rs#L920)一次读入完整文件，将瓦片负载复制到内存。[取出瓦片](../crates/engine-render-core/src/virtual_texture.rs#L1051)从内存取切片或调用运行时生产者。超大资产库会扩大首次加载和 CPU 驻留成本。虚幻可从[构建分块信息](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/RenderCooker/Private/VT/VirtualTextureDataBuilder.cpp#L408-L447)、[请求块数据与转码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/VT/VirtualTextureChunkManager.cpp#L139-L205)追到[生产物理页](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTextureSystem.cpp#L2164)。建议常驻索引与最低层数据，把相邻瓦片编为可独立校验的块，复用引擎异步 IO、取消、限流和任务系统。已经是可上传格式时跳过转码。按块合并请求，按页判断是否仍值得安装。
2. **选择装入哪些页。** 本项目三种物理池各算压力，[选择全局偏置](../crates/engine-render-core/src/virtual_texture.rs#L1202)取最大值，[视图上传](../crates/engine-render-core/src/gpu_scene/systems.rs#L684)后整帧材质共用。一个紧张的池可能让其他池里的纹理也变糊。虚幻有[物理空间级驻留统计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTexturePhysicalSpace.cpp#L243)与[请求汇总](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTextureSystem.cpp#L2671)。建议按池与使用优先级分配预算，给同一材质的颜色、法线、ORM 定义允许的层级差。把最近可见、投影尺寸、遮罩敏感度、缺页时长和预测到达时间分开计分。此次巡游的峰值全局偏置为零，没有实测到池压力导致的模糊。
3. **谁有资格发反馈。** [次级表面](../shaders/ray_surface.slang#L90)会用光束宽度估算足迹，但主动关闭贴图页反馈。这样避免大量离屏请求，也意味着只出现在镜中的店面不会因为这次命中主动变清晰。建议只让有持续屏幕贡献、粗糙度足够低的反射命中额外提交低优先级需求。按页合并并限额，漫反射远场继续读较粗层。镜头转动时观察主视图是否被挤出。
4. **虚拟地址和采样。** [反馈选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L73)、[各向异性层级选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L176-L186)和[间接寻址与页表读取](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L360-L420)可作为比较入口。当前物理边界只有四像素，[梯度上限](../shaders/virtual_texture.slang#L114)会限制斜视长足迹。先验证倾斜路面上的清晰度和跨页接缝，再评估更宽边界、跨页多点读取或更大的瓦片。边界增加会消耗物理容量，应该配合命中率和带宽判断。

## 五、如何复测，怎样排期

### 固定镜头和巡游需要分别看

```powershell
cargo build --release --locked -p citadel-studio
$studio = ".\target\release\citadel-studio.exe"
& $studio --scene afterlight --camera scenes/afterlight/cameras/market.json --npcs 0 --hour 20.65 --rays hardware --flicker-audit target/market-coverage
& $studio --scene afterlight --npcs 48 --hour 20.65 --rays hardware --benchmark 360 --gpu-overlap --gpu-profile target/geometry.csv --stream-report target/world.csv --validate-resources
```

固定镜头比较 `held_no_jitter`、`steady_jitter` 和 `steady_motion`，避免把冷启动、采样抖动和运动混成同一组数据。普通审计输出画面、热图及全帧统计。本文的局部深度关联还使用了一次性诊断构建，在读回图像的同一帧读取 `metrics.visibility`，按相同坐标比较最高两位几何种类和高 32 位深度。复查时可以参考[深度读取测试](../apps/citadel-studio/src/capture/tests/ndag.rs#L45)。诊断资产变体不属于常规启动参数。

巡游在 RTX 5070 上依次运行。默认 720p，另用 `--width 1920 --height 1080` 检查分辨率。关闭遮挡的对照加 `--dag-hiz none`，全硬件光栅对照加 `--sw-triangle-px 0 --sw-brick-px 0`。每次更换输出文件名。测量使用[运行时计数](../apps/citadel-studio/src/benchmark.rs#L146)和队列时间戳，不含编辑器。去掉每份 CSV 最初 30 帧，先对每帧同类阶段求和，再对帧取中位数。计时会受屏障和队列等待影响，不能当成纯着色器时间或跨队列整帧节省。

* 默认与重复对照的主轮加恢复轮光栅约为 1.33 和 1.30 ms。关闭 Hi-Z 时约 2.62 ms，主视图三角形提交从每帧约 2,013 万增至 3,111 万。全部使用硬件光栅时光栅阶段约 1.74 ms。这里合计 `VisibilityGeometry`、`ClusterSoftRast` 和 `BrickSoftRast`，没有将体素砖当成三角形。关闭 Hi-Z 虽省掉部分裁剪工作，仍增加了光栅负担。
* `Material` 前缀阶段从 720p 的约 0.42 ms 增至 1080p 的约 0.98 ms。720p 下其中约 0.26 ms 属于 PBR。能据此确定分辨率敏感性，不能由此推出解释器独自占了这些时间。先收集程序分布与取样代价，再决定专用化。
* 默认巡游结束时几何流页和 VT 的物理池都接近装满，未出现队列溢出或资源生命周期错误。池内会保留冷页，已分配比例不等于当前需求。必须用更大的资产集合、可重复的冷启动与受限 IO 对照，再判断页抖动和磁盘吞吐。

### 改动由谁负责

[资产层](modules/engine-assets.md)定义烘焙版本、页键上限、覆盖与外观语义。[渲染核心](modules/engine-render-core.md)管理请求、安装、版本与退休。[几何系统](modules/render-geometry.md)决定可绘制的切面和光栅任务。[材质系统](modules/render-material.md)声明每条路径需要的属性与纹理足迹。World 只提供位置、表示和资产身份。不要用区块驻留级别硬编码阴影精度、贴图 mip 或材质质量。

第一批改动可先为两个贴图边界建立自动回归，再为细结构补“覆盖和能量”测试。第二批用同一套诊断比较烘焙候选与程序分派。最后再改变磁盘布局和光追页生命周期，每次只变一个可测因素。这样即使整体帧率不变，也能分清改进究竟发生在画质、响应速度还是资源上限。
