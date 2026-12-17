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

[材质程序编译](../../crates/engine-assets/src/material_graph.rs#L304)校验节点、折叠常量并生成程序，同时保留可见性求值需要的入口。阴影射线只需知道叶片孔洞是否挡住光，完整摄像机着色还要算颜色和法线。两处若引用了不同的裁切规则，叶片与影子就对不上。

[纹理派生](../../crates/engine-assets/src/bcn.rs#L685)按用途区分颜色、法线和查找表，结合平台能力选择格式。需要虚拟纹理时逐层生成带边界的瓦片，直到粗层可由单个根瓦片覆盖。边界给跨瓦片过滤留出邻域，根层让细节未到时仍有可采的值。实际图集驻留与反馈由[渲染侧虚拟纹理](../../crates/engine-render-core/src/virtual_texture.rs)维护。

## 几何简化的边界条件

[构建几何层级](../../crates/engine-assets/src/dag_bvh.rs#L2053)先为原网格生成细簇，随后把相邻簇分组，为同一组内容寻找更便宜的父级。父级需要覆盖子级原来代表的几何，否则切换精度会留下孔洞。

* **保留接缝。** [简化用顶点](../../crates/engine-assets/src/dag_bvh/qem.rs#L87)为减面另建对应关系。位置相同的顶点可能在 UV、硬法线或编码属性上不同。原始细层和简化候选不能无条件共用焊接结果。
* **限制折边。** 二次误差衡量折叠后偏离原平面的程度。沿平面删掉一整块薄片也可能误差很小，因此还要保护开口、非流形边、组间边界和面朝向。[平面端点约束](../../crates/engine-assets/src/dag_bvh/qem.rs#L338)能阻止倒角的倾斜法线扩散到整块面板。见[门板高光示例](../lighting/surface.md#门板没动高光为什么会换形状)。
* **比较两个方向。** [表面距离上界](../../crates/engine-assets/src/dag_bvh/surface.rs#L139)从原面找简化面，也从简化面找原面。只做前一个方向，新增的封口面可能逃过检查。细分验证预算不足时使用保守的累计误差。
* **考虑光照。** [材质敏感度](../../crates/engine-assets/src/appearance.rs#L121)让光滑、带涂层等表面更谨慎地减面。[候选比较](../../crates/engine-assets/src/dag_bvh/quality.rs#L120)同时考虑颜色、面积、方向分布与投影轮廓。即使位置误差相近，抹掉一条发光带的代价也可能大得多。

## 三角形与体素的切换误差

树冠由许多薄片构成。只保留几片大三角形往往会把细孔封死。允许体素替代时，烘焙器会拿两种候选覆盖同一组原始内容。

1. [三角形转体素](../../crates/engine-assets/src/dag_bvh.rs#L1534)把细节映到候选格。后续[合并子体素](../../crates/engine-assets/src/dag_bvh.rs#L1605)仍可参考原始微几何。每格要表达覆盖和法线分布，不能用一根平均法线取代所有叶片朝向。
2. [投影比较](../../crates/engine-assets/src/dag_bvh/projection.rs#L93)检查相同面积是否移到了别处、有无孔洞。[选择父级](../../crates/engine-assets/src/dag_bvh.rs#L2284)把投影变化、材质损失、格尺寸和已有误差组合到可比较的尺度。三角形可继续有效减面时有机会保留，接近根层还有收束条件。
3. [烘焙标签](../../crates/engine-assets/src/appearance.rs#L107)区分哪些属性可以复用。运行时若绑定已经变化，或实例染色需要重新求材质，[表面解析](render-material.md)重新计算。法线分布还会影响高光展宽。检查切换时，先对齐剪影，再比较基色、覆盖、法线和粗糙度。
4. 若只有风吹时错位，再看[树干与冠层的绑定范围](../../crates/engine-assets/src/foliage.rs#L37)及[两帧风姿态](../../crates/engine-assets/src/foliage.rs#L255)。同一棵树的不同部位需要相容的变形基准。

## 哪些数据先读，哪些晚读

[分页打包](../../crates/engine-assets/src/dag_paging.rs#L511)把常驻根、流送页、父子依赖和安装修补信息写入派生表示。[加载入口](../../crates/engine-assets/src/dag_paging.rs#L1246)命中磁盘缓存时先读元数据与根页。未命中时重新构建，落盘或回读不成功还可以保留内存形式。[范围读取](../../crates/engine-jobs/src/io/worker.rs)和[单页解码](../../crates/engine-assets/src/dag_paging.rs#L985)只完成取数，渲染侧还要确认代次、父级和槽位才能发布。

| 文件 | 保存什么 | 修改后核对什么 |
| --- | --- | --- |
| `.clod` 与 glTF | 源模型与导入信息 | 资源键、子件、材质用途与包围体 |
| `.ndag`、`.vtex` | 分页几何与纹理派生内容 | 内容指纹、简化策略、格式与读写完整性 |
| `.wcell`、`static.rpack` | 世界分区行、静态放置及聚合等场景数据 | 场景组织或已打包的聚合几何有变时要重新导出 |

[NDAG 指纹](../../crates/engine-assets/src/dag_paging.rs#L939)与[聚合模板缓存](../../crates/engine-render-core/src/static_scene/aggregate/cache.rs)都会考虑简化规则的修订。文件布局未变也可能需要新的派生内容。已发布的场景包不会因为本地重新烘焙单个网格而自动更新。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[render-material](render-material.md)、[scene-afterlight](scene-afterlight.md) |

## 验证

先读[变更日志测试](../../crates/engine-assets/src/registry.rs#L208)，再看[填孔反例](../../crates/engine-assets/src/dag_bvh/surface.rs#L188)和[分页完整性](../../crates/engine-assets/src/dag_paging.rs#L1280)。三项分别验证身份、几何与安装条件，能把加载失败和外观变化分开。

```powershell
cargo test --locked -p engine-assets
```
