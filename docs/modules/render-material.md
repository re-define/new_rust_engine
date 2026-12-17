# render-material · 可见像素、材质分桶和运动

[模块索引](../modules.md) · [包清单](../../crates/render-material/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

几何阶段已经选出屏幕上最靠前的面。材质阶段要回答这个面是什么、表面朝向哪里、上一帧在哪里，最后让光照系统能用同一组输入重新计算不同方向的光。

## 先拆开三种身份

* **资产和实例绑定**　[材质图编译](../../crates/engine-assets/src/material_graph.rs#L354)校验表达式、折叠常量，生成可共享程序。[程序池](../../crates/engine-render-core/src/gpu_scene/programs.rs)保存相同指令，[表面池](../../crates/engine-render-core/src/gpu_scene/surfaces.rs#L29)把表面绑定到可使用的材质槽，并维护按用途引用的纹理。更换一个实例的表面时，先让共享资源的引用关系正确变化。
* **着色模型与执行桶**　PBR、卡通、植被、水、发光、地形决定表面怎样响应光。PBR 有常用和扩展两个入口，六种模型分成七个执行桶。两条 PBR 路径写出相同的模型编号，光照和运动重投影都无须识别新的表面类型。
* **像素的表面身份**　当前可见记录指向真实命中的几何。解析后保留材质槽和运动标签。表面键的高位按材质特征保存切线方向或细节组的发光权重。共享同一个材质槽的两堵墙仍可能有不同的历史。

## 为什么先计数再着色

在[系统注册](../../crates/render-material/src/lib.rs#L104)中，各着色类别共享一份按视图大小分配的像素列表。先确定每类占多大，再把稀疏像素组织为连续工作。

1. `MaterialClear` 清元数据和虚拟纹理反馈，避免读到上一帧的计数或需求。
2. [Count](../../shaders/material_bin_count.slang#L121)从最终可见性定位模型，统计各桶并写着色掩码。背景没有可恢复的前景材质，需要清掉无效表面与运动。
3. [Reserve](../../shaders/material_bin_reserve.slang#L14)按前缀和分配区间，并写间接派发参数。若满屏都是一种墙面，单桶也必须能容纳整个输入视图。大分辨率下把线程组拆到多行，避免触及单轴派发上限。
4. [Scatter](../../shaders/material_bin_scatter.slang#L23)把像素坐标写到对应区间。[Shade](../../shaders/material_resolve.slang#L124)按行宽恢复线性索引，只处理本桶的有效项，写基色和模型、法线和粗糙度、表面信息、运动及纹理反馈。

若只有高分辨率下屏幕下半部的墙突然发白，先比较可见像素、桶内计数和实际写出的像素。找不到着色任务的像素即使换了降噪器也无法恢复。

### 什么工作可以从像素循环里移走

想把砖墙颜色乘以“参数 × 常量”。这两个因子在同一次绑定内对所有像素都一样。[程序分析](../../crates/engine-assets/src/material_graph.rs#L129)检查输出和依赖，只有确认整个程序等价于底色乘统一因子时，[绑定阶段](../../crates/engine-render-core/src/gpu_scene/surfaces.rs#L223)才将因子写回参数并省掉程序地址。采样砖墙底色仍在像素上完成。热编辑改变了拓扑时，重新识别并按需取得或释放共享程序。

[分类](../../shaders/material_bin_count.slang#L65)把有解释程序、裁切、调色板或方向覆盖的 PBR 像素送到[扩展入口](../../shaders/material_resolve.slang#L410)。其他 PBR 走[常用入口](../../shaders/material_resolve.slang#L405)，编译时剔除不需要的程序解释和扩展数据处理。四位分类字段同时保留投影标志和天空哨兵。以后再增加执行桶，先检查这份编码的可用空间。

硬件光追还会命中离屏物体，不能只看屏幕分桶。[写入 TLAS 实例](../../crates/engine-render-core/src/ray_scene/surfaces.rs#L176)时汇总每一份有效绑定，连不投影的表面也参与。全部实例都不裁切、无需解释时，屏幕探针的首段和反弹可用[专用查询](../../shaders/gi_fixed_rt.slang)。任意实例需要裁切或解释就回到通用路径。两条路径都读取真实命中、纹理、形变和方向覆盖，采样与间接光预算保持一致。

## 同一像素如何拿到两帧位置

| 可见记录 | 当前表面 | 历史对应点 |
| --- | --- | --- |
| 普通三角形、分页簇 | 用[透视重心](../../shaders/material_resolve.slang#L27)恢复属性与导数 | 用同一组重心权重找上次显示的局部点。蒙皮还需[前后骨骼姿态](../../shaders/material_resolve.slang#L63) |
| 组合件 | 解析部件、父级及局部变换 | 使用前一组部件变换，标签使用部件在实例内的相对序号 |
| 体素砖 | 用单元位置、法线分布、UV 与兼容的烘焙属性 | 把实际命中点映回局部，再应用前一帧的对应变换 |

[运动输出](../../shaders/material_resolve.slang#L108)携带无抖动 UV 位移、预计前帧深度和表面标签。若物体刚出现、镜头重置或前帧投影不合法，标签仍在，但深度为零。后续系统据此拒绝旧值。调试抬手拖尾时可固定相机和角色根，只让骨骼活动，然后冻结姿态、只移动相机。详见[表面与材质](../lighting/surface.md)。

## 贴图和几何为什么能分别跳变

[输入与输出的梯度比例](../../crates/render-material/src/lib.rs#L286)用于主视图的材质采样。放大显示时，[纹理梯度](../../shaders/material_resolve.slang#L373)会改动 UV 和世界位置的采样范围，影响常规纹理和虚拟纹理选层。细页仍未到达时，只能读已驻留的祖先页。二次射线由距离和锥宽估计覆盖范围。两次材质采样可能不同，即使几何完全一致。

植被从三角形转入体素时还要看[烘焙匹配](../../shaders/material_resolve.slang#L354)、调色板、实例染色与法线分布。若轮廓稳定而亮度变化，逐一核对基色、法线、粗糙度、覆盖和投影。若轮廓也断裂，继续看[几何可见性](render-geometry.md)与[页面驻留](../streaming.md)。

**细杆叠在发光罩上时**，几何和贴图可能都完全没换。抖动让像素交替落在杆和发光面上。[联合覆盖过滤](../../shaders/surface.slang#L78)将像素或光束宽度变换到局部空间，与杆的间距比较。可分辨时使用原材质，逐渐不可分辨时，两种命中都向同一组按可见面积加权的发光和反射结果过渡。深度和运动仍取原命中。[延迟着色](../../shaders/bsdf.slang#L34)通过材质槽和表面键中的发光权重恢复线性光，离屏射线在[命中求值](../../shaders/ray_surface.slang#L122)时直接计算。

**遮罩与法线**也有自己的过滤规则。裁切可见性、阴影和硬件候选都调用[透明度求值](../../shaders/virtual_texture.slang#L416)，用各自的足迹读取驻留层。若一层像素都挤在阈值附近，材质空间内稳定的排序值会拆开平局。[法线方差](../../shaders/material_eval.slang#L263)按实际采到的层级展宽高光，再由解析阶段合并几何法线变化。单层平均方差不能表示同一张图里局部光滑与局部粗糙的所有差别。

增加新着色类别时要同步处理模型枚举、共享布局中的桶数、间接参数偏移、着色器编译入口和系统注册。仅增加材质表达式时优先检查[材质程序](../../shaders/material_ops.slang#L12)和裁切用的可见性求值。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[重定位后蒙皮运动](../../crates/engine-render-core/src/snapshot/tests.rs#L196)检查前帧投影，[整屏单材质](../../apps/citadel-studio/src/capture/tests/blocks.rs#L414)检查跨派发行。第二项为 Vulkan 测试。 [过滤与分派测试](../../apps/citadel-studio/src/capture/tests/optics/filtering.rs)比较普通图与虚拟贴图的可见面积、材质热编辑前后的像素及程序池计数，还会交替修改只出现在硬件光追里的发光板。`--raster-audit` 单独记录乘色像素、解释指令、程序纹理掩码与子组内程序数。掩码计数只说明请求了哪些通道，不能推导硬件缓存命中或实际访存量。

```powershell
cargo test --locked -p engine-render-core skin_motion_reprojects
cargo test --release --locked -p citadel-studio uhd_one_material -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio optics::filtering -- --ignored --test-threads=1 --nocapture
```
