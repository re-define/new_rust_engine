# scene-afterlight · 潮汐港

[模块目录](../modules.md) · [装配场景](../scenes.md) · [制作模型和贴图](../../assets/README.md) · [实测与复现](../afterlight.md)

Afterlight 是当前唯一内置场景。它给引擎提供资源、位置、灯具、角色意图与镜头。加载、调度、运动求解、骨架求值、资源驻留和光照着色仍由相应引擎模块执行。`cargo build` 只需要仓库里的导出结果。

## 从 Blender 到 GPU

```mermaid
flowchart LR
  B[Blender 脚本] --> M[共享 GLB 与 PBR 贴图]
  B --> D[装配清单与灯具]
  B --> S[骨架和动作采样]
  M --> L[引擎资源池]
  D --> P[递归展开根放置]
  L --> P
  P --> C[World 区块]
  P --> R[原始页与 HLOD 树]
  S --> A[Mover 与 UAF]
  A --> E[动态渲染列]
  C --> E
  R --> F[快照与覆盖率]
  E --> F
  F --> G[GPU Scene]
  G --> I[传统网格]
  G --> N[NDAG 三角簇和体素]
  G --> T[光照与阴影]
```

1. [Studio](../../apps/citadel-studio/src/packages.rs) 将 `afterlight` 对应到 [register](../../scenes/afterlight/src/lib.rs)。[scene.json](../../scenes/afterlight/scene.json) 保存人数、镜头和流送参数。[district.json](../../assets/afterlight/district.json) 描述城市内容。两者分别管理运行方式和资源放置。
2. [library.rs](../../scenes/afterlight/src/library.rs) 把 GLB 导入临时注册表，校验库、模型名和骨架父子序，再按名称向共享池写入材质、纹理、骨架、网格。一个 Blender 对象可以有多个材质槽。每个导入图元成为一个 `Part`，引用共享资源。材质属性包括发光、植被、水面、底色、法线和 ORM。
3. `Pose::place` 将 Blender 米制 Z 向上的 `(x,y,z)` 映射到引擎的 `(x,z,-y)`。水平偏航用度，世界平移使用双精度，缩放需正且有限。父级水平非等比缩放后再偏航会引入剪切，加载器拒绝这种布置。`expand` 依次实例化子组、部件和灯。嵌套深度上限为 12。
4. `Cells::at` 根据位置和 48 m 边长建立空间目录。标成 `horizon` 的部件进入共享层，其他部件放入细节层。约 96 m 一条街坊边长。24×24 个街坊，加边界道路，横跨约 2.4 km。场景还包含列车、天空主灯和可选机器人。这些常驻对象由构建器单独创建。
5. [静态场景](../../crates/engine-render-core/src/static_scene.rs) 提取合格的纯渲染行，维护源页和各级聚合页。不同表示通过源页集合对应。昂贵几何由 NDAG 选择簇，显式 indexed、小于 256 个三角形的图元，以及不带角色骨架且不超过 8,192 个三角形的发光图元走普通网格。贴图精度由 VT 反馈控制。普通网格和簇都可以参加覆盖率过渡。
6. 导出区块包时，`static.rpack` 存放渲染目录与页，`.wcell` 存放分区数据。载入时构建器跳过根城市的重复展开，但仍注册共享 GLB 和材质、创建交通与角色并安装系统。烘焙包需要配套的 `assets/afterlight`。

## 模型制作

