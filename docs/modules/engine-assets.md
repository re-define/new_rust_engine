# engine-assets · 模型、材质与分页资源

[运行手册索引](../modules.md) · [包清单](../../crates/engine-assets/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

场景交给导入器文件路径、逻辑名称和资源注册表。导入后的网格、骨架、材质、纹理和碰撞代理由类型句柄引用，物理和渲染分别取得所需对象。

## 执行顺序

1. `load_gltf_scene` 读取几何、材质、纹理与节点实例。应用端组合实例变换与场景基变换。Highpass 货箱保留每个部件的网格和材质绑定。`load_image_texture` 区分颜色纹理和线性数据纹理。
2. `load_clod_v2` 解析已有簇归档。松树的木质和树冠使用同一套高度及半径范围生成骨骼权重，确保两部分共享风场。组合体可用 placements 多次引用同一 part。
3. `AssetRegistry::insert_named` 或 `insert_with_id` 发布类型化资源。`get` 返回共享引用。物理、提取和 GPU 系统用独立修订游标判断哪些绑定需要更新。
4. 几何层级与页表把常驻根数据和按需数据分开。`DiskIoService` 独占文件缓存，接收带优先级和页标识的读取请求，完成项由调用者轮询。纹理走独立的 BC 压缩及切片路径。

## 资源修订与按需绑定

`changes_since` 同时返回新的修订号和变更列表。记录包含资产 ID 和类型，最多保留 4,096 项。超出窗口时列表为 `None`，消费者必须重新核对全部相关项。渲染提取按网格和装配件的反向索引使相应静态块失效，物理按碰撞代理同步，表面池按材质键及纹理用途更新。

[材质变体](../../crates/engine-assets/src/material.rs)以 `MaterialKey` 合并基础材质、参数覆盖和七个纹理槽。`MaterialParameters` 的空字段保留原值，`TextureBinding` 区分继承、清除和显式绑定。场景只需给目标实体分配变体 ID。几何读盘完成还要校验 `PageTarget` 的代次，防止结果落入复用的 GPU 资产槽。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[render-material](render-material.md)、[scene-highpass](scene-highpass.md) |

[registry.rs](../../crates/engine-assets/src/registry.rs) · [types.rs](../../crates/engine-assets/src/types.rs) · [gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs) · [clod.rs](../../crates/engine-assets/src/clod.rs) · [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) · [dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs) · [bcn.rs](../../crates/engine-assets/src/bcn.rs) · [io_service.rs](../../crates/engine-assets/src/io_service.rs) · [assembly.rs](../../crates/engine-assets/src/assembly.rs) · [foliage.rs](../../crates/engine-assets/src/foliage.rs)

## 几何简化的边界条件

烘焙保留 LOD0 原始顶点。为生成父级，`simplification_vertices` 只在静态网格中寻找位置和 UV 相同、法线向量距离不超过 0.01 的重复顶点。使用代表索引构建邻接和折叠候选，避免法线量化带来的细微差异阻止连续表面减面。带关节或权重的网格跳过合并。

三角形分组优先选择与已入组簇共享边最多的邻居，同分按索引确定顺序。静态网格每组最多 16 簇，减少重复锁定的组间边界。带蒙皮信息的三角形和体素仍按最多 4 簇分组。

`simplify_group_qem` 先统计簇组内无向边的三角形使用次数。被两个三角形共享的普通内边可以作为折叠候选。只被一个三角形使用的开边和被三个以上三角形共享的非流形边，都锁住两端。顶点如果还出现在别的簇组，也需要锁定。这样可以保留因硬法线、材质或 UV 断开而产生的轮廓。

点到平面的二次误差无法度量共面内的轮廓损失。沿平面删除整条窄片时，误差仍可能接近零，单纯放大代价不能解决。保守锁边会降低某些资产的压缩率。若组内无法安全减面，需保留原切分或按网格允许的路径处理体素替代。

`compute_paged_dag_hash` 在文件结构版本以外混入简化策略版本。这样重建受策略影响的派生数据时无需更换原始 .clod 文件。更新策略后首次访问会重新烘焙，旧缓存留在本地但不会命中新键。用 `cargo test --locked -p engine-assets qem_keeps` 检查分裂面片和连续网格。

## 排查和验证

CPU 资源可读与 GPU 页面可用有不同的就绪时间。遇到缺件先检查句柄类型、资产键、导入路径和 revision，再检查上传完成以及对应页表。法线图使用线性采样。

单测覆盖导入和页格式。运行 `--scene highpass --bake-dags` 检查场景实际引用的资源，结合几何反馈和 SVT 反馈区分文件问题与显存驻留问题。

```powershell
cargo test --locked -p engine-assets
```
