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

[构建几何层级](../../crates/engine-assets/src/dag_bvh.rs#L2064)先为原网格生成细簇，随后把相邻簇分组，为同一组内容寻找更便宜的父级。父级需要覆盖子级原来代表的几何，否则切换精度会留下孔洞。

* **保留接缝。** [简化用顶点](../../crates/engine-assets/src/dag_bvh/qem.rs#L87)为减面另建对应关系。位置相同的顶点可能在 UV、硬法线或编码属性上不同。原始细层和简化候选不能无条件共用焊接结果。
* **限制折边。** 二次误差衡量折叠后偏离原平面的程度。沿平面删掉一整块薄片也可能误差很小，因此还要保护开口、非流形边、组间边界和面朝向。[平面端点约束](../../crates/engine-assets/src/dag_bvh/qem.rs#L338)能阻止倒角的倾斜法线扩散到整块面板。见[门板高光示例](../lighting/surface.md#门板没动高光为什么会换形状)。
* **比较两个方向。** [表面距离上界](../../crates/engine-assets/src/dag_bvh/surface.rs#L139)从原面找简化面，也从简化面找原面。只做前一个方向，新增的封口面可能逃过检查。细分验证预算不足时使用保守的累计误差。
* **考虑光照。** [材质敏感度](../../crates/engine-assets/src/appearance.rs#L121)让光滑、带涂层等表面更谨慎地减面。[候选比较](../../crates/engine-assets/src/dag_bvh/quality.rs#L219)同时考虑颜色、面积、方向分布与投影轮廓。即使位置误差相近，抹掉一条发光带的代价也可能大得多。

## 三角形与体素的切换误差

树冠由许多薄片构成。只保留几片大三角形往往会把细孔封死。允许体素替代时，烘焙器会拿两种候选覆盖同一组原始内容。

1. [三角形转体素](../../crates/engine-assets/src/dag_bvh.rs#L1548)把细节映到候选格。后续[合并子体素](../../crates/engine-assets/src/dag_bvh.rs#L1619)仍可参考原始微几何。每格要表达覆盖和法线分布，不能用一根平均法线取代所有叶片朝向。
2. [投影比较](../../crates/engine-assets/src/dag_bvh/projection.rs#L242)用三个轴向和四个斜向检查覆盖、边界位移和两面可见的发光。空隙被封住、发光条被挡住，即使顶点平均位移很小也会增加代价。[评估体素](../../crates/engine-assets/src/dag_bvh/quality.rs#L198)用投影比较三角形和格子的可见面积，避免把格子的六个面当成六份受光面积。
3. [选择父级](../../crates/engine-assets/src/dag_bvh/reduction.rs#L85)把格距或折边误差、子级累计误差和外观损失放在一起比较。体素覆盖或发光严重失真时，允许按面积比调整一次格距。仍不合格就拒绝。三角形无法有效减面也不会强制切到坏体素，可以保留原簇作为最终切面。下一轮用作生成候选的额外采样点不参与当前可见误差。
4. [烘焙标签](../../crates/engine-assets/src/appearance.rs#L107)区分哪些属性可以复用。运行时若绑定已经变化，或实例染色需要重新求材质，[表面解析](render-material.md)重新计算。法线分布还会影响高光展宽。检查切换时，先对齐剪影，再比较基色、覆盖、法线和粗糙度。
5. 若只有风吹时错位，再看[树干与冠层的绑定范围](../../crates/engine-assets/src/foliage.rs#L37)及[两帧风姿态](../../crates/engine-assets/src/foliage.rs#L255)。同一棵树的不同部位需要相容的变形基准。

## 哪些数据先读，哪些晚读

[分页打包](../../crates/engine-assets/src/dag_paging.rs#L517)把常驻根、流送页、父子依赖和安装修补信息写入派生表示。[加载入口](../../crates/engine-assets/src/dag_paging.rs#L1231)命中磁盘缓存时先读元数据与根页。未命中时重新构建，落盘或回读不成功还可以保留内存形式。[范围读取](../../crates/engine-jobs/src/io/worker.rs)和[单页解码](../../crates/engine-assets/src/dag_paging/codec.rs#L93)只完成取数，渲染侧还要确认代次、父级和槽位才能发布。

**NDAG v12** 的[编码器](../../crates/engine-assets/src/dag_paging/codec.rs#L60)保留页首修补块，将三角形局部索引中可恢复的填充字节剔除，再独立压缩页体。若更大、等长或填充有实际数据，则存原页。读取先验证磁盘范围和 CRC，再按目录声明的驻留大小解码，逆序恢复每个索引的第四字节。磁盘长度用于 IO 配额，解码后长度用于上传和物理槽。两者混用会低估显存或误读下一页。

**VTEX v5** 把头、分块目录和根块排在文件前面。[注册](../../crates/engine-assets/src/bcn/archive.rs#L180)只需读取这个前缀。细块各有长度和 CRC，压缩没有收益时原样存储。小贴图与调色板保留直接上传布局。离线 [bake_texture](../../crates/engine-assets/src/bcn.rs#L635) 会逐块校验并重建损坏的缓存。交互模式在没有可写缓存时允许退回内存数据。两种归档都通过[同目录临时文件](../../crates/engine-assets/src/cache.rs)发布，读者不会看到半份新文件。

| 文件 | 保存什么 | 修改后核对什么 |
| --- | --- | --- |
| `.clod` 与 glTF | 源模型与导入信息 | 资源键、子件、材质用途与包围体 |
| `.ndag`、`.vtex` | 分页几何与纹理派生内容 | 内容指纹、简化策略、格式与读写完整性 |
| `.wcell`、`static.rpack` | 世界分区行、静态放置及聚合等场景数据 | 场景组织或已打包的聚合几何有变时要重新导出 |

[NDAG 指纹](../../crates/engine-assets/src/dag_paging.rs#L950)与[聚合模板缓存](../../crates/engine-render-core/src/static_scene/aggregate/cache.rs)都会考虑简化规则的修订。文件布局未变也可能需要新的派生内容。已发布的场景包不会因为本地重新烘焙单个网格而自动更新。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[render-material](render-material.md)、[scene-afterlight](scene-afterlight.md) |

## 验证

先读[变更日志测试](../../crates/engine-assets/src/registry.rs#L208)，再看[填孔反例](../../crates/engine-assets/src/dag_bvh/surface.rs#L188)和[分页完整性](../../crates/engine-assets/src/dag_paging.rs#L1265)。三项分别验证身份、几何与安装条件，能把加载失败和外观变化分开。 [归档测试](../../crates/engine-assets/src/bcn/archive/tests.rs)在头、根和细块分别制造损坏。[几何页测试](../../crates/engine-assets/src/dag_paging/codec.rs#L153)核对奇数偏移、索引填充和相邻数据。使用 `--bake-dags` 生成 `mesh_costs.csv`，查看每个网格的三角形父级、体素父级、拒绝次数和保留切面。重试可能多次被拒绝，拒绝次数与最终切面数应分开看。

```powershell
cargo test --locked -p engine-assets
```