| 查看内容 | 实现 | 制作方式 |
| --- | --- | --- |
| 沥青、湿路、人行道、导向灯、出租车 | [streets](../../scenes/afterlight/blender/streets.py)、[motors](../../scenes/afterlight/blender/motors.py) | 分离表面材质和小构件，路侧反光随视角变化 |
| 招牌、店面与街坊 | [frontage](../../scenes/afterlight/blender/frontage.py)、[signage](../../scenes/afterlight/blender/signage.py)、[district](../../scenes/afterlight/blender/district.py) | 沿街拼装。文字轮廓挤出，灯具随装配变换 |
| 餐厅与陈设 | [izakaya](../../scenes/afterlight/blender/izakaya.py)、[countertop](../../scenes/afterlight/blender/countertop.py) | 灯笼、座椅、酒瓶、碗筷、吧台、招财猫都能从多角度检查 |
| 植被、花园与温室 | [garden](../../scenes/afterlight/blender/garden.py)、[conservatory](../../scenes/afterlight/blender/conservatory.py)、[lagoon](../../scenes/afterlight/blender/lagoon.py) | 叶片与藤蔓有几何轮廓。部分风动树种在导入时共享整株包围盒，静态温室走各自的簇精度策略 |
| 轨道、观测站、龙形天线与锦鲤 | [transit](../../scenes/afterlight/blender/transit.py)、[astrolabe](../../scenes/afterlight/blender/astrolabe.py)、[longmen](../../scenes/afterlight/blender/longmen.py)、[festival](../../scenes/afterlight/blender/festival.py) | 高处用发光构件塑造轮廓，靠近时可见鳞片与机械细节 |
| 派送机器人 | [parcel](../../scenes/afterlight/blender/parcel.py) | 单关节刚性外壳，15 关节，7 个材质图元。踝部曲线反求大腿、小腿角度，生成 Blender 动作和引擎动作库 |

## 系统边界

- [AfterlightSky](../../scenes/afterlight/src/sky.rs) 在 `StreamingCommit` 后、`PreSimulation` 前读取天体帧，更新常驻方向光。白天用太阳，夜间用月亮。默认时刻 20.65 即 20 时 39 分。固定机位基准用 `--hour 20.65`。天气、雾层厚度、颜色和时钟倍速属于场景配置。
- [AfterlightTransit](../../scenes/afterlight/src/lib.rs) 在相同阶段读取 `FrameTime`。三列车按仿真时钟沿 X 轴运行，终点折返，车体与车灯共享整列的位移。镜头预热不推进列车。
- [Delivery](../../scenes/afterlight/src/dispatch.rs) 在铺装路段两端巡行，到端点等待 1.4 秒再折返。这个控制器只返回意图、朝向、速度和期望动作。`Mover` 处理位移，把当前接地和速度反馈给 UAF。物理查询使用路段支撑盒。场景没有为每栋楼、每件陈设或每片树叶生成可交互的碰撞体。
- 每个角色由一个主实体和共享其姿态的部件组成。`SkinComponent.pose_source` 指向主实体。动画只按主实体求值。角色刚性外壳若满足三角形单关节条件，光追绑定预编译的关节簇和每帧姿态矩阵。混合权重、跨关节的缝或无效姿态走整块蒙皮路径。光栅仍用当前与上一帧的姿态计算速度。
- `DrawDistance` 按枢轴到镜头的距离控制参与渲染的网格，角色各部件同相渐变。260 m 开始，360 m 结束。休眠、AI、物理、动画和 Mover 的激活判断独立于该值。区域之外的角色可以保持最后姿态。
- `--npcs 0` 可以隔离角色成本，`--npcs 48` 是默认值。`--npcs 1150` 用完当前作者放置的路线，按离市场的距离向全城展开。总人数与每帧活动人数要分开看。路线和脚下支撑盒适合测量跨区、姿态更新、几何与阴影，不能当作全城导航或人群避让演示。

## 可复现检查

```powershell
cargo test --release --locked -p citadel-studio afterlight_ -- --ignored --nocapture --test-threads=1
cargo test --locked -p engine-render-core cluster_templates
cargo test --locked -p engine-uaf authored_cycles
```

`afterlight_delivery_motion` 针对派送路线同时检查根节点行走距离、折返、速度、接地、脚踝高度和全权重脚锁漂移。`afterlight_climb_streams_tree_blocks_without_growing_the_simulation` 检查升高时的树木、空间覆盖和模拟范围。`afterlight_hlod_fixed_view_round_trip` 在固定视角改变聚合策略，`afterlight_hlod_without_sampled_local_shadows` 额外排除随机局部阴影的影响。两者都检查切换前的稳定程度，详见[六个机位的结果](../afterlight.md#固定机位的正反切换)。

| 关系 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |
