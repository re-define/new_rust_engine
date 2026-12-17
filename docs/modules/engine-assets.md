# engine-assets · 模型、材质与分页资源

[运行手册索引](../modules.md) · [包清单](../../crates/engine-assets/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

场景交给导入器文件路径、逻辑名称和资源注册表。导入后的网格、骨架、材质、纹理和碰撞代理由类型句柄引用，物理和渲染分别取得所需对象。

## 执行顺序

1. `load_gltf_scene` 读取几何、材质、纹理与节点实例。应用端组合实例变换与场景基变换。Afterlight 列车保留每个部件的网格和材质绑定。`load_image_texture` 区分颜色纹理和线性数据纹理。
2. `load_clod_v2` 解析已有簇归档。松树的木质和树冠使用同一套高度及半径范围生成骨骼权重，确保两部分共享风场。组合体可用 placements 多次引用同一 part。
3. `AssetRegistry::insert_named` 或 `insert_with_id` 发布类型化资源。`get` 返回共享引用。物理、提取和 GPU 系统用独立修订游标判断哪些绑定需要更新。
4. 几何层级与页表把常驻根数据和按需数据分开。`engine-assets` 提供格式与解码。实际的区间读取由 [IoPool](engine-jobs.md#共用-io-工作池) 执行，几何消费者在 RT 处理代次和页安装。纹理有自己的 BC 压缩及切片路径。

## 资源修订与按需绑定

`changes_since` 同时返回新的修订号和变更列表。记录包含资产 ID 和类型，最多保留 4,096 项。超出窗口时列表为 `None`，消费者必须重新核对全部相关项。渲染提取按网格和装配件的反向索引使相应静态块失效，物理按碰撞代理同步，表面池按材质键及纹理用途更新。

[材质变体](../../crates/engine-assets/src/material.rs)以 `MaterialKey` 合并基础材质、参数覆盖和七个纹理槽。`MaterialParameters` 的空字段保留原值，`TextureBinding` 区分继承、清除和显式绑定。场景只需给目标实体分配变体 ID。几何读盘完成还要校验 `PageTarget` 的代次，防止结果落入复用的 GPU 资产槽。

## 从资源键到第一帧可见

| 观察点 | 已经具备 | 还需要检查 |
| --- | --- | --- |
| 有类型句柄 | 资源类型和逻辑 ID | [注册表](../../crates/engine-assets/src/registry.rs)的 `state` 和 `get`。`mark_loading` 只标记状态，调用者仍需安排加载 |
| `get` 返回 `Arc<T>` | 可安全共享的 CPU 数据 | 渲染几何策略、GPU 表项、根页和上传是否完成 |
| 根页可用 | 可显示粗级 | 更细页的依赖、在途请求以及安装预算 |
| 同一 ID 收到新数据 | 注册表修订改变 | 旧的 `Arc` 可能仍由前帧持有，派生缓存、碰撞代理和运动历史要分别更新 |

替换材质时先决定作用范围。复用原键插入新资源会让同一基础资源的使用者看到修订。只改变一个实例时优先替换其参数、纹理绑定或颜色覆盖。验证时创建两个引用同一基础材质的实例，只改变其中一个，再检查另一个的输出和旧帧仍在使用的表槽。

## 分清导出文件的用途

`.clod` 是源网格，`.ndag` 是[分页派生数据](../../crates/engine-assets/src/dag_paging.rs)，`.wcell` v2 记录共享、远景和详细行。`static.rpack` 独立保存紧凑放置与 HLOD 网格。简化策略变更需要使几何派生键失效。改动场景分组与表示构建时需要重新导出。部署仍需构建器使用的[原始资源](../../assets/README.md)。

[QEM](../../crates/engine-assets/src/dag_bvh/qem.rs)在端点变更后重新估价，锁住开口和非流形边界，检查共同邻居、翻面和相对初始面的累计转角。普通 UV 材质仅合并同位置、同 UV 和近似同法线的顶点。世界投影的 HLOD 模板可以忽略普通 UV 接缝，仍需保留硬法线与编码在 UV 里的顶点属性。[双向表面距离](../../crates/engine-assets/src/dag_bvh/surface.rs)仅对满足面数约束的静态 HLOD 候选计算。NDAG 仍沿用簇级误差。

若一个非退化三角形的三个有效顶点法线分量在 0.00001 内相等，简化器把这三个端点标为平面端点。平面端点和倒角端点合并时只允许保留平面端点。两个平面端点之间仅在法线差向量长度平方不超过 0.0001 时允许合并。若另一端已因边界或拓扑被锁定，两个方向都不可行就舍弃候选。重新估价时按最新代表顶点再判断一次。这样仍可削减同一平面上的内部细分，也能防止短倒角把倾斜法线扩散到大面积金属面。

NDAG 和 [HLOD 简化模板](../../crates/engine-render-core/src/static_scene/aggregate/cache.rs)共同把 `SIMPLIFICATION_REVISION` 计入缓存键。版本 7 会在下次加载或 `--bake-dags` 时重新生成对应的派生数据，NDAG v11 文件布局不变。已发布的 `static.rpack` 内含简化结果，需要重新导出。参见[门板倒角怎样改变高光](../lighting/surface.md#门板没动高光为什么会换形状)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[render-material](render-material.md)、[scene-afterlight](scene-afterlight.md) |

[registry.rs](../../crates/engine-assets/src/registry.rs) · [types.rs](../../crates/engine-assets/src/types.rs) · [gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs) · [clod.rs](../../crates/engine-assets/src/clod.rs) · [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) · [dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs) · [bcn.rs](../../crates/engine-assets/src/bcn.rs) · [io.rs](../../crates/engine-jobs/src/io.rs) · [assembly.rs](../../crates/engine-assets/src/assembly.rs) · [foliage.rs](../../crates/engine-assets/src/foliage.rs)

## 几何简化的边界条件

烘焙保留 LOD0 原始顶点。为生成父级，`simplification_vertices` 只在静态网格中寻找位置和 UV 相同、法线向量距离不超过 0.01 的重复顶点。使用代表索引构建邻接和折叠候选，避免法线量化带来的细微差异阻止连续表面减面。带关节或权重的网格跳过合并。

三角形分组优先选择与已入组簇共享边最多的邻居，同分按索引确定顺序。静态网格每组最多 16 簇，减少重复锁定的组间边界。带蒙皮信息的三角形和体素仍按最多 4 簇分组。

`simplify_group_qem` 先统计簇组内无向边的三角形使用次数。被两个三角形共享的普通内边可以作为折叠候选。只被一个三角形使用的开边和被三个以上三角形共享的非流形边，都锁住两端。顶点如果还出现在别的簇组，也需要锁定。这样可以保留因硬法线、材质或 UV 断开而产生的轮廓。

点到平面的二次误差无法度量共面内的轮廓损失。沿平面删除整条窄片时，误差仍可能接近零，单纯放大代价不能解决。保守锁边会降低某些资产的压缩率。若组内无法安全减面，需保留原切分或按网格允许的路径处理体素替代。

首次把三角形转成体素和继续合并粗层体素各自计算候选。选中体素后共用 `pack_voxels_into_clusters`，再统一写父簇的包围球、骨骼影响、误差和子组索引。若父簇可见但页数据不对，沿 [DAG 构建](../../crates/engine-assets/src/dag_bvh.rs)和[分页](../../crates/engine-assets/src/dag_paging.rs)检查同一簇的范围。两处使用同一个 `morton3d`，排序仍取决于各自输入的局部包围盒。

## 三角形与体素的切换误差

允许体素后备的网格在[簇组简化](../../crates/engine-assets/src/dag_bvh.rs)时，给可用的 QEM 和体素候选增加投影测试。[Projection](../../crates/engine-assets/src/dag_bvh/projection.rs) 在共同包围盒下沿三轴各画一张 32×32 的二值掩码。以异或像素数除以并集像素数衡量覆盖变化，按各行左右端点的平均偏移衡量轮廓位移。前者乘以候选体素边长，后者最多计一个体素，取两者平均得到局部空间误差。

QEM 将投影误差加入几何误差。体素按光学矩偏差把有效边长定在实际边长的 0.9–1.2 倍，再与投影误差按平方和开根号合成，并保留层级单调约束。两个候选都可用时优先选择误差较小者。末端收敛或开边锁定无法有效减面时，仍允许直接进入体素。体素继续合并时也比较覆盖和轮廓变化，剔除仅供射线采样的零覆盖记录。三轴采样不能完全表示所有观察方向。

体素样本用重心坐标插值网格顶点法线。标明色板编码的网格保留原 AO 和分类，普通 UV 的 AO 为 1。邻居密度不再改变材质颜色。NDAG v11 使用 24 字节体素记录。计算覆盖并集时一并融合线性反照率、粗糙度平方、发光、金属度和坡度。备用 UV 从真实命中中选取，替换材质时仍可实时求值。参考 [三角形和体素的表面求值](../lighting/surface.md) 和 [BakeSurface](../../crates/engine-assets/src/appearance.rs)。

`compute_paged_dag_hash` 在文件结构版本以外混入简化策略版本。这样重建受策略影响的派生数据时无需更换原始 .clod 文件。更新策略后首次访问会重新烘焙，旧缓存留在本地但不会命中新键。用 `cargo test --locked -p engine-assets qem_keeps` 检查分裂面片和连续网格。

## 排查和验证

CPU 资源可读与 GPU 页面可用有不同的就绪时间。遇到缺件先检查句柄类型、资产键、导入路径和 revision，再检查上传完成以及对应页表。法线图使用线性采样。

单测覆盖导入和页格式。运行 `--scene afterlight --bake-dags` 检查场景实际引用的资源，结合几何反馈和 SVT 反馈区分文件问题与显存驻留问题。

```powershell
cargo test --locked -p engine-assets
```
