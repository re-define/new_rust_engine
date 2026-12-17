# 几何、材质和贴图，P0 到 P2 的实现与对照

[文档索引](README.md) · [渲染架构](rendering.md) · [剔除流程](ndag-culling.md) · [表面求值](lighting/surface.md) · [画面诊断](lighting/validation.md)

原始诊断以本项目 `e5673cc` 和本地 UE6 开发分支 [`8c55061`](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Build/Build.version) 为准。虚幻链接需要相应源码权限。本文已补入后续 P0 到 P2 的实现与 Afterlight 实测。新旧版本在本引擎中运行，虚幻部分只比较源码机制。

**先确定画面中的一个像素实际看到了什么。** 如果采样位置在暗格栅和灯芯之间跳动，光照历史再稳定也不能替代面积过滤。如果采到错误的贴图页，单纯增加缓存也无法修正地址。解决这两类问题之后，再分别计算烘焙、IO 和 GPU 路径的代价。

| 阶段 | 改动 | 如何检查 |
| --- | --- | --- |
| P0　正确性 | 统一 16K 页坐标，拒绝迟到反馈，按面积降采样，把可见性接入审计 | 检查长条纹理的最后一页、奇数尺寸边缘以及振荡峰值所在三帧 |
| P1　画质 | 为配对细节保存方向覆盖，多方向比较父级几何，校正遮罩并保留法线方差 | 固定采样与抖动对照，往返观察格栅，按深度数开孔面积 |
| P2　吞吐 | 专用化常用材质，独立编码几何页，按工作量分流，按需异步读取贴图块 | 分开看每阶段耗时、归档字节、巡游请求字节和无计时吞吐 |
| P3　后续 | 光追和光栅共享几何版本与需求，分别选精度。按需引入分层材质和稀疏页表 | 跨镜头快速移动和拥挤场景中，几何、阴影、反射与贴图都能在预算内及时到位 |

## 一、先从街边一盏灯找到真正发生变化的量

![市场固定镜头。左侧红树与自动售货机之间有一排小灯笼](media/market-coverage.png)

