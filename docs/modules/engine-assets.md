# engine-assets · 从源网格到可以流送的几何和材质

[模块索引](../modules.md) · [包清单](../../crates/engine-assets/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [制作资产](../../assets/README.md)

相机朝车站走近时，先看到建筑轮廓，随后能分清门框倒角和墙上贴图。要做到这一点，资产系统要把“这是什么资源”“粗细层怎样替换”和“最少读哪些数据就能画”分开。理解这三个问题，才能定位一棵树已经加载却只显示粗模，或者一块门板只在切换精度时闪亮的原因。

## 资产怎样进入世界

1. [glTF 导入](../../crates/engine-assets/src/gltf_loader.rs#L196)把文件中的几何、节点、材质和纹理转成可引用的数据。[CLOD 归档](../../crates/engine-assets/src/clod.rs#L80)是另一种输入。[装配资产](../../crates/engine-assets/src/assembly.rs#L38)把部件定义与放置分开，多个位置可以引用同一份部件。
2. [注册](../../crates/engine-assets/src/registry.rs#L122)用逻辑名取得类型化 ID。底层[发布](../../crates/engine-assets/src/registry.rs#L127)更新对应类型的共享对象与驻留状态，追加变更记录并递增修订。取到 `Arc` 的旧读者可以继续使用这一份对象，后来的读取可以看到新对象。
3. 实体只需带句柄和自己的变换。渲染提取据此准备几何、表面和包围体，物理系统可以独立读取碰撞资产。注册表中的 `Resident` 说明 CPU 资源可用，GPU 的细节页仍要另外申请。
4. 各消费者保存自己的修订游标。[changes_since](../../crates/engine-assets/src/registry.rs#L81)返回新游标和带类型的变化。空列表表示没有需要处理的新增记录。若返回 `None`，说明无法恢复完整差量，应重新核对所依赖的资产。重载后只剩投影没变化，就要检查投影消费者有没有处理这次修订。

## 材质、程序与纹理怎样配合

[MaterialKey](../../crates/engine-assets/src/material.rs#L8)由基础材质、可选参数和纹理集组成。解析先应用数值覆盖，再逐槽决定继承、清空还是重新绑定。一栋楼都要换墙砖，可更新共享资源。只改雨淋到的几块砖，则换这些实例的参数或纹理集。见[可编译示例](../rendering.md#共享材质和贴图)。

[材质程序编译](../../crates/engine-assets/src/material_graph.rs#L354)校验节点、折叠常量并生成程序，同时保留可见性求值需要的入口。阴影射线只需知道叶片孔洞是否挡住光，完整摄像机着色还要算颜色和法线。两处若引用了不同的裁切规则，叶片与影子就对不上。

[纹理派生](../../crates/engine-assets/src/bcn.rs#L624)的键包含源内容、用途、压缩格式、颜色空间和缓存版本。同一张图可以同时作为普通颜色和几种不同裁切阈值的遮罩。只有解读规则相同的结果才可以共享。

* [生成 mip](../../crates/engine-assets/src/bcn/mip.rs#L8)时，每个目标像素覆盖上层的一个连续区间。宽度从 3 缩到 1 时，三列各占三分之一。sRGB 先转线性。法线先保留向量长度再归一化，较短的平均向量表示被滤走的细小起伏较多。每层记录一份平均方差，供着色阶段展宽高光。
* [确定遮罩阈值](../../crates/engine-assets/src/bcn/mip.rs#L179)时，把底色透明度和可静态求值的单调裁切程序一起算进去。再用[压缩后的透明度分布](../../crates/engine-assets/src/bcn/coverage.rs#L78)求每层的校正值。只统计有效内区，重复边框会扭曲面积。依赖 UV 或非单调的规则保留原程序求值。
* [分块](../../crates/engine-assets/src/bcn.rs#L99)为每块内区附加周期边界，最粗一层装入单块。两轴上限都为 16,384 像素。超界直接返回错误，运行时生产者也使用同一套尺寸推导。实际页表与反馈见[渲染核心](engine-render-core.md)。

### 两张网格怎样共同表示一盏灯

[联合覆盖烘焙](../../crates/engine-assets/src/coverage.rs#L119)接收同一局部坐标系下的刚性细杆、恒亮背板和细节间距。沿立方体各面中心、棱中点和角点分别投影两层，逐采样点保留最前深度。用可见背板的面积除以两层投影并集，得到该方向的开口比例。重叠的杆、圆柱背面不会被反复计入。

两份材质变体共享这份方向数据，未配对的原材质维持原样。近景仍画真实表面，远景把遮挡和发光一起过滤。这个近似要求两层相对位置固定，不能直接套在蒙皮、会独立摆动的枝叶或任意程序发光材质上。

## 几何简化的边界条件

[构建几何层级](../../crates/engine-assets/src/dag_bvh.rs)先把原始三角形分簇，再把相邻簇分组。一组一起尝试减面，减面后的三角形允许重新分簇。两侧合用的边如果只被一侧移动，另一侧仍画原来的边，裂缝就会跟着精度选择出现。

1. [分簇与分组](../../crates/engine-assets/src/dag_bvh/partition.rs)从共享边找邻居。加入面时优先复用边和顶点，空间顺序用来选种子和连接散落的叶片。分组用共享边权重判断交换两侧的簇能否少切断一些边。一个组可以整体落入常驻页。
2. [简化用顶点](../../crates/engine-assets/src/dag_bvh/qem.rs)只合并几何位置相同、法线相容、需要保留的 UV 一致的静态顶点。最细层沿用原索引和绕序。开口、非流形边、组间边界和属性接缝得到保护。边折叠还要检查邻域拓扑、面翻转、退化和面积变化。
3. [属性拟合](../../crates/engine-assets/src/dag_bvh/qem/fit.rs)同时求位置、法线和 UV。先试满足局部体积约束的位置，再试自由解、边上解、中点和端点。承载离散属性的 UV 不能任意插值。只有两端关节与权重相同才允许移动蒙皮顶点。新顶点只追加到本次烘焙的工作数组，随后按簇复制到实际页面，原网格仍可用于普通绘制和光追。
4. **静态 HLOD 有独立用途。** 聚合模板复用原顶点，采用端点折叠和位移限制，再检查[双向表面距离](../../crates/engine-assets/src/dag_bvh/surface.rs)、[材质响应](../../crates/engine-assets/src/dag_bvh/quality.rs)与[多方向覆盖](../../crates/engine-assets/src/dag_bvh/projection.rs)。这些检查只决定整个静态代理能否替代原件，不参与网格内部的 CLOD 切换。

## 三角形与体素的切换误差

一片树叶的形状可以用少数三角形表达。一丛叶片有许多独立的边，删除一半的面很容易留下孔洞。打开体素候选的网格，可以把一部分簇组改用稀疏体素表示，其他组继续用三角形。

1. [三角形与子体素的体素化](../../crates/engine-assets/src/dag_bvh.rs)都向原始三角形发射局部射线，检查透明裁切并统计覆盖、法线分布与表面样本。丢弃的样本可以为更粗一层提供候选位置，不直接显示。
2. [父级选择](../../crates/engine-assets/src/dag_bvh/reduction.rs)比较三角形简化的几何误差与体素格距。候选占用的砖太多可以增大格距再试，达到三角形误差时停止。两条路径都无法有效替代时，保留当前组作为根切面。
3. 组内父簇共享同一误差和 LOD 球。误差取本轮几何偏差和子级最大误差的较大值，相等时只上推一个可表示的浮点步长。纯平面没有按整棵树高度附加的惩罚。改颜色、粗糙度或自发光强度不会单独改变 CLOD 层级。
4. 体素仍需写入[着色样本和标签](../../crates/engine-assets/src/appearance.rs)。运行时若绑定已变化，或实例染色需要重新求材质，[表面解析](render-material.md)重新计算。若只有风吹时错位，还要核对[风动与骨骼绑定](../../crates/engine-assets/src/foliage.rs)。完整的烘焙、选择与验证流程见 [CLOD 与 Nanite 对照](../clod.md)。

## 哪些数据先读，哪些晚读

[分页打包](../../crates/engine-assets/src/dag_paging.rs#L554)把常驻根、流送页、父子依赖和安装修补信息写入派生表示。[加载入口](../../crates/engine-assets/src/dag_paging.rs#L1262)命中磁盘缓存时先读元数据与根页。未命中时重新构建，落盘或回读不成功还可以保留内存形式。[范围读取](../../crates/engine-jobs/src/io/worker.rs)和[单页解码](../../crates/engine-assets/src/dag_paging/codec.rs#L93)只完成取数，渲染侧还要确认代次、父级和槽位才能发布。

**NDAG v12** 的[编码器](../../crates/engine-assets/src/dag_paging/codec.rs#L60)保留页首修补块，将三角形局部索引中可恢复的填充字节剔除，再独立压缩页体。若更大、等长或填充有实际数据，则存原页。读取先验证磁盘范围和 CRC，再按目录声明的驻留大小解码，逆序恢复每个索引的第四字节。磁盘长度用于 IO 配额，解码后长度用于上传和物理槽。两者混用会低估显存或误读下一页。

**VTEX v5** 把头、分块目录和根块排在文件前面。[注册](../../crates/engine-assets/src/bcn/archive.rs#L180)只需读取这个前缀。细块各有长度和 CRC，压缩没有收益时原样存储。小贴图与调色板保留直接上传布局。离线 [bake_texture](../../crates/engine-assets/src/bcn.rs#L635) 会逐块校验并重建损坏的缓存。交互模式在没有可写缓存时允许退回内存数据。两种归档都通过[同目录临时文件](../../crates/engine-assets/src/cache.rs)发布，读者不会看到半份新文件。

| 文件 | 保存什么 | 修改后核对什么 |
| --- | --- | --- |
| `.clod` 与 glTF | 源模型与导入信息 | 资源键、子件、材质用途与包围体 |
| `.ndag`、`.vtex` | 分页几何与纹理派生内容 | 内容指纹、简化策略、格式与读写完整性 |
| `.wcell`、`static.rpack` | 世界分区行、静态放置及聚合等场景数据 | 场景组织或已打包的聚合几何有变时要重新导出 |

[NDAG 指纹](../../crates/engine-assets/src/dag_paging.rs#L980)与[聚合模板缓存](../../crates/engine-render-core/src/static_scene/aggregate/cache.rs)都会考虑简化规则的修订。纯三角形归档不再包含材质内容指纹，允许体素的网格仍需跟踪材质和纹理修订。文件布局未变也可能需要新的派生内容。已发布的场景包不会因为本地重新烘焙单个网格而自动更新。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[render-material](render-material.md)、[scene-afterlight](scene-afterlight.md) |

## 验证

先读[变更日志测试](../../crates/engine-assets/src/registry.rs#L208)，再看[填孔反例](../../crates/engine-assets/src/dag_bvh/surface.rs#L188)和[分页完整性](../../crates/engine-assets/src/dag_paging.rs#L1349)。三项分别验证身份、几何与安装条件，能把加载失败和外观变化分开。 [归档测试](../../crates/engine-assets/src/bcn/archive/tests.rs)在头、根和细块分别制造损坏。[几何页测试](../../crates/engine-assets/src/dag_paging/codec.rs#L153)核对奇数偏移、索引填充和相邻数据。使用 `--bake-dags` 生成 `mesh_costs.csv`，查看每个网格的三角形父级、体素父级、拒绝次数和保留切面。同一组放弃体素后仍能选中三角形，拒绝次数与最终切面数应分开看。

```powershell
cargo test --locked -p engine-assets
```