上图来自 `market.json` 的固定视角。放大画面左边红树下方的小灯笼，再看[同一段的振荡热图](media/market-coverage-heat.png)。[检测算法](../apps/citadel-studio/src/capture/audit.rs#L52)对每个像素计算最终画面亮度。相邻两次变化方向相反时取较小的振幅，再取整段最大的这类振幅。一次性由暗变亮不会被当成连续闪烁。热图也标出轻微变化，表中只计超过 22/255 的像素。

`steady_jitter` 固定模拟和镜头，保留投影抖动，先预热 32 帧，再读 16 帧。下面是 1280 × 720、时间参数 `--hour 20.65`、关闭 NPC 时的独立对照。前五行是改造前的诊断，最后一行是本轮默认路径。更换或移除红箍仅用于旧版的独立对照。

| 同一机位的条件 | 整帧严重振荡像素 | 灯笼附近 |
| --- | ---: | ---: |
| 改造前正常渲染 | 48 | 42 |
| GI 改为 IBL，关闭反射 | 44 | 41 |
| 再切全灯枚举，关闭阴影、透射和粒子 | 37 | 34 |
| 正常渲染，只把灯笼红箍改为普通网格 | 151 | 145 |
| 正常渲染，只去掉灯笼红箍 | 6 | 0 |
| P0 至 P2，保留两层原始网格并启用配对过滤 | 6 | 0 |

局部区域取 `385 ≤ x < 448`、`384 ≤ y < 448`。固定子像素采样位置后，正常渲染的 `held_no_jitter` 对照为零。[可见性读回](../crates/engine-render-core/src/systems/output.rs#L51)和[Vis64 编码](../shaders/common.slang#L503)进一步表明，旧版这 42 个像素全都在普通三角形与 NDAG 三角形之间变化，逆深度相对极差小于 1%。例如 `(428,412)` 的亮度约从 177 降至 52 又回升到 165。读取类型和深度比比较原始槽号更可靠，压紧队列的槽位可以每帧重排。

[灯笼模型](../scenes/afterlight/blender/signage.py#L56)用发光罩和细红箍表现灯笼。[导入规则](../scenes/afterlight/src/library.rs#L269)使此处 508 个三角形的发光罩走普通网格，3,520 个三角形的红箍走簇路径。[相机](../scenes/afterlight/cameras/market.json)使用 60° 垂直视场和 0.065 米近面。按[逆深度投影](../crates/engine-render-core/src/snapshot.rs#L364)估算正对镜头时的尺度，局部朝向和圆柱曲率会进一步改变结果。

```text
视深 ≈ 0.065 / 0.002299 ≈ 28.3 米
每米像素数 ≈ 360 / tan(30°) / 28.3 ≈ 22
红箍直径 ≈ 2 × 0.0095 × 0.74 × 22 ≈ 0.31 像素
排列间距 ≈ 0.061 × 0.74 × 22 ≈ 0.99 像素
```

同一个像素中心轻微偏移，可能从一条暗红色细线落到明亮的发光罩上。将两者都改成普通网格，问题仍在且更强。因此，**红箍覆盖是这个区域的主要变量**。这个实验无法把其余六个像素归为相同成因，也没有证明每次跳动都来自 LOD 切换。

**现在的处理。** [模型清单](../scenes/afterlight/blender/signage.py#L59) 显式声明前层、背层和间距。导入时[向 26 个方向投影](../crates/engine-assets/src/coverage.rs#L77)。每个方向分别绘制两层最近深度，以两层投影并集为分母，以发光面实际可见的样本数为分子。这样同一盏灯正看和斜看可以有不同的透光比例。模型名称和材质分配留在场景，算法放在资产层。

近处仍能分清每根红箍时，像素保留真实命中。[过滤](../shaders/surface.slang#L78) 将像素或射线足迹换算到物体空间，按它与格栅间距的比例渐变。远处无论落在红箍还是灯芯，都趋向同一组分量。若透光比例为 `f`，发光部分接近 `f × 灯芯辐射度`，前层反射部分按 `1−f` 缩放。方向覆盖与材质一起保存，深度、运动和外轮廓仍来自真实几何。配对只适用于同一局部空间的刚性不透明细节与常亮背层，无法自动替任意树叶、蒙皮或分层材质建立代理。

**复测。** 灯笼区域的平均显示亮度约从 75.71 变到 76.30，强振荡像素从 42 减至 0。再沿[往返路线](../scenes/afterlight/cameras/lamp-detail.json) 比较同一盏灯，从 2 米退到 30 米再返回。在距离 28 米的两个机位，灯具局部逐像素亮度差的绝对值均值由 3.31 降到 0.09。在 2 米处则约为 1.52 和 1.53。28 米的局部平均显示亮度也从约 150 变到 162，不能把减小闪烁解释为完全保持原画面。显示亮度受曝光和颜色映射影响，这项检查无法证明物理辐射度严格守恒。

剩余六个像素来自画面其他位置。其中 `(492,331)`、`(499,342)` 和 `(499,343)` 在三帧中往返切换约 5 米的视深。只比较几何类型会漏掉后两处，它们都属于簇。另三处还需要表面身份与分项光照才能确诊。相同条件下，`neon-floor.json` 的 `steady_jitter` 没有超过阈值的像素。

## 二、几何，先把误差定义和运行时成本对上

### 从源模型到一帧可见性

普通网格走[实例裁剪](../shaders/cull_frustum.slang)和索引绘制。NDAG 离线把三角形分簇、分组，简化一组得到父层，建立 BVH8 和流送页。运行时[展开节点](../shaders/cluster_bvh.slang)，[判断驻留和可选层级](../shaders/ndag.slang#L170)，再做[簇级筛选与分流](../shaders/cluster_occlusion.slang)。主轮借用上帧的深度，暂缓不确定对象。用新画出的深度建立中间 Hi-Z，恢复轮重测暂缓的内容。两条网格路径共用可见性缓冲，材质解析可以看到一致的深度和几何类别。

对应的虚幻入口是 [层级误差、投影边长与光栅选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteClusterCulling.usf#L255-L310)、[两阶段遮挡控制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteCullRaster.cpp#L3255)和[按材质范围组织光栅工作](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteRasterBinning.usf#L728-L797)。两边都有细粒度裁剪与混合光栅。这次改动集中在**选哪一层、保留哪些属性、同一批线程处理什么内容**。

### 1　烘焙时比较可见误差

本项目的[边折叠代价](../crates/engine-assets/src/dag_bvh/qem.rs#L347)在两个已有端点评估误差，结合 UV、法线与外观差异。[外观统计](../crates/engine-assets/src/dag_bvh/quality.rs#L68)已考虑面积、法线分布、颜色和发光差异。[方向轮廓](../crates/engine-assets/src/dag_bvh/projection.rs#L242)用三个轴向和四个斜向比较空隙和边沿位移，再沿正反方向看哪些发光表面仍然可见。斜看细枝时，原本恰好重合的枝叶会分离，这时更容易识别错误填孔。端点折叠仍限制新顶点位置。

[虚幻的三角形简化](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Cluster.cpp#L966-L1146)对不同属性设置代价，锁定组边界，可按选项处理 UV 和保形。[体素分支](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/ClusterDAG.cpp#L1479-L1575)先看模型的保形设置与孩子类型。在能同时尝试两种表示时，它比较体素尺寸和三角形简化误差，并要求候选能满足体素、砖块和拆分限制。选择体素的条件并不等于所有 Nanite 模型必须体素化。

这里的[父层选择](../crates/engine-assets/src/dag_bvh/reduction.rs#L85)让合法的三角形和体素候选竞争。两者使用同一组方向与投影范围，结合几何偏差、子层累计误差、可见覆盖、法线和材质外观比较。体素的六个面不能直接和叶片展开面积相加比较，朝向观察者且未被遮住的部分才决定看到多少发光。额外样本可用于下一次体素化，但未被画出的样本不算本层可见贡献。

体素候选的覆盖或发光损失过大时允许调整一次格距。仍不合格就拒绝。无法继续有效简化三角形时允许保留较重的切面，避免为减少簇数而接受错误轮廓。[选择与回退](modules/engine-assets.md#三角形与体素的切换误差)记录到归档，热烘焙也能在 `mesh_costs.csv` 中查看。此次常驻根页从 1,122 增至 1,186，流送页从 2,054 降至 2,021。可见误差约束有实际成本。离线评估不能覆盖所有风动和蒙皮姿态。

### 2　保留混合光栅，按真实工作分类

这里的计算光栅是 GPU 计算着色器执行小三角形和体素砖绘制，场景射线仍用硬件光追。簇通过遮挡与误差检查后，先提交几何页反馈，才用[本帧投影](../shaders/common.slang#L1094) 检查是否能触及像素中心。刚性无位移的简单簇可以用定向盒收紧包围球。体素簇的包围球考虑错位砖块沿每个轴最远的端点。变形簇用保守边界，跨近裁面的簇保留。[三组相位回归](../apps/citadel-studio/src/capture/tests/ndag.rs#L178) 用固定驻留与相同几何切面比较，测试视角的提交量从约 2,696 万个三角形降至约 2,340 万，逐像素深度与覆盖差异均为零。

斜长叶片的包围盒很大，实际覆盖却可能很少。[烘焙代价](../crates/engine-assets/src/dag_paging/raster.rs#L12) 同时考虑最长边和面积，结合运行时投影尺度、蒙皮与遮罩决定分流。完全不透明的硬件簇可以早测深度，遮罩和 HLOD 交接单独绘制，两个列表从同一缓冲区的两端分配。计算光栅只在判定公共边归属时加偏置，插值深度使用未偏置的边值。细节见[队列和光栅分流](ndag-culling.md#队列和光栅分流)。普通索引网格仍可独立绘制，共用材质、可见性输出与运动约定。 对照[虚幻的工作组计数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteRasterBinning.usf#L303-L342)可见，这里只给能提前测深度和需要覆盖测试的硬件簇分配两个绘制区间，未做任意光栅材质的动态分桶。

### 3　把磁盘格式、驻留格式和光追几何分开

[几何分页](../crates/engine-assets/src/dag_paging.rs#L517)已有根页、流页、依赖和修补块。[异步读取与 CRC](../crates/engine-render-core/src/geometry_streaming/io.rs)完成后，[安装器](../crates/engine-render-core/src/geometry_streaming/install.rs)按预算处理满足依赖的页。NDAG v12 [独立编码](../crates/engine-assets/src/dag_paging/codec.rs#L60) 保留原始顶点属性，去掉局部三角形索引可恢复的填充字节，再对单页体使用 LZ4。没有收益或填充字节有实际意义时存原页。工作线程先验文件范围和 CRC，再还原索引和完整 GPU 数据。IO 额度用文件长度，上传环和物理槽用解码后大小。单页没有跨页解码依赖，父页仍要满足层级发布的约束。

虚幻可以沿[装页](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodePageAssignment.cpp#L122)、[几何编码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodeGeometryData.cpp#L129-L157)、[三角形索引编码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodeTriStrip.cpp#L47)、[上传与分阶段转码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Nanite/NaniteStreamingPageUploader.cpp#L316-L368)和[父页相关解码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteTranscode.usf#L596)追踪。本轮只使用独立无损编码。没有引入有损位置量化，跨页共边位置可以逐字节还原。进一步压缩时要一起衡量父页锁定、解码工作和失效恢复。

[光追模板](../crates/engine-render-core/src/cluster_templates.rs#L188)和[实例化](../crates/engine-render-core/src/ray_scene.rs#L350)已有静态、刚性分段、蒙皮和风动路径。模板依据源网格的三角形构建，与当前光栅细节页的选择分开。[虚幻页需求与可选的按需 CLAS](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Rendering/NaniteStreamingManager.cpp#L3921-L3993)展示了如何把流送页状态与光追簇加速结构的构建联系起来。该分支有条件，不能假定每个项目都启用。

**P3 留待后续。** 建议保留预编译模板，以“资产代次、几何组、形变版本”关联光栅与光追数据。屏幕、反射和阴影分别上报需要的误差。近处光栅细化，离屏反射仍可保留较粗的有效父表示。只有新 CLAS、BLAS 与材质绑定都有效后才更新 TLAS 引用，并等在途帧结束后回收旧版本。这样可以缩小高精度光追工作集，又不会因为相机转身把镜中物体卸掉。

## 三、材质，把着色模型和执行成本分开

### 已经分离了什么

[材质键与实例参数](../crates/engine-assets/src/material.rs)决定对象用哪一组参数和纹理。[材质图编译](../crates/engine-assets/src/material_graph.rs#L354)检查依赖、折叠常量，从输出回溯有效节点，另生成只计算透明度的可见性程序。[程序池](../crates/engine-render-core/src/gpu_scene/programs.rs)按程序内容共享 GPU 常驻数据。实例可以更换贴图或着色参数，没必要让每一个像素携带一份程序。

屏幕先出 Vis64，再由[计数](../shaders/material_bin_count.slang#L122)、[预留](../shaders/material_bin_reserve.slang)和[分发](../shaders/material_bin_scatter.slang#L23)将可见像素送入 PBR、卡通、植被、水、发光、地形六类。[分类时](../shaders/material_bin_count.slang#L65) 再把 PBR 拆成常用与扩展两桶。七个执行桶仍写入六种模型，运动重投影、光照和缓存不需要理解新的 PBR 类型。[三角形解析](../shaders/material_resolve.slang#L27)重建透视校正的重心和纹理梯度，读取顶点属性。体素命中时校验外观标签，能安全复用才取预烘焙值。[完整材质求值](../shaders/material_eval.slang#L248)也被硬件射线交点使用。

### 1　程序和参数用不同的更新频率

两个像素都属于 PBR，一个只需要常量颜色，另一个要混合多张贴图。对需要解释的程序，[表达式解释循环](../shaders/material_ops.slang#L17)依然在 GPU 上读取操作码和寄存器，当前程序规模受 16 个寄存器限制。相同程序对象已经去重，执行指令的工作仍由像素承担。

常见的砖墙只需要把底色乘以一个统一色调。[分析器](../crates/engine-assets/src/material_graph.rs#L129) 只有在能证明最终输出就是底色乘有限的统一因子、且没有额外输出时，才把统一部分移到[表面绑定](../crates/engine-render-core/src/gpu_scene/surfaces.rs#L223)。底色和贴图依旧在像素上求值。换参数时重新计算因子，热编辑改成依赖像素的表达式时重新取得程序。这样改变颜色不需要生成新着色器。

在 UE6 中先看[新旧翻译器的选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialTranslator.cpp#L196-L222)。走中间表示的路径可以跟到[生成纹理读取代码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialMIRToHLSL.cpp#L2300-L2358)和[导数生成](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialMIRToHLSL.cpp#L2526)。[翻译缓存预取](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/Materials/Translation/MaterialTranslatorDDC.cpp#L308)、[着色器映射身份](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/RenderAssets/Private/Materials/MaterialShared.cpp#L262)分别解决离线产物复用和实际着色程序选择。虚幻存在多条编译路径，不能把一个翻译器当成所有材质的唯一入口。

[常用入口](../shaders/material_resolve.slang#L405) 编译掉解释、调色板、裁切和方向覆盖的分支。需要这些功能的 PBR 走[扩展入口](../shaders/material_resolve.slang#L410)。`--raster-audit` 也统计折叠像素、解释的操作数和子组中不同程序数。Afterlight 这段 720p 巡游平均每帧约 3,499 个像素复用统一乘色，没有像素留在解释程序上。用这组结果可以评价常用路径，无法估算复杂材质图密集场景的代价。完整的通用材质编译器仍与虚幻存在差距。

### 2　根据导数需求决定如何派发

[虚幻的着色管线表](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Nanite/NaniteShading.cpp#L647)和[导数需求分类](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf#L820-L849)能区分独立像素与四像素组。[四像素组写掩码与辅助线程](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf#L672-L706)说明有些线程只为相邻像素提供导数，并不写最终颜色。若一条细线只覆盖一个像素，为它启用整组就有额外成本。

这里仍用单像素解析梯度。普通 UV 变换和常量材质可以直接求值。若将来增加依赖屏幕邻居的非线性程序，跨三角形边界时必须为同一基元重建辅助值，再决定哪些程序值得四像素派发。现有七个桶没有实现虚幻完整的导数需求分类。

### 3　让同一个表面经得住四种观察

| 访问者 | 当前入口 | 首先验证 |
| --- | --- | --- |
| 主视图 | [三角形、体素与表面输出](../shaders/material_resolve.slang#L354) | 法线、粗糙度、发光和动态参数在表示切换时是否一致 |
| 遮罩和阴影 | [透明度切片](../shaders/virtual_texture.slang#L416) | 与主视图使用同一裁剪阈值、UV、材质代次和覆盖约定 |
| 硬件射线 | [光束足迹](../shaders/ray_surface.slang#L119)、[透明度判定](../shaders/ray_coverage.slang#L78) | 斜视时的贴图层级以及屏幕外反射读到的细节 |
| 远景烘焙 | [外观指纹和材质采样](../crates/engine-assets/src/appearance.rs) | 参数或贴图变化后，能否及时拒绝不再匹配的烘焙值 |

光追可能打到镜头外、也不参与投影的招牌。[构建射线场景](../crates/engine-render-core/src/ray_scene/surfaces.rs#L176) 时会检查全部有效绑定。全场景均无需裁切与解释时，探针首段和反弹使用[专用命中程序](../shaders/gi_fixed_rt.slang)。出现一项需要通用求值的绑定就回到原路径。[离屏热更新回归](../apps/citadel-studio/src/capture/tests/optics/filtering.rs#L213) 依次改成等价解释程序、完全裁空、恢复普通表面，验证探针会跟着变化。专用路径仍要读取贴图、染色和方向覆盖，不能靠屏幕里有没有扩展桶来猜测所有射线命中。

[虚幻的 Substrate 分类](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Substrate/SubstrateMaterialClassification.usf#L173-L208)提供另一层参考。可以先把清漆、透射、各向异性等附加项按实际需要组织成紧凑数据，简单像素只读基础字段。等多层材质真正成为成本时，再扩展到多层散射分量和专用光照分类。把每张贴图做成可查询的 ECS 实体不会自动改善这些像素成本，资产池与实例引用仍然合适。

## 四、贴图，如何从正确的地址得到稳定的覆盖

### 1　让烘焙、反馈和注册共用同一套地址

[分块](../crates/engine-assets/src/bcn.rs#L660)把大于 128 像素的非调色板贴图按 128 像素内区和四像素边界拆页。[CPU 页键](../crates/engine-render-core/src/virtual_texture.rs#L55)和[GPU 反馈](../shaders/virtual_texture.slang#L64)都使用[共享布局](../crates/engine-render-core/src/layout.rs#L75)。X、Y 各 7 位，mip 为 4 位，纹理槽为 11 位，编码整体加一以保留空键 0。每轴可到 128 块即 16,384 像素。越界输入不能截掉高位后继续使用。烘焙和[运行时注册](../crates/engine-render-core/src/virtual_texture.rs#L556)都检查尺寸，最终能否分配还取决于页表、槽数与设备预算。

旧实现用五位保存页坐标，4096 像素的最后一列 31 能往返，而 4097 像素的最后一列 32 会落到 0，8192 像素的末列 63 会落到 31。[边界回归](../crates/engine-render-core/src/virtual_texture/tests.rs#L220)覆盖横向和纵向的末页，以及零键、最大合法槽号和非法输入。地址别名会把需求送到另一块图案。第一节的灯笼有独立的几何证据，两者要分开判断。

只验证坐标仍可能读错图。帧 A 使用槽 5 采墙砖，帧 B 卸载墙砖，把槽 5 用作广告牌。A 的反馈稍后才被 CPU 取走，必须知道它产生时哪些注册已经存在。引擎在帧槽旁保存注册序号，拒绝指向更新注册的旧请求。文件批次还带有自己的代次和票据，[接收时](../crates/engine-render-core/src/virtual_texture/reads.rs#L126) 再检查一次。这样即使新旧纹理尺寸和坐标都相同，旧内容也无法发布。

### 2　奇数尺寸的末行和末列也有面积

旧实现用固定的 `2x` 和 `2x+1` 取样。从 3 列缩到 1 列时，第 3 列完全没有机会入选。现在仍按标准尺寸向下取整，改为对每个目标像素在上一层覆盖的连续区间积分。横向区间为 `[xW/w, (x+1)W/w)`，每列乘与它相交的长度，纵向同理。比如从 5 列变 2 列，中心列各贡献一半。sRGB 在线性空间求均值，法线先平均再归一化。

将最后一列设成白色，前两列设成黑色。这里按线性数据处理，三列等权。

```rust
use engine_assets::generate_rgba8_mip_chain;

let line = [0u8, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, 255];
let chain = generate_rgba8_mip_chain(&line, 3, 1, false, false, true);
let red = chain.last().unwrap().2[0];
assert_eq!(red, 85);
```

把白点换到另外两列也应得到 85。[逐位置回归](../crates/engine-assets/src/bcn.rs#L1000)还覆盖竖条、方图、长宽都为奇数的图、偶数对照和 sRGB 转换。贴图身份包含用途和过滤版本，避免同一组源字节生成的普通颜色、遮罩或法线缓存互相顶替。

### 3　根据纹理用途改变过滤

截断透明度有个反直觉的性质。一半白一半黑滤成一个 0.5 的像素后，与 0.5 比较只能得到全开或全关。即使均值没有变化，叶片的投影面积和阴影也可能变厚或消失。[虚幻的覆盖统计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L450)和[按阈值缩放 mip](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L943-L989)提供了可选的保覆盖思路。 本项目的[遮罩读取](../shaders/virtual_texture.slang#L294) 与颜色一样从足迹推导 mip。主视图和 VSM 使用各自投影的梯度，硬件光追使用射线锥。足迹可以不同，阈值的含义和校正方法一致。

先把能还原的裁切条件折成源图的有效阈值。[烘焙器](../crates/engine-assets/src/bcn/coverage.rs) 按阈值族统计各层解码后的直方图。即使 BC7 只让平坦区域移动一个码值，也可能让整片区域跨过阈值。[运行时校正](../shaders/virtual_texture.slang#L110) 使用真正采到的层级，给阈值附近的重复值一个稳定的 UV 排序。祖先回退和新页渐入时也要按各自的层级处理。不能可靠还原为单一阈值的程序保留通用求值，不强行改写。

[设备测试](../apps/citadel-studio/src/capture/tests/optics/filtering.rs#L7) 把理想覆盖四分之一的图案缩到难以分辨，按深度统计实际留下的像素。64 × 64 直接绑定和 512 × 512 分页路径都得到约 25.14%，同一视角再渲染一帧没有像素翻转。这是在测试板上的面积检查，不能由此保证任意枝叶或阴影都保持完全相同的轮廓。

法线方向分散时，平均向量会缩短。归一化可以还原方向，却抹掉了分散程度。[现有高光抗锯齿](../shaders/material_resolve.slang#L391)已经合并几何法线变化、烘焙坡度与部分体素信息。参照[法线长度合成粗糙度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/TextureCompressor/Private/TextureCompressorModule.cpp#L3250-L3302)的思路，[材质求值](../shaders/material_eval.slang#L264) 把归一化前损失的方向集中度逐层累计，按实际层级取值。在非体素路径将额外方差加到粗糙度平方后再开方，体素保留原有方向分布。它能避免把远处的起伏当成光滑镜面。每层只存一份统计，同一纹理中光滑金属和粗糙水泥各占一半时仍需留意局部高光宽度。

### 4　细纹理页怎样从文件到达 GPU

目前[带梯度的采样](../shaders/virtual_texture.slang#L195)根据像素足迹和各向异性估算 mip，向邻层过渡，按时空位置稀疏发反馈。[页表构建](../crates/engine-render-core/src/virtual_texture.rs#L904)令缺页直接指到已驻留祖先，页变细时还有渐变。物理池按格式区分，[烘焙和运行时来源](../crates/engine-render-core/src/virtual_texture.rs#L286)允许文件贴图与程序生产者并存。

从文件到屏幕还有四处需要分清的职责。

1. **磁盘到 CPU。** VTEX v5 [注册](../crates/engine-assets/src/bcn/archive.rs#L180) 读取目录与根块。需求到达后，[TextureTile](../crates/engine-render-core/src/virtual_texture/reads.rs#L230) 合并同一注册下彼此连续的文件范围，独立验块、解包。读失败可重试，损坏块保持祖先回退。[上传](../crates/engine-render-core/src/virtual_texture/upload.rs#L139) 等待预算和安全的物理槽，写好后才更新映射。直接图、运行时生产者和无法保存缓存时的内存来源仍各自保留。虚幻可从[构建分块信息](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Developer/RenderCooker/Private/VT/VirtualTextureDataBuilder.cpp#L408-L447)、[请求块数据与转码](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Engine/Private/VT/VirtualTextureChunkManager.cpp#L139-L205)追到[生产物理页](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTextureSystem.cpp#L2164)。
2. **选择装入哪些页。** 本项目三种物理池各算压力，[选择全局偏置](../crates/engine-render-core/src/virtual_texture/upload.rs#L85)取最大值，[视图上传](../crates/engine-render-core/src/gpu_scene/systems.rs#L685)后整帧材质共用。一个紧张的池可能让其他池里的纹理也变糊。虚幻有[物理空间级驻留统计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTexturePhysicalSpace.cpp#L243)与[请求汇总](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VT/VirtualTextureSystem.cpp#L2671)。分池偏置和关联纹理的优先级仍可继续改进，不能假定独立文件读取已消除物理池压力。
3. **谁有资格发反馈。** [次级表面](../shaders/ray_surface.slang#L103)会用光束宽度估算足迹，但主动关闭贴图页反馈。这样避免大量离屏请求，也意味着只出现在镜中的店面不会因为这次命中主动变清晰。一种后续选择是只让有持续屏幕贡献、粗糙度足够低的反射命中额外提交低优先级需求。按页合并并限额，漫反射远场继续读较粗层。镜头转动时观察主视图是否被挤出。
4. **虚拟地址和采样。** [反馈选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L73)、[各向异性层级选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L176-L186)和[间接寻址与页表读取](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VirtualTextureCommon.ush#L360-L420)可作为比较入口。当前物理边界只有四像素，[梯度上限](../shaders/virtual_texture.slang#L157)会限制斜视长足迹。先验证倾斜路面上的清晰度和跨页接缝，再评估更宽边界、跨页多点读取或更大的瓦片。边界增加会消耗物理容量，应该配合命中率和带宽判断。

## 五、如何复测和解释收益

### 固定镜头和巡游需要分别看

```powershell
cargo build --release --locked -p citadel-studio
$studio = ".\target\release\citadel-studio.exe"
& $studio --scene afterlight --bake-dags
& $studio --scene afterlight --camera scenes/afterlight/cameras/market.json --npcs 0 --hour 20.65 --rays hardware --flicker-audit target/market-coverage
& $studio --scene afterlight --npcs 48 --hour 20.65 --rays hardware --benchmark 360 --gpu-overlap --gpu-profile target/geometry.csv --stream-report target/world.csv --validate-resources
& $studio --scene afterlight --npcs 48 --hour 20.65 --rays hardware --benchmark 600
& $studio --scene afterlight --npcs 48 --hour 20.65 --rays hardware --benchmark 360 --raster-audit
cargo test --release --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture ndag_ optics::filtering
```

固定镜头先看 `held_no_jitter` 和 `steady_jitter`，再用 `steady_motion` 检查运动。[审计](../apps/citadel-studio/src/capture/audit.rs#L122) 直接保存 `visibility_steady_jitter.csv`。按输出坐标把同一像素的三行放在一起。它们是峰值发生时的三帧，可能与目录里的相邻示例图处于不同时间。`geometry` 是几何类型，`view_depth_m` 是视深。更换分辨率后要重新框定灯具位置。

复测灯具时按相机文件的 29 个关键点依次拍摄，所有机位固定看向同一盏灯。让场景使用实际的灯罩网格和灯芯网格，关闭 NPC，避免有人挡在镜头前。

```powershell
$camera = 'scenes/afterlight/cameras/lamp-detail.json'
$track = Get-Content -LiteralPath $camera -Raw | ConvertFrom-Json
$positions = foreach ($key in $track.keys) {
    '--at'
    $key.t.ToString([Globalization.CultureInfo]::InvariantCulture)
}
& $studio --scene afterlight --camera $camera --npcs 0 --hour 20.65 --rays hardware --shots target/lamp-detail @positions
```

`shot_13.png` 和 `shot_15.png` 是 28 米的两张图，`shot_00.png` 和 `shot_28.png` 是 2 米的两张图。检查日志里对应的预热是否收敛。沿用 1280 × 720 输出，以画面中心为原点，28 米取中央 8 × 8，2 米取中央 132 × 132。按 `0.2126 R + 0.7152 G + 0.0722 B` 计算显示亮度，逐像素取两次亮度之差的绝对值，再对区域求平均。这是两次静帧的重复性检查，不能替代连续运动中的全部帧。

**三轮配对巡游。** 同一台 RTX 5070，Afterlight 默认路线，硬件光追，48 个 NPC。旧版用对应提交的场景清单，新版保留模型并增加格栅配对。提前生成各自的缓存，不把场景构建计入 FPS。默认 1280 × 720，另加 `--width 1920 --height 1080`。运行每组时换输出文件名。带计时和验证的 360 帧去掉前 30 帧，每帧先合计同组 GPU 区间。另跑 600 帧关闭诊断测吞吐。下表为[三轮](measurements/afterlight-surface.csv)中对应统计量的中位数，起点 `ebf9a6f`，终点 `5339ca3`。

| 分辨率 | 几何均值，毫秒 | 几何 P95，毫秒 | 材质均值，毫秒 | 无诊断 FPS |
| --- | ---: | ---: | ---: | ---: |
| 720p | 3.20 → 3.04 | 8.07 → 8.05 | 0.546 → 0.379 | 85.1 → 84.3 |
| 1080p | 3.80 → 3.54 | 9.60 → 9.11 | 1.159 → 0.820 | 53.9 → 53.6 |

几何包含剔除、遍历、两轮光栅和 Hi-Z。材质包含 `Material` 开头的区间。计时含屏障，图形队列和其他队列可能重叠。见[统计口径](measurements/README.md)。**材质和几何的平均耗时下降，整帧吞吐没有提升。** 1080p 的几何长帧有所缩短，720p 的几何 P95 基本持平。新版本还要处理新的父级选择、覆盖过滤和硬件命中求值。巡游中探针和直接光滤波的平均耗时有增加。两组帧率样本有重叠，不能用单个阶段的提速推断整帧收益。

**稳定性复核。** 空间遍历、光栅统计和采样相位的测试保留逐像素覆盖与深度逐位相等的判断。曾在整组运行中发现计算光栅的少量深度差异，幅度为一个浮点最低位，覆盖相同。调整[深度累加和编译精度](modules/render-geometry.md)后，两次开启 Vulkan 同步验证的整组复跑均通过。改变运算顺序能重现部分差值，尚不能据此断定唯一成因。

**体量与到达时间。** 同一场景 374 份活跃 NDAG 的文件总量从 290.8 MB 降到 163.5 MB。1080p 巡游的 `GeometryPage` 读取由 234.1 MB 降到 128.4 MB。前者含根页和目录，后者是执行时向文件系统请求的范围，运行时还可能有聚合几何。它们都不等于 GPU 驻留量。无损解包增加 CPU 工作。未在大于系统文件缓存的冷库上证明首次可见时间缩短。

18 份分块贴图的根和目录启动读取合计约 272 KB，完整瓦片还原为可上传的块压缩数据后约 42.5 MB。1080p 巡游仍从 `TextureTile` 请求了约 38.2 MB。按需读取减少了启动读量和长期保留的完整源副本，走遍场景仍会访问大部分块。运行时请求合并、过期和重试见[IO 通道](infrastructure.md)。本段用十进制字节单位。

要隔离几何代价可单独对照 `--dag-hiz none` 和 `--sw-triangle-px 0 --sw-brick-px 0`。前者只关 NDAG 遮挡，后者强制硬件光栅。`--raster-audit` 会额外计数，不能用它与普通着色器直接比较耗时。

### 改动由谁负责

[资产层](modules/engine-assets.md)定义烘焙版本、页键上限、覆盖与外观语义。[渲染核心](modules/engine-render-core.md)管理请求、安装、版本与退休。[几何系统](modules/render-geometry.md)决定可绘制的切面和光栅任务。[材质系统](modules/render-material.md)声明每条路径需要的属性与纹理足迹。World 只提供位置、表示和资产身份。不要用区块驻留级别硬编码阴影精度、贴图 mip 或材质质量。

P3 保留为独立议题。光栅几何细化后如何切换光追加速结构，涉及几何代次、异步构建和在途帧回收。分层材质和更稀疏的页表也需各自的工作负载来证明必要性。上述结果只覆盖 P0 至 P2。
