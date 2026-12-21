# 06 · 《巫师 4》UE 5.6 技术演示还原可行性、硬缺口清单与 Kovir Blender 场景蓝图

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01 Core/流送/人群](01-core-world-streaming-crowd.md) · [02 物理/Mover/UAF](02-physics-mover-uaf.md) · [03 几何/材质/VSM/RHI](03-geometry-material-shadow-rhi.md) · [04 光照/Lumen/后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [05 26模块改进方案](05-engine-gap-analysis-and-roadmap.md)

> **评估基线说明**：本文以 2025 State of Unreal 公开展示的 **《巫师 4》（The Witcher 4）Unreal Engine 5.6 技术演示**（Kovir 松林山谷 + Valdrest 北欧渔港集市，目标 Base PS5 60 FPS + 硬件光追）为标杆，逐项核验本仓库 **New Rust Engine（Rust 2024 + Vulkan 1.3，26 个工作区 Crate）** 与 **Blender 5.3.1** 管线的**真实代码现状**（含 `crates/engine-*`、`crates/render-*`、`shaders/*.slang`、`scenes/afterlight/` 及本机 Ryzen 7 9700X + RTX 5070 实测数据），诚实界定“今天就能直接跑出的效果”与“逼近官方演示必须补齐的硬缺口”，并落出一份**零核心侵入、立即开工**的 `scenes/kovir`（`scene-kovir`）完整施工蓝图。

---

## 1. 《巫师 4》UE 5.6 技术演示核心技术栈拆解（Kovir / Valdrest）

2025 State of Unreal 的《巫师 4》实机技术演示之所以震撼业界，并非依靠单一渲染黑科技，而是 **“微几何植被 × 零 UObject 流送 × 神经角色形变 × 物理联动人群 × 固定预算全动态光追”** 五大系统在 16.67 ms 帧预算内的高度耦合。

### 1.1 八大技术支柱与数据流全景

```mermaid
flowchart TB
  subgraph ENV["1. Kovir 自然地貌与无缝流送"]
    WP["WorldPartition + 3级HLOD + FastGeoStreaming (零UObject直写GPUScene)"]
    LAND["Landscape 高度图 + RVT 多层地表/泥辙/苔藓/积雪融合"]
    FOL["Nanite Foliage (Nanite Assemblies 层次复用 + 4x4x4 体素/SGGX + 骨骼风动)"]
  end

  subgraph CHAR["2. Ciri x Kelpie 角色与高密度集市模拟"]
    UAF["UAF + Multi-Character PoseSearch (双角色协同动作匹配 + InteractionAlign)"]
    DEFORM["ChaosFlesh 离线训练 -> 实时 MLDeformer 肌肉形变 + RigLogic 面部"]
    CLOTH["ChaosCloth (XPBD 披风/旗帜/布篷) + HairStrands (Groom 纤丝 + Marschner)"]
    MASS["MassEntity (128KB SoA) + MassLOD (250桶) + MassCrowd (CPA避让/ZoneGraph) + SmartObjects/Chaos掉落物"]
  end

  subgraph LIGHT["3. 60 FPS 全动态光追光照、大气与后处理"]
    LUMEN["硬件光追 Lumen (ScreenProbe + RadianceCache + SurfaceCache + WorldCache)"]
    MEGA["MegaLights (Bloom历史引导 + 分层WRS + 局部火把/炉火阴影)"]
    VSM["VSM 静/动物理页分离阴影 + Substrate 多层湿润/皮草/皮肤着色"]
    ATMO["SkyAtmosphere + VolumetricFog + VolumetricCloud + SingleLayerWater 峡湾水体"]
    POST["TSR 抗闪烁超分 + ACES 2.0 + 局部曝光 + Sequencer/DoF/运动模糊/空间音频"]
  end

  WP --> FOL
  WP --> LAND
  FOL --> LUMEN
  LAND --> VSM
  UAF --> DEFORM
  DEFORM --> CLOTH
  MASS --> UAF
  MASS --> VSM
  CLOTH --> VSM
  VSM --> MEGA
  MEGA --> LUMEN
  LUMEN --> ATMO
  ATMO --> POST
```

### 1.2 核心子系统的底层原理与视觉锚点

1. **Kovir 针叶松林微几何（Nanite Foliage）**
   - 传统森林使用 Alpha-Test 十字面片或展平高模，前者导致严重 Overdraw 与闪烁，后者导致显存爆炸。UE 5.6 演示将单棵冷杉拆为 **树干 + 若干可复用三维针叶枝簇模板**（`Nanite Assemblies` 层次非展平引用，避免显存膨胀），近景以微三角形全几何光栅化，远景自动过渡到 **`4×4×4` 稀疏体素砖**，并在每个体素内拟合 **SGGX 各向异性微片法线分布**（详见 [03 几何与材质](03-geometry-material-shadow-rhi.md)）：
   $$\sigma(\boldsymbol{\omega}) = \sqrt{\boldsymbol{\omega}^\top \mathbf{S} \boldsymbol{\omega}}, \qquad \mathbf{S} = \sum_i w_i \mathbf{n}_i \mathbf{n}_i^\top$$
   - 风动不再使用破坏光线追踪 BVH 与速度缓冲的顶点着色器 WPO，而是转为 **层级骨骼蒙皮（Skinned Nanite Foliage）**，实现树干弯曲、主枝摆动与精确前后帧速度矢量。

2. **Valdrest 港镇与 FastGeo 无缝开放世界流送**
   - 从松林山谷策马疾驰冲入瓦尔德雷斯特集市，镜头在数秒内完成数百米视距与海量建筑道具的加载而无卡顿。其核心是 `WorldPartition` 空间网格配合 **`FastGeoStreaming`**（详见 [01 Core/流送/人群](01-core-world-streaming-crowd.md)），彻底绕过 `UObject`/`AActor`/`UPrimitiveComponent` 构造与 GC，在 Worker 线程将静态几何描述符批量直写 `FScene` / `GPUScene`。地表与泥泞古道则通过 `Landscape` 高度图与 **RVT（Runtime Virtual Texturing）** 将岩石、苔藓、车辙泥土与港口石板无缝融合成单次查表。

3. **Ciri 骑乘 Kelpie 的双角色协同动作匹配与肌肉形变**
   - 演示中 Ciri 边奔跑边翻身上马，人马速度、姿态与手脚抓握点实时对齐：底层由 `UAF`（Unreal Animation Framework）与 **Multi-Character `PoseSearch`** 协同驱动，在统一 `InteractionIsland` 中求解双角色同步数据库查询与 `InteractionAlign` 根对齐（详见 [02 物理/Mover/UAF](02-physics-mover-uaf.md)）。
   - 战马 Kelpie 奔跑时肩胛与后腿股部的肌肉隆起和皮肤滑动，由离线 `ChaosFlesh` 四面体有限元仿真训练轻量级神经网络 **`MLDeformer`**，在运行时以毫秒级 GPU Compute 推理叠加速度/骨骼驱动的顶点校正偏移。

4. **300+ Mass 集市人群与 Chaos 物理道具连锁互动**
   - 瓦尔德雷斯特集市内超过 300 名铁匠、渔民、摊贩与路人并非传统重型 Actor，而是以 128 KiB SoA 分块存储的 **`MassEntity`**；远近更新频率由 **`MassLOD`** 250 桶变帧率调度摊平；路径沿 **`ZoneGraph`** 贝塞尔车道推进，个体间通过 **CPA（Closest Point of Approach）预测避让** 防止穿模。当 Ciri 撞翻摊贩推车时，木箱与苹果切换为 **`Chaos`** 动态刚体散落滚地，触发周围 **`SmartObjects`** 与人群状态机（孩童俯身捡苹果、摊贩惊呼挥手）。

5. **布料与纤丝毛发（ChaosCloth + HairStrands）**
   - Ciri 的旅人披风、集市风幡与摊位布篷由 **`ChaosCloth`** 以 XPBD 位置动力学（距离/弯曲/面积约束 + 气动阻力升力 + 角色胶囊碰撞）实时解算；Ciri 银发、Kelpie 马鬃马尾及北欧皮草领饰由 **`HairStrands`**（Groom 纤丝微几何 + Marschner 三波瓣散射模型）渲染。

6. **60 FPS 硬件 Lumen + MegaLights + VSM + 大气水体 + TSR/ACES 2.0**
   - 演示全程关闭传统烘焙光照贴图：太阳直射阴影由静/动物理页分离的 `VSM` 或硬件光追承担；集市数十至上百盏火把、篝火、铁匠炉与暖窗交由 **`MegaLights`** 按固定射线预算重要性采样；多反弹间接漫反射与镜面反射由硬件 **`Lumen`** 完成；再叠加 `SkyAtmosphere`、`VolumetricFog` 丁达尔光柱、`VolumetricCloud` 三维积云与 `SingleLayerWater` 峡湾物理折射吸收，最终经 **`TSR`** 时域抗闪烁超分与 **`ACES 2.0`** 感知色调映射输出 60 FPS 画面（详见 [04 光照与后处理](04-lighting-lumen-lumenpt-megalights-post.md)）。

---

## 2. 本引擎现阶段能力诚实对照矩阵（12 大核心维度源码核实）

本节不作任何美化与臆测，每一项判断均直接锚定本仓库已编译运行的 Rust Crate、Slang 着色器以及本机实测基线（Ryzen 7 9700X + GeForce RTX 5070 12 GB，记录于 [afterlight-profiles.csv](../measurements/afterlight-profiles.csv) 与 [engine-benchmark.csv](../engine-benchmark.csv)）。

### 2.1 12 维度能力对照总览表

| # | 核心维度 | UE 5.6 演示标杆 | 本引擎当前已具备（源码实证） | 现阶段视觉还原度 | 核心硬缺口（逼近官方还缺什么） |
| :-: | --- | --- | --- | :-: | --- |
| **1** | **针叶松林与风动微几何** | Nanite Foliage（Assemblies + 4×4×4 体素 SGGX + 逐枝蒙皮） | `.ndag` v12 64K/128K 分页 DAG + 8 路 BVH + 双程 Hi-Z + `4×4×4` SGGX 体素砖 + **12 骨双帧风动蒙皮**（32 变体）+ `NaniteAssemblyAsset`（实测 14.43 亿实例三角 @ 147 FPS） | **85%** | `NaniteAssemblyPart` 仅支持单骨刚性绑定 `parent_bone_idx`；缺每树独立局部风场与角色穿林物理拨枝反馈 |
| **2** | **开放世界地形与流送** | WorldPartition + HLOD + FastGeo + Landscape + RVT 地表融合 | `.wcell` v2 48 m 三层分区 + `StaticScene`/`static.rpack` 零 ECS 直交 GPU + 3 级 128 m HLOD（0.85 px 误差）+ `SHADING_TERRAIN` 4 层高度/坡度三平面着色 | **65%** | **无高度图 `Landscape` 笔刷与权重图混合**；**无 RVT 地表+道路/车辙/悬崖接缝烘焙**；无流送式自动 `HeightField` 物理切片 |
| **3** | **角色与坐骑动画体系** | UAF + Multi-Char PoseSearch + InteractionAlign + MLDeformer + RigLogic | 多骨架独立动作库 `set_locomotion_for_skeleton` + 24 维 `PoseSearch`（PCA KD/VP-Tree）+ `MotionWarping` + `InteractionAlignTarget` + `FullBodyRig` 2-Bone 锁脚 IK + 4 权重 LBS（上限 255 骨/骨架） | **60%** | **无真双角色实时耦合 `InteractionIsland`**（无法动态上下马解耦）；无 DQS/8–16 权重蒙皮；**无 `MLDeformer` 肌肉形变与 `RigLogic` 面部** |
| **4** | **布料与毛发动力学** | ChaosCloth（XPBD 披风/旗帜/布篷）+ HairStrands（Groom 纤丝/Marschner） | 仅支持将披风/马尾做成附属骨骼链进行预烘焙蒙皮动画（`rapier3d` 仅刚体/关节） | **15%** | **完全缺失实时 XPBD 布料解算器**；**完全缺失 `HairStrands` 纤丝几何与 Marschner 物理毛发着色** |
| **5** | **大规模集市人群与互动** | MassEntity/MassLOD（250 桶）+ MassCrowd（CPA+ZoneGraph）+ SmartObjects + Chaos 掉落物 | `AgentSets` 空间休眠/4 Hz 后台/全速分层 + `NpcMoverSystem` Rayon 并行（实测 **1,000 NPC @ 118 FPS**，1,150 NPC 跨城 100+ FPS） | **50%** | 仅直线/折线巡逻，**无 CPA 预测避让与人挤人 Steering**；**无 `ZoneGraph` 车道网络与 `SmartObjects` 行为槽**；无高密度动态掉落物连锁互动 |
| **6** | **实时全局光照（GI）与世界缓存** | 硬件 Lumen（ScreenProbe + RadianceCache + SurfaceCache + WorldCache） | `Gi12` 16×16 屏幕探针（64 射线/探针）+ `RadianceCache` + **稀疏哈希 `WorldCache`**（24 级 `0.128 m` 起步、每帧 256 项退碎片、父级继承、3 反弹反向传播 `cs_propagate`）+ 硬件 `RayQuery` | **80%** | 无 UE6 `LumenPT` 跨厂商 SER 统一路径追踪；粗糙反射为镜轴单向求交（非 GGX VNDF 随机分布+双历史）；短距 AO 仅靠屏幕 GTAO |
| **7** | **多光源与虚拟阴影体系** | MegaLights（128b/64b Bloom 引导 + WRS）+ VSM 静/动物理页分离 | `MegaLights`（1/2/4 采样 + 8×8 历史可见性引导 + 漫/镜分离降噪）+ 16×10×24 光网格（活跃上限 2,048 局部灯）+ 5 级 `VSM` 与硬件光追阴影（实测 13,992 灯 @ 6.48 ms） | **82%** | 活跃光网格硬上限 2,048；缺 Bloom 历史引导与体积毛发散射耦合；缺 VSM 静/动物理页分离与 Wave-Uniform PCSS |
| **8** | **材质分层与微表面光学** | Substrate 任意多层 Slab + 皮肤 SSSSS + 延迟贴花（Decals） | `OpticalLayers`（清漆/椭圆各向异性/IOR/玻璃透射/吸收/标量 SSS）+ 16 寄存器 `SurfaceProgram` VM + 7 桶像素着色 + 全局湿润度 + `VTEX v5` 虚拟纹理 | **68%** | 仅固定单基底+单清漆，**无 `Substrate` 任意多层拓扑与 Fuzz 绒毛波瓣**；**无屏幕空间皮肤 SSSSS**；**无世界空间延迟贴花（泥渍/水洼/苔藓）** |
| **9** | **水体、天气与大气系统** | SkyAtmosphere + VolumetricFog + 3D VolumetricCloud + SingleLayerWater | 物理 `SkyAtmosphere` + 32 km Aerial LUT + `160×90×64` Froxel 体积雾（含 VSM/光追丁达尔光柱 + 局部光散射）+ 2D 四层周期云场云影 + `SHADING_WATER` 6 频段定向波纹 + GPU 雪/萤火虫粒子 | **62%** | 云层为 2D 四切片平面投影，**无 3D 光线步进 `VolumetricCloud`**；`SHADING_WATER` **无水底深度采样、Beer-Lambert 水色吸收、岸线接触泡沫与水下折射** |
| **10** | **时域重建、超分与色调映射** | TSR（抗闪烁超分 + 历史复活）+ 局部曝光 + ACES 2.0 | 原生 1:1 `cs_taa`（5-tap Catmull-Rom + 3×3 GCS 裁剪 + 细几何松弛 + `deferDisplayClamp`）+ 64-bin 自动曝光 + 6 级 Dual-Kawase Bloom + NVIDIA NGX（DLSS/DLAA/RR） | **72%** | **无跨厂商原生 TSR 超分与历史复活**（非 N 卡只能 1:1 渲染）；**色调映射为 Narkowicz ACES 1.0 近似而非 ACES 2.0**；无局部双边网格曝光 |
| **11** | **镜头演出、物理相机与音频** | Sequencer 轨道 + 物理景深 DoF + 运动模糊 + 3D 空间音频 | 样条巡游相机 `CameraPath` + 离线 MP4 录制（OpenH264）+ `--shots` / `--flicker-audit` 自动化验收 | **30%** | **无非线性 `Sequencer` 镜头/触发轨道**；**无 Bokeh 景深 DoF 与运动模糊**；**音频子系统完全空白** |
| **12** | **内容管线与 AAA 资产精度** | PCG HiGen + PCGFastGeoInterop + Quixel Megascans 扫描库 | Blender 5.3.1 全 Python 无头确定性构建 + 字节级 SHA-256 复现烘焙 + `engine-procgen` 地形/生态基础 + GPU 点散布雏形 | **55%** | 缺失运行时 `PCG HiGen` 生态嵌套散布（倒木/蕨类/碎石自动贴地）；程序化资产的有机微雕与扫描贴图复杂度低于 AAA 摄影测量库 |

### 2.2 逐项深度源码诊断（强项与硬边界）

#### 维度 1：针叶松林与风动微几何（核心强项，已达行业前沿水平）
- **源码实证**：
  - `crates/engine-assets/src/dag_paging.rs` 实现了 **`.ndag` v12** 自包含分页虚拟几何（64 KiB 固定根页 + 128 KiB 按需 LZ4 流送页，每页上限 `MAX_CLUSTERS_PER_PAGE = 512` 簇，每个簇上限 128 顶点 / 128 三角，通过 `FixupChunk` 原子修补父簇 `MESHLET_FLAG_STREAMING_LEAF` 消除换页破洞）。
  - `crates/engine-assets/src/sggx.rs` 完整移植了 UE `TSGGX<float>`（对称 $3\times 3$ 协方差矩阵累加 + 16 轮循环 Jacobi 特征分解 `eigen_solve` + 各向同性主轴拟合 `fit_isotropic` + `[0.01, 0.99]` 规范编码 `encode_ndf_alpha`）。
  - `crates/engine-assets/src/foliage.rs` 实现了 **12 骨层次植物骨架**（主干链 `0..=4` + 4 根低层径向主枝 `5..=8` + 3 根高层径向主枝 `9..=11`），并以 `FOLIAGE_WIND_VARIANTS = 32` 组空间错相变体（每帧槽位仅 $32 \times 12 \times 64\text{ B} = 24\text{ KiB}$）输出**当前帧 + 上一帧双份矩阵调色板**（`evaluate_foliage_wind_palettes_dual`），使近景三角形簇与远景 `4×4×4` SGGX 体素砖同时获得精确 TAA 运动矢量。
  - `crates/engine-assets/src/assembly.rs` 与 `shaders/common.slang::resolveAssemblyEffective` 已支持 `NaniteAssemblyAsset` 复用部件及双帧骨骼插槽。
- **硬局限**：当前 `GpuVoxelBrick` 在 `shaders/skinning.slang::brickModel` 中仅按单一关节 `br.joint_idx` 刚性跟随；32 组风动变体为全局统一风强 `wind_strength`，尚无空间局部阵风纹理场（Wind Field）与马匹/角色穿行灌木时的物理拨枝响应。

#### 维度 2：开放世界地形与流送（架构底子极强，地表内容表达偏弱）
- **源码实证**：
  - `crates/engine-world/src/streaming/cell.rs` 实现二进制 `.wcell` v2（魔数 `NRECell\0`，按 `shared / proxy / detail` 三层 `postcard` + `CRC32` 独立分块按需读取），配合 `crates/engine-render-core/src/static_scene.rs` 的 `StaticScene` / `static.rpack`（72 字节紧致 `StaticRow` 按 `StaticPage` 聚合，绕过 ECS 实体开销直入 `GPUScene`，设计哲学与 UE `FastGeoStreaming` 高度一致）和 3 级 128 m HLOD（默认误差阈值 `max_error_px = 0.85`）。
  - `shaders/material_eval.slang:90-137` 已内置 `SHADING_TERRAIN` + `MAT_FLAG_TRIPLANAR_LAYERS`（驱动 128 字节 `GpuWorldSurfaceParams`：基岩、陡崖岩层 Strata、平缓地表 Ground、海拔/坡度积雪 Coat 四层三平面自动混合）。
- **硬局限**：`SHADING_TERRAIN` 属于**纯程序化高度/坡度噪声混合**，无法由美术手绘泥路/苔藓/鹅卵石的精确权重 Splatmap，也没有 RVT 运行时虚拟纹理将道路贴花、马车辙、悬崖接缝烘入统一地表采样；地形网格与 `rapier3d` 碰撞体目前靠手工拆分放置而非流送高度图自动切片。

#### 维度 3：角色与坐骑动画体系（运行时框架完备，缺跨角色耦合与神经形变）
- **源码实证**：
  - `crates/engine-runtime/src/scene.rs:113` 提供 `set_locomotion_for_skeleton`，同一场景可无冲突加载多套异构骨架与独立 `MotionBank`（`poses.bin` + `bank.json` + `character-profile.json`）。
  - `crates/engine-uaf` 已覆盖 UE6 UAF 核心运行时：`PoseSearch`（可配置特征通道 + PCA KD-Tree/VP-Tree + `PoseSearchInterruptMode` + Event Tag）、`AbstractSkeleton` 语义标签重映射、`MotionWarpingTrait`（`SkewWarp`/`ScaleWarp`/`DirectBlend`）、`InteractionAlignTarget` 根对齐、`FullBodyRig`（骨盆/脊柱误差吸收 + 解析 2-Bone 腿部锁脚 IK）。
  - `crates/engine-assets/src/types.rs:553` 的 `GpuSkinVertex`（8 B：`joints_u8x4` + `weights_u8x4` 精确和归一化）与 `GpuDrawInstance.flags_and_skin[23:16]` 原生支持**单骨架最多 255 关节、每顶点 4 权重平滑 LBS 蒙皮**，全局蒙皮矩阵池高达 `MAX_SKIN_MATRICES = 262,144`（16 MiB）。
- **硬局限**：缺乏跨两个独立实体的实时耦合求解岛（`InteractionIsland`）——因此现阶段无法复现“Ciri 独立奔跑 → 动态跨上独立战马 Kelpie → 实时抓握动态缰绳”；缺少 DQS 双四元数蒙皮、8–16 权重高精蒙皮、`MLDeformer` 肌肉级皮肤滑动以及 `RigLogic` 面部表情驱动。

#### 维度 4：布料与毛发（当前最大硬缺口）
- **源码实证**：全局审计 26 个 Crate，确认不存在任何布料动力学或毛发纤丝着色模块。`crates/engine-physics/src/rapier_backend.rs` 基于 `rapier3d 0.22`，仅支持刚体、冲量/多体关节、触发区与速度阈值 CCD（$>8\text{ m/s}$ 启用）。
- **硬局限**：披风、风帆、集市挂旗与布篷若不做额外骨骼链动画就会僵硬静止；人发、马鬃、狼皮领围在近景特写下无法展现纤丝透光（Marschner $TT$ 透射与 $TRT$ 二次高光）。

#### 维度 5：大规模集市人群与互动（吞吐充足，智能与物理联动不足）
- **源码实证**：`crates/engine-runtime/src/simulation/agents.rs` 的 `AgentSets` 将 NPC 细分为全速活跃（`awake`）、4 Hz 后台逻辑（`background`）与按 Chunk 网格索引休眠（`sleeping`），并由 `NpcMoverSystem` 在 Rayon 线程池并行更新 `MoverComponent` 与 `UafInstance`。实测 Greenreach **1,000 NPC 达 118 FPS**（GT 总计仅 1.88 ms，其中 `controllers = 1.00 ms`、`animation_skin = 0.39 ms`、`physics = 0.43 ms`）；Afterlight 跨城 **1,150 NPC 在 1440p 仍稳定 100+ FPS**。
- **硬局限**：当前 `AgentBehavior`（如 `scenes/afterlight/src/dispatch.rs::Delivery`）只做点对点折返，缺乏人群间 CPA 碰撞预测避让、`ZoneGraph` 交叉口车道图与 `SmartObjects` 行为交互（买菜、打铁、惊马退避）；且缺少与物理碎落物（翻倒的木箱、滚落的苹果）的双向事件联动。

#### 维度 6 & 7：实时全局光照、WorldCache、MegaLights 与 VSM（远超普通自研引擎的亮点）
- **源码实证**（核对 [光照算法源码对照](../lighting/comparison.md) 及 `shaders/`）：
  - **间接光 `Gi12` + `WorldCache`**：`crates/render-lighting/src/gi.rs` 实现 `16×16` 屏幕探针（64 射线/探针，3 级方向过滤）+ 4 级方向 `RadianceCache`；更关键的是，`shaders/world_cache.slang` 与 `world_cache_update.slang` **已经实现了对标 UE6 `LumenWorldCache` 的稀疏空间哈希缓存**：24 级 Clipmap（最细 `WC_FINE = 0.128 m`）、`WC_CAPACITY = 524,288` 槽位、每帧 `WC_DEFRAG = 256` 尾部退碎片（`cs_defrag`）、父级历史继承（`historyFor` → `worldParent`）以及 **`WC_BOUNCES = 3` 多反弹路径反向传播（`cs_propagate`）**！
  - **直接光 `MegaLights` + `VSM`**：`crates/render-lighting/src/direct.rs` 支持半分辨率/全分辨率随机选灯（1/2/4 样本）、8×8 瓦片历史可见性投票引导、硬件 `RayQuery` 局部光软阴影及漫/镜分离降噪，搭配 `16×10×24` 簇化光网格（`MAX_LIGHTS = 2,048`）和 5 级 `VSM` 物理页池。Afterlight 13,992 盏局部灯（7,398 盏开阴影）在 RTX 5070 1080p 下 `Graphics_mean_ms` 仅 **6.48 ms**。
- **硬局限**：粗糙镜面反射默认沿理想镜轴求交而非 GGX Bounded VNDF 随机分布采样，且缺失双历史（表面历史 vs 反射虚拟点历史）分离评分，导致粗糙湿鹅卵石上的火把细长倒影在横移时易出现拖尾或断裂；尚无 UE6 `LumenPT` 跨厂商 SER 1-spp 统一路径追踪模式；VSM 尚未做静态/动态页分离，风动松林密集投射 VSM 阴影时（`--shadows vsm`）帧时从 6.48 ms 上升至 7.92–13.80 ms（因此硬件光追主阴影 `--shadows auto` 是当前最佳路径）。

#### 维度 8：材质表达与微表面光学
- **源码实证**：`crates/engine-assets/src/material_graph.rs` 的 `OpticalLayers` 完整支持清漆（`clearcoat`/`coat_roughness`）、椭圆 Trowbridge-Reitz 各向异性（`anisotropy`）、介质折射与厚度吸收（`ior`/`transmission`/`thickness`/`absorption`）与标量次表面散射（`subsurface`）；配合 16 寄存器 `SurfaceProgram` 字节码 VM、`VTEX v5` 虚拟纹理和 `shaders/surface.slang::finishSurface` 的全局湿润度调制。
- **硬局限**：不支持任意组合的 `Substrate` 多层 Slab（例如“积雪 + 潮湿苔藓 + 粗石”三层物理透射堆叠），缺少布料/皮毛的微绒毛（Fuzz/Sheen）BRDF、皮肤双叶 SSSSS 散射核以及延迟投影贴花（Decals）。

#### 维度 9：水体、天气与大气系统
- **源码实证**：`crates/render-effects` 与 `shaders/{sky_atmosphere, volumetric_fog, sky_effects, weather, cloud_field, material_eval}.slang` 具备物理 Rayleigh+Mie 大气散射、32 km 3D 空气透视 LUT、`160×90×64` Froxel 体积雾（含 VSM/硬件光追太阳丁达尔光柱及簇化局部光体积发光）、2D 四层周期云场 `cloud_field.slang`（4 步积分输出云层透射率 `cloudVisibility`）、6 频段定向波纹水面 `SHADING_WATER` 以及 GPU 降雪/萤火虫粒子（`ParticleMode::Snow/Fireflies`）。
- **硬局限**：云层只是水平平面四切片投影，缺少三维立体体积云层（`VolumetricCloud`）的厚重边缘银边与穿云透视；`shaders/transmission.slang` 仅对 `SHADING_PBR` 介质做折射（`clearMedium` 检查 `SHADING_PBR`），因此 `SHADING_WATER` 峡湾水面目前是“波纹法线 + 混合天空/场景反射 + 波峰泡沫”，**无法透视水底礁石并按真实水深执行 Beer-Lambert 吸收与岸线泡沫**。

#### 维度 10、11、12：后处理、镜头音频与资产管线
- **后处理**：`shaders/post_taa_aces.slang` 的原生 `cs_taa` 已有高质量 GCS 感知方差裁剪、5-tap Catmull-Rom、细几何防闪松弛与 `deferDisplayClamp`，并集成了 NVIDIA NGX（DLSS SR / DLAA / Ray Reconstruction）。但非 N 卡缺乏跨厂商 **TSR** 超分与历史复活；色调映射函数 `acesFilmic`（`shaders/common.slang:1364`）仍是 Narkowicz 2015 单通道 ACES 1.0 拟合：
  $$f_{\text{ACES1}}(x) = \operatorname{saturate}\!\left(\frac{x(2.51x + 0.03)}{x(2.43x + 0.59) + 0.14}\right)$$
  在高亮暖色火把、熔炉与低角度夕阳下会产生偏黄/色相漂移，距离 UE 5.6 的 ACES 2.0 感知色貌仍有肉眼可见差距。
- **镜头与音频**：仅具备样条相机与离线录屏，缺失 `Sequencer`、景深 DoF、运动模糊与 3D 空间音频系统。
- **内容精度**：`Blender 5.3.1` 全程无头 Python 建模 + 确定性 SHA-256 烘焙在工程可复现性上极佳，但在无扫描资产库与运行时 `PCG HiGen` 的前提下，地表碎石/倒木/蕨类的微观混沌感需靠精心编写的 Blender 生物群系脚本来弥补。

> **诚实工程结论**：在 1080p/1440p 60+ FPS 下，New Rust Engine **现阶段已具备还原《巫师 4》演示约 65%–70% 宏观视觉骨架的能力**——高密风动针叶松林、硬件光追 GI+WorldCache、上百盏 MegaLights 火把与炉火、峡湾水面反射、160×90×64 体积雾光柱、多骨架骑马+百人集市与无缝开放世界流送，均可**零改动实机跑出 90–140 FPS**。但要真正跨越“高水平自研演示”到“媲美官方 UE 5.6 实机质感”的最后 30%–35%，必须精准补齐下一章的 **7 项硬能力**。

---

## 3. “做到差不多效果”还必须补齐的 7 项关键引擎能力清单

以下 7 项按 **视觉与体感冲击力 × 投入产出比** 划分为 **P0（决定画面真伪的头号短板）**、**P1（决定沉浸感与动态鲜活度）**、**P2（迈向 UE6 终极光影质感）** 三档。每项均给出架构定位、数据/位布局、核心数学公式及跨线程/队列同步边界。

```mermaid
flowchart LR
  P0A["P0-1: 高度图地形 + 多层Splat/RVT + 延迟贴花"]
  P0B["P0-2: XPBD实时布料 + 毛发卡片/Strands"]
  P0C["P0-3: 跨厂商TSR超分 + ACES 2.0 + 局部曝光"]
  P1A["P1-4: 300+ MassCrowd CPA避让 + ZoneGraph + SmartObjects"]
  P1B["P1-5: 双角色 InteractionIsland + DQS + 轻量 MLDeformer"]
  P1C["P1-6: 3D VolumetricCloud + SingleLayerWater 水深吸收"]
  P2A["P2-7: LumenPT SER + GGX VNDF粗糙反射 + Substrate多层"]

  P0A --> P1A
  P0A --> P1C
  P0B --> P1B
  P0C --> P2A
  P1C --> P2A
```

---

### [P0-1] 开放世界高度图地形、多层 Splatmap / RVT 混合与延迟贴花

- **(a) 模块作用与定位**
  - 落点：`engine-assets`（地形块与贴花资产）、`engine-physics`（流送 `HeightField` 切片）、`render-geometry`（地形四叉树 CDLOD 剔除与延迟贴花通道）、`render-material`（RVT 反馈与多层高度混合）。
  - 解决当前开放世界只能用静态三角网格拼地表、道路与草地悬崖缺乏自然泥泞/苔藓过渡、角色与马匹骑行在起伏山地缺少自动连续碰撞高度场的头号痛点。
- **(b) 核心数据结构与位布局**
  - **地形瓦片头 `GpuTerrainTile`（64 B，`#[repr(C)]`）**：
    - `world_origin_xz: [f32; 2]`、`tile_extent_m: f32`、`height_scale_m: f32`；
    - `height_tex_slot: u32`（`R16_UNORM` 129×129 高度图）、`weight_idx_slot: u32`（`RGBA8_UINT` 存 Top-4 层材质 ID）、`weight_val_slot: u32`（`RGBA8_UNORM` 存对应权重）、`rvt_page_table_slot: u32`；
    - `lod_morph_params: [f32; 4]`（支持四邻接边无缝防 T-Junction 几何变形）。
  - **延迟贴花 `GpuDeferredDecal`（80 B）**：`inv_model: [[f32; 4]; 3]`（48 B）、`albedo_rough_slot: u32`、`normal_slot: u32`、`blend_mask_flags: u32`（低 8 位控制 Albedo/Normal/Roughness/Wetness 写入掩码）、`fade_angle_dist: [f32; 4]`（16 B）。
- **(c) 核心算法、数学公式与原理解析**
  - **高度优先材质软混合（Height-Lerp）**：相比普通线性混合的“半透明发糊”，引入每层纹理高度 $h_k \in [0, 1]$ 与对比度锐化带 $\delta \in [0.05, 0.2]$，使石板缝隙先填满泥土与积雪：
    $$m_k = \max\!\big(0,\; w_k + h_k - (H_{\max} - \delta)\big), \quad H_{\max} = \max_{j=1..4}(w_j + h_j), \quad \tilde{w}_k = \frac{m_k}{\sum_{j=1}^4 m_j + \varepsilon}$$
  - **RVT 运行时虚拟纹理页表烘焙**：主着色前对本帧新请求的地表物理页（`128×128` + 4 px 边界）执行一次性多层混合与道路样条贴花合成，写入 Albedo + Normal + Roughness 物理页池；像素着色阶段由原来的 $4 \times 3 = 12$ 次贴图采样降为 **2 次 RVT 采样**。
- **(d) 与上下游交互与同步边界**
  - **GT → PT**：`.wcell` 激活时同步把对应瓦片 `R16` 高度数组转换为 `rapier3d::ColliderShape::heightfield`，由 `PhysicsThread` 异步挂载至 `QueryWorld`，`Mover` 与马匹四蹄 IK 自动贴地。
  - **RT / RDG**：`TerrainCull → VisBuffer64 → DecalGBufferModify（在 MaterialResolve 之后、DirectLighting 之前执行）→ RvtFeedbackReadback（经 Transfer 队列异步读回下一帧烘焙新页）`。

---

### [P0-2] 实时 XPBD 布料解算器与毛发卡片 / 纤丝混合渲染

- **(a) 模块作用与定位**
  - 落点：新建 `crates/engine-cloth`（XPBD 粒子与约束求解），接入 `engine-runtime` 动画后阶段，并扩展 `render-geometry` / `render-material`（双帧形变顶点流与毛发波瓣着色）。
  - 直接赋予 Ciri 披风、瓦尔德雷斯特集市旗帜/摊篷以真实受风飘动，以及为角色长发、战马马鬃马尾提供物理各向异性高光与透射。
- **(b) 核心数据结构与位布局**
  - **XPBD 粒子（SoA，`align(16)`）**：`pos: Vec3`、`prev_pos: Vec3`、`inv_mass: f32`（钉固点 `0.0`）、`normal: Vec3`、`max_dist: f32`（相对参考蒙皮顶点的最大漂移半径 Backstop 约束）。
  - **约束紧凑存储**：距离约束 `DistConstraint { i: u16, j: u16, rest_len: f32, compliance: f32 }`（12 B）；二面角弯曲约束 `BendConstraint { i0..i3: [u16; 4], rest_angle: f32, compliance: f32 }`（16 B）；胶囊体代理 `ClothCapsule { bone_idx: u16, a: Vec3, b: Vec3, r0: f32, r1: f32 }`（32 B）。
  - **GPU 动态形变缓冲**：为动态布料分配双帧 `GpuVertex` 环形槽（`curr_vert_bda`, `prev_vert_bda`），供 `VisBuffer64` 还原精确逐像素速度。
- **(c) 核心算法、数学公式与原理解析**
  - **XPBD 子步迭代**（4–8 子步/帧，$\Delta t_s = \Delta t / N_{\text{sub}}$）：对标 UE `ChaosCloth`（见 [02 物理/Mover/UAF](02-physics-mover-uaf.md)），对每条约束 $C(\mathbf{x})$ 迭代更新拉格朗日乘子：
    $$\tilde{\alpha} = \frac{\alpha}{\Delta t_s^2}, \qquad \Delta \lambda = \frac{-C(\mathbf{x}) - \tilde{\alpha}\lambda}{\sum_i w_i \|\nabla_{\mathbf{x}_i} C(\mathbf{x})\|^2 + \tilde{\alpha}}, \qquad \Delta \mathbf{x}_i = w_i \Delta \lambda \nabla_{\mathbf{x}_i} C(\mathbf{x})$$
  - **三角形气动升阻力模型**：对相对风速 $\mathbf{v}_r = \mathbf{v}_{\text{tri}} - \mathbf{v}_{\text{wind}}$ 计算法向阻力与切向升力，驱动旗帜高频翻滚与骑马披风后扬：
    $$\mathbf{f}_{\text{aero}} = -\frac{1}{2}\rho_{\text{air}} A_{\text{tri}} \Big( C_D (\mathbf{v}_r \cdot \hat{\mathbf{n}})|\mathbf{v}_r \cdot \hat{\mathbf{n}}|\,\hat{\mathbf{n}} + C_L (\mathbf{v}_r \times \hat{\mathbf{n}}) \times \mathbf{v}_r \Big)$$
  - **毛发 Marschner 简化三波瓣模型**：短中期先用带切线流的 Alpha-Hashed 精细毛发卡片，后期演进为曲线段 `HairStrands`，以纤维切线 $\mathbf{t}$ 评估主反射 $R$、透射 $TT$ 与内反射 $TRT$：
    $$f_{\text{hair}}(\boldsymbol{\omega}_i, \boldsymbol{\omega}_o) = \sum_{p \in \{R, TT, TRT\}} \frac{M_p(\theta_h)\, N_p(\phi)\, A_p}{\cos^2 \theta_d}$$
- **(d) 与上下游交互与同步边界**
  - **UAF → Cloth → RenderSnapshot**：在 `evaluate_animation` 产出一帧完整 `palette` 后，Worker 线程池紧接读取骨骼世界变换更新胶囊体与钉固点，并行求解可见布料网格（单披风 ~600 顶点约 `0.06 ms`），将前后两帧形变顶点通过 Transfer 队列 DMA 上传，并同步更新硬件光追动态 BLAS（`VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR` Refit），保证披风与旗帜投射精确动态光追阴影。

---

### [P0-3] 跨厂商原生 TSR 超分辨率与 ACES 2.0 感知色彩管线

- **(a) 模块作用与定位**
  - 落点：`crates/render-post`、`crates/engine-render-core/src/reconstruction.rs`、`shaders/{post_taa_aces.slang, camera_response.slang, common.slang}`。
  - 让任意 Vulkan 显卡（AMD / Intel / NVIDIA）在 67%–75% 内部分辨率下获得高于 100% 原生 TAA 的清晰度与针叶防闪烁表现，并消除 Narkowicz ACES 1.0 在火把/夕阳处的色相失真。
- **(b) 核心数据结构与位布局**
  - **TSR 历史双缓冲（显示全分辨率）**：
    - `tsr_history_color`（`R16G16B16A16_SFLOAT`：RGB 线性场景辐射 + A 累积亚像素权重 $w \in [0, 1]$）；
    - `tsr_history_meta`（`R16G16_SFLOAT`：低频亮度均值 + 历史复活标志/年龄）；
    - `tsr_resurrection_ring`（过去 4 帧稀疏快照，用于被前景树枝短暂遮挡后背景的瞬时恢复）。
  - **局部曝光双边网格**：`32×18×32` 3D 双边亮度直方图网格（`R16G16_SFLOAT`，总计仅 144 KiB）。
- **(c) 核心算法、数学公式与原理解析**
  - **TSR 逆抖动空间核重构与薄几何保护**：在显示分辨率像素中心 $\mathbf{p}_d$，将内部分辨率 Halton 抖动样本按偏移 $\Delta \mathbf{p}_i$ 映射并采用可调锐度 Lanczos/Blackman-Harris 核 $K(\Delta \mathbf{p}_i)$ 重建；对被遮挡/细树叶交界处，利用低通历史与高频历史双通道比较判定是否触发历史复活（Resurrection）而非直接丢弃为噪声。
  - **ACES 2.0 感知色貌色调映射**（详见 [04 光照与后处理](04-lighting-lumen-lumenpt-megalights-post.md)）：将线性 AP1 色彩经 Hellwig2022（CAM16 简化变换）转入感知明度-色度-色相空间 $(J, M, h)$，通过 **Michaelis-Menten 饱和曲线** 压缩明度并沿恒定感知色相 $h$ 软回拉至目标色域边界：
    $$J_{\text{ts}} = J_{\max} \frac{J_{\text{norm}}^{\gamma}}{J_{\text{norm}}^{\gamma} + m_2^{\gamma}}, \qquad M_{\text{mapped}} = M \cdot \psi(J_{\text{ts}}, h, \text{Reach}_{\text{gamut}})$$
  - 这样瓦尔德雷斯特集市中的火把橙光、铁匠炉红光与高空冷蓝天光在高亮度下均保持真实色相与通透对比，不再发白发死。
- **(d) 与上下游交互与同步边界**
  - **渲染分辨率解耦**：`Geometry / Material / Direct / GI / Effects` 统一以内部缩放尺寸 `(rw, rh)` 分配瞬态图像，`ImageReconstruction` 节点根据 `ReconstructionMode` 在 `NativeTsr` 与 `render-ngx`（DLSS/RR）间无感切换，输出显示全分辨率 `(dw, dh)` HDR 交由 `ExposureHistogram → BilateralLocalExposure → Bloom → Aces2Tonemap`。

---

### [P1-4] 300+ 高密度智能集市人群（CPA 预测避让 + ZoneGraph 车道 + SmartObjects 物理联动）

- **(a) 模块作用与定位**
  - 落点：`crates/engine-mover`（局部避让与路径跟踪）、`crates/engine-runtime/src/simulation/`（人群空间哈希与交互槽调度）、`crates/engine-world`（轻量 `ZoneGraph` 拓扑资源）。
  - 将本引擎已验证的“1,000 NPC 仅占 1.88 ms CPU”的高吞吐底座，真正转化为《巫师 4》瓦尔德雷斯特集市那种生动有序、遇马惊避、能与散落道具互动的活态人群。
- **(b) 核心数据结构与位布局**
  - **紧凑人群代理表 `CrowdSpatialGrid`**：按 $2.0\text{ m}$ 格网做计数排序（Counting Sort）构建无指针扁平数组，每代理仅 32 B：`pos_xz: [f32; 2]`、`vel_xz: [f32; 2]`、`radius: f32`、`priority_flags: u32`（骑马主角最高优先级，村民主动避让）、`lane_handle: u32`、`slot_id: u32`。
  - **`ZoneGraph` 贝塞尔路段**：`ZoneLane { p0..p3: [Vec3; 4], width: f32, next_lanes: SmallVec<[u32; 4]>, flags: u32 }`。
  - **`SmartObjectSlot`**：`world_pos: DVec3`、`facing: Quat`、`activity_tag: u16`（叫卖/打铁/交谈/搬运/避险）、`claimant: Option<EntityId>`、`cooldown_s: f32`。
- **(c) 核心算法、数学公式与原理解析**
  - **CPA（最近接近时间）预测避让 + 平方反比软排斥**（对标 UE `MassCrowd`，见 [01 Core/流送/人群](01-core-world-streaming-crowd.md)）：对 $4.5\text{ m}$ 邻域内每个邻体 $j$ 计算相对位置 $\mathbf{d} = \mathbf{p}_j - \mathbf{p}_i$ 与相对速度 $\mathbf{v} = \mathbf{v}_j - \mathbf{v}_i$：
    $$t_{\text{CPA}} = \operatorname{clamp}\!\left(-\frac{\mathbf{d} \cdot \mathbf{v}}{\|\mathbf{v}\|^2 + \varepsilon},\; 0,\; T_{\text{horizon}}\right), \qquad \mathbf{d}_{\text{pred}} = \mathbf{d} + \mathbf{v}\, t_{\text{CPA}}$$
    当 $\|\mathbf{d}_{\text{pred}}\| < R_i + R_j + d_{\text{margin}}$ 时，施加切向偏转与径向分离加速度：
    $$\mathbf{a}_{\text{avoid}} = \sum_{j \in \mathcal{N}(i)} w_{\text{prio}}(i,j)\, k_s \frac{\max(0,\; R_{ij} - \|\mathbf{d}_{\text{pred}}\|)}{\|\mathbf{d}_{\text{pred}}\|^2 + \varepsilon}\,(-\hat{\mathbf{d}}_{\text{pred}})$$
  - **物理互动事件回环**：当 `RapierBackend` 的 `ContactEvent` 检测到高冲量碰撞（如骑马擦碰集市木箱，冲量 $J > J_{\text{thresh}}$），立即激活预设的睡眠动态刚体组（木箱与 12–24 个苹果散落），并向 $6\text{ m}$ 空间格网广播 `CrowdStimulus::Startle` 触发周围 NPC 侧身惊避或停步围观。
- **(d) 与上下游交互与同步边界**
  - 每帧 `PreSimulation` 末尾构建只读 `CrowdSpatialGrid` 快照 → `NpcMoverSystem` 在 Rayon Worker 池中零锁并行计算 CPA Steering 与 `ZoneGraph` 曲率采样 → 写回 `MoverInputCmd` → 仅对触发 `SmartObjects` 抢占与物理道具唤醒的稀疏事件走主线程 `World` 提交队列，保持 `< 1.2 ms` 300 人全量 CPU 开销。

---

### [P1-5] 真双角色协同 `InteractionIsland`、双四元数蒙皮（DQS）与轻量化 `MLDeformer`

- **(a) 模块作用与定位**
  - 落点：`crates/engine-uaf`（多实体同步岛求解）、`crates/engine-render-core/src/gpu_scene/`（DQS 标记与 MLP 权重缓冲）、`shaders/skinning.slang` + 新建 `shaders/ml_deformer.slang`。
  - 解决人马自由上下马切换、消除有机生物关节大角度弯曲时的“糖纸塌陷”，并赋予战马肩股部奔跑时的真实肌肉隆起起伏。
- **(b) 核心数据结构与位布局**
  - **`InteractionIsland`**：`island_id: u32`、`roles: SmallVec<[(EntityId, RoleId); 4]>`、`shared_sync_anchor: (DVec3, Quat)`、`sync_phase: f32`、`mount_socket: Option<(EntityId, u16)>`（动态挂接至坐骑鞍座骨骼索引）。
  - **`GpuDualQuat`（32 B）**：`real: float4` + `dual: float4`，替代部分英雄角色的 64 B `Mat4` 蒙皮调色板（带宽反而减半！）。
  - **轻量化 `GpuMlDeformerModel`**：2 层 FP16 MLP 权重矩阵（输入 $D_{\text{in}} = 4 \times N_{\text{bones}}$ 骨骼局部四元数增量，隐藏层 $H = 64$，输出 $3 \times N_{\text{verts}}$ 稀疏压缩 PCA 基系数 $K = 32$，单只战马模型权重总计不足 **1.5 MiB**）。
- **(c) 核心算法、数学公式与原理解析**
  - **符号对齐双四元数混合（DQS）**：保证四权重混合中所有四元数位于同一半球（$s_k = \operatorname{sign}(\mathbf{q}_{r,0} \cdot \mathbf{q}_{r,k})$），彻底消除马腿膝关节与骑手肩肘弯曲处的体积坍缩：
    $$\hat{\mathbf{q}}_{\text{blend}} = \frac{\sum_{k=0}^3 s_k w_k \hat{\mathbf{q}}_k}{\left\|\sum_{k=0}^3 s_k w_k \mathbf{q}_{r,k}\right\|}$$
  - **PCA-MLP 实时肌肉形变推理**：CPU 仅将每帧骨骼局部旋转差 $\boldsymbol{\theta} \in \mathbb{R}^{D_{\text{in}}}$ 上传，Compute Shader 推理 32 维形变基系数 $\mathbf{c} = \mathbf{W}_2 \operatorname{GELU}(\mathbf{W}_1 \boldsymbol{\theta} + \mathbf{b}_1) + \mathbf{b}_2$，再于蒙皮前叠加 $\mathbf{v}' = \mathbf{v}_0 + \sum_{m=1}^{32} c_m \mathbf{B}_m(\mathbf{v})$（对 30k 顶点战马网格，RTX 5070 仅需 **~0.18 ms**）。
- **(d) 与上下游交互与同步边界**
  - **GT → Worker**：在 `NpcMoverSystem` 之前由 `InteractionIslandSolver` 聚合处于骑乘/互动状态的成对实体，输出对齐后的 `InteractionAlignTarget` 与共享相位；`MLDeformerComputePass` 挂在 `AsyncCompute` 队列于 `VisibilityGeometryPass1` 前完成并由 Timeline Semaphore 同步至图形队列与动态 BLAS Refit。

---

### [P1-6] 3D 光线步进 `VolumetricCloud` 与 `SingleLayerWater` 物理峡湾水体

- **(a) 模块作用与定位**
  - 落点：`crates/render-effects`（新增 3D 体积云 Raymarch + 云影投影 Pass）、`crates/render-material` & `shaders/`（将 `SHADING_WATER` 从不透明 VisBuffer 分离或新增深度后水体透明着色通道）。
  - 彻底摆脱 2D 云层贴片感与“水体不透明如油漆”的局限，再现科维尔寒冷清澈的北欧峡湾水体与厚重层积云天际。
- **(b) 核心数据结构与位布局**
  - **3D 云噪声纹理**：`128³ RGBA8` 低频 Perlin-Worley 形状场（8 MiB）+ `32³ RGB8` 高频侵蚀细节场（96 KiB）+ `512×512 R16F` 云影透射图（供地形与 `160×90×64` 体积雾直接采样）。
  - **单层水体参数 `GpuWaterMedium`（48 B）**：`absorption_rgb: [f32; 3]`（每米吸收系数，北欧冷水偏向吸收红光、透出青蓝深绿）、`scattering_rgb: [f32; 3]`、`phase_g: f32`、`shore_foam_depth_m: f32`、`refraction_ior: f32`。
- **(c) 核心算法、数学公式与原理解析**
  - **3D 体积云双相函数 + 多散射近似**：采用 1/4 分辨率 16 帧棋盘格时域重投影，主光线 32–48 步 + 光源 6 步阴影步进，用双 Henyey-Greenstein 相函数刻画银边前向散射与背光轮廓：
    $$P_{\text{dual}}(\mu) = (1-w)\, P_{\text{HG}}(\mu, g_0) + w\, P_{\text{HG}}(\mu, g_1), \qquad P_{\text{HG}}(\mu, g) = \frac{1-g^2}{4\pi (1 + g^2 - 2g\mu)^{3/2}}$$
    多散射能量以八度递减系数 $(a^n, b^n, c^n)$ 近似，消除厚云底部死黑。
  - **`SingleLayerWater` 水下辐射传输与岸线泡沫**：在独立水体前向通道中，用扰动法线采样水底不透明颜色 $L_{\text{bg}}$ 与线性水深差 $d = \max(0, z_{\text{scene}} - z_{\text{water}})$：
    $$L_{\text{water}} = F(\theta_v)\, L_{\text{refl}} + \big(1 - F(\theta_v)\big) \left[ L_{\text{bg}}\, e^{-\boldsymbol{\sigma}_t d} + \frac{\boldsymbol{\sigma}_s}{\boldsymbol{\sigma}_t} L_{\text{sun+sky}} \big(1 - e^{-\boldsymbol{\sigma}_t d}\big) \right]$$
    同时利用 $f_{\text{shore}} = \operatorname{smoothstep}(d_{\text{foam}}, 0, d) \cdot \text{noise}(\mathbf{p}_{xz}, t)$ 自动在木栈桥桩基与沿岸礁石周围生成动态白沫。
- **(d) 与上下游交互与同步边界**
  - `VolumetricCloudShadowPass` 运行于 `AsyncCompute`（每帧前半段），在 `VolumetricFogInjectPass` 与 `DirectLighting` 读取前通过 RDG 屏障汇合；`SingleLayerWaterPass` 插入在 `DirectLighting + IndirectResolve` 之后、`SkyEffectsComposite` 之前，直接复用已解析的场景不透明颜色和 `VisBuffer64` 还原深度。

---

### [P2-7] `LumenPT` 统一路径追踪模式、GGX 粗糙反射重采样与 `Substrate` 多层材质

- **(a) 模块作用与定位**
  - 落点：`crates/render-lighting`、`crates/render-effects/src/reflections.rs`、`crates/engine-assets/src/material_graph.rs`、`crates/render-material`。
  - 对标本地 `UE 6.0` 渲染演进主线（详见 [03 几何/材质](03-geometry-material-shadow-rhi.md) 与 [04 光照/后处理](04-lighting-lumen-lumenpt-megalights-post.md)），补齐粗糙反射物理一致性与复杂分层材质的最后一公里。
- **(b) 核心数据结构与位布局**
  - **2-Slab 轻量化 Substrate 载荷（拓展 `GpuMaterial` 16 B）**：`top_slab_albedo_cov: u32`（`RGBA8`：顶层颜色与覆盖度，如薄雪/泥膜/湿水膜）、`top_slab_rough_mfp: u32`（顶层粗糙度 + 平均自由程 MFP 厚度）、`fuzz_color_rough: u32`（北欧毛皮/粗呢织物绒毛波瓣 `Charlie` Sheen）。
  - **双路径反射历史**：在 `render-effects/src/reflections.rs` 新增 `ReflSurfaceHistory` 与 `ReflVirtualHitHistory` 双时间缓冲区。
- **(c) 核心算法、数学公式与原理解析**
  - **Bounded VNDF 粗糙反射采样**：替代当前镜轴单方向追踪，按可见微表面法线分布 $D_{\text{VNDF}}(\mathbf{h}; \mathbf{v}, \alpha)$ 生成随机出射方向 $\boldsymbol{\omega}_r$，结合反射交点深度 $t_{\text{hit}}$ 计算虚拟反射点重投影并按粗糙度自适应混合表面/虚拟双历史，彻底消除湿润鹅卵石路面火把倒影的拉丝断层。
  - **双层 Slab 能量守恒竖直复合**：顶层介质（覆盖率 $\beta$、厚度 $h$、消光 $\boldsymbol{\sigma}_t$）对底层辐射 $L_{\text{bottom}}$ 的透射调制：
    $$L_{\text{total}} = L_{\text{top}} + (1 - \beta)\, L_{\text{bottom}} + \beta\, T_{\text{top}}(\boldsymbol{\omega}_i, \boldsymbol{\omega}_o)\, L_{\text{bottom}}, \qquad T_{\text{top}} = \exp\!\left(-\boldsymbol{\sigma}_t h \left(\frac{1}{\mu_i} + \frac{1}{\mu_o}\right)\right)$$
  - **UE6 `LumenPT` 风格统一路径追踪实验开关**：复用本引擎已有的 `WorldCache`（`world_cache_update.slang`）作为路径尾端辐射缓存，在支持 `VK_NV_ray_tracing_invocation_reorder`（SER）的 GPU 上提供 1-spp 统一直接+间接路径追踪参考/高画质模式。
- **(d) 与上下游交互与同步边界**
  - `MaterialBin` 保持现有 7 桶零膨胀，`PBR_EXTENDED` 桶按位掩码动态触发 2-Slab 与 Fuzz 求值；粗糙反射重采样与 `Gi12` 共享同一份只读 `WorldCache` 与 `RadianceCache`，零额外内存翻倍。

---

## 4. 立即落地实践 —— 用 Blender 5.3.1 构建仿《巫师 4》科维尔港镇演示场景 `scenes/kovir` 的完整蓝图

> **核心设计原则**：本章设计的 **`scenes/kovir`（Crate 名 `scene-kovir`）** **100% 立足于本引擎今日已存在的全部能力**（`.ndag` v12 + 12 骨风动 SGGX 松林 + `SHADING_TERRAIN` 积雪山体 + `SHADING_WATER` 峡湾水面 + `MegaLights` 火把/铁匠炉 + `160×90×64` Froxel 体积雾 + 多骨架 `set_locomotion_for_skeleton` + `AgentSets`/`NpcMoverSystem` 64 村民并行驱动 + Blender 5.3.1 无头导出管线），无需等待第三章的任何引擎新特性即可**立即动手构建并直接拍出高水准 Vulkan 实机画面**！同时，所有坐标、材质接口与骨架命名均预留升级槽位，待 P0/P1 能力落地后可无缝吃上地形 RVT、XPBD 披风、SingleLayerWater 与 TSR/ACES 2.0。

### 4.1 地理与空间分区布局

- **坐标系与尺度约定**：
  - 沿用 `scenes/afterlight/src/lib.rs:47` 的标准坐标变换：Blender Z-up（单位：米）导出为 `district.json`，Rust 加载时统一经 `yup([x, y, z]) = (x, z, -y)` 转入引擎 Y-up 世界空间。
  - **世界总范围**：`1,200 m × 1,200 m`（$X \in [-600, 600], Z \in [-600, 600]$），主演出精细带为 `480 m × 360 m`（涵盖松林古道、木桥溪涧、瓦尔德雷斯特港镇与近岸栈桥），外围铺设高耸冰川雪峰与开阔峡湾，确保任意镜头（包括 135 m 高空全景）零世界边界穿帮。
  - **流送分区配置（`scenes/kovir/scene.json`）**：沿用 `chunk_size_m = 48`、`active_radius_m = 96`、`prefetch_radius_m = 176`、`proxy_radius_m = 360`、`elevated_horizon.max_radius_m = 820`、`representation = { leaf_m: 128, levels: 3, aggregate_m: 112, max_error_px: 0.85 }`。

```mermaid
flowchart TB
  subgraph NORTH["远景北翼: 科维尔冰川雪山脊 (Z in -580..-180, Y = 85..260 m)"]
    PEAK["锯齿冰川雪峰 + SHADING_TERRAIN 自动48m雪线 + horizon=true"]
  end

  subgraph ZONE_A["A区: 科维尔针叶松林山谷古道 (X in -220..-40, Z in -120..80, Y = 14..42 m)"]
    TRAIL["蜿蜒林间泥土古道 + 伐木路标 + 冰川苔藓玄武岩悬崖"]
    FOREST["高密北欧冷杉/云杉林 (wind=true + FOLIAGE + SGGX 4x4x4 体素砖)"]
    BRIDGE["溪涧粗木拱桥 (X = -48, Z = -6, Y = 13.5 m) — Act I -> Act II 转折点"]
  end

  subgraph ZONE_B["B区: 瓦尔德雷斯特 (Valdrest) 北欧原木石砌渔港集市 (X in -40..110, Z in -70..90, Y = 2.5..14 m)"]
    GATE["镇口木栅哨卡与石阶坡道 (X = -28, Z = -2)"]
    MARKET["中心湿鹅卵石集市广场: 鱼鲜/果蔬木箱/毛皮/药草布篷摊位 + 64名Villager"]
    FORGE["半开放铁匠铺 (X = 18, Z = 14): 炭火熔炉 EMITTER + 阴影局部光 + 铁砧兵器架"]
    HALL["阶梯坡顶北欧长屋与陡坡木瓦民居 (龙首脊饰 + 石砌地基 + 暖窗 EMITTER)"]
    TOWER["港口石砌瞭望灯塔 (X = 88, Z = -36, 顶高 Y = 28 m, horizon=true)"]
    DOCK["木栈桥码头与防波堤 (X = 68..112, Z = -18..48, Y = 1.8 m)"]
  end

  subgraph ZONE_C["C区: 科维尔峡湾冷水海域 (X in 85..600, Y = 0.0 m)"]
    SHIPS["维京双翘渔船与商船停泊群 (随波微摆/缆绳系桩)"]
    WATER["FjordWater (SHADING_WATER 6频段定向波纹 + 天空/灯火混合反射)"]
  end

  PEAK -.-> FOREST
  PEAK -.-> HALL
  TRAIL --> BRIDGE
  FOREST --> TRAIL
  BRIDGE -->|"KelpieRider 策马出林 (gallop -> trot)"| GATE
  GATE --> MARKET
  MARKET --> FORGE
  MARKET --> HALL
  MARKET --> DOCK
  DOCK --> TOWER
  DOCK --> SHIPS
  SHIPS --> WATER
```

#### 三大区域精确空间与资产量化预算表

| 分区 | 引擎世界坐标范围 `(X, Z)` | 海拔高度 `Y` | 关键原型模型（Blender 库） | 放置实例估算 | 源三角形估算（展开前 / 展开后） |
| --- | --- | --- | --- | ---: | ---: |
| **A. 科维尔针叶松林山谷** | `[-220, -40] × [-120, 80]` | `14 ~ 42 m` | 3 变体高大挪威云杉（16–24 m）、2 变体年轻冷杉、林下蕨丛与灌木、苔藓玄武岩崖壁与巨石、木拱桥、溪涧急流带、木路标 | ~1,450 株树 + ~620 岩石灌木 | `1.35 M` / `~420 M` |
| **B. 瓦尔德雷斯特渔港集市** | `[-40, 110] × [-70, 90]` | `2.5 ~ 14 m` | 4 类北欧尖顶木瓦长屋/民居、铁匠铺与熔炉、石砌瞭望灯塔、6 类布篷集市摊位（含鱼篓/果箱/桶/武器架）、石砌防波堤、木栈桥、松明火把柱与悬灯 | ~28 栋建筑 + ~42 摊位 + ~1,100 道具 + 128 盏灯 | `1.85 M` / `~145 M` |
| **C. 峡湾水体与雪山环廊** | 全域 `[-600, 600]²` | 水 `0.0 m`；峰 `85 ~ 260 m` | 3 类维京式双翘渔船/商船、分块峡湾地形与雪峰环廊网格、`FjordWater` 连续水面瓦片 | ~14 艘船 + 64 块地貌块 | `0.95 M` / `~35 M` |
| **动态角色（双骨架）** | 古道 → 集市 → 码头 | 沿碰撞面贴地 | `KelpieRider`（1 名主角骑手+战马）+ `Villager`（默认 64 名，4 种材质变体） | 65 个动态骨骼实体 | `0.18 M` / `~4.8 M` |
| **场景合计** | `1,200 m × 1,200 m` | `0 ~ 260 m` | 约 48 个原型模型（打包为 8 个 `.glb` 库） | ~3,350 静态行 + 65 角色 + 128 灯 | **`4.33 M` 唯一 / `~605 M` 展开** |

---

### 4.2 双骨架系统与 `MotionBank` 动画库工程设计

本引擎已在 `crates/engine-runtime/src/scene.rs:113` 提供 `SceneBuilder::set_locomotion_for_skeleton(rig, bank, stack)`，且 `crates/engine-runtime/src/runtime/animation.rs:112` 按 `same_skeleton` 对同帧所有角色自动分批并绑定各自的 `SkeletonBankBinding`。因此 `scenes/kovir/src/actors.rs` 可**原生并行运行两套完全不同的骨架**！

#### 4.2.1 骨架一：`KelpieRider`（策马猎魔人一体化 26 关节平滑蒙皮骨架）

> **工程权衡说明**：由于 P1-5 的真双角色耦合 `InteractionIsland` 尚未落地，采用 **26 关节人马一体化复合骨架** 是今日 100% 稳定、零抖动、且完全保留精确前后帧蒙皮运动矢量的最佳实践；待 P1-5 落地后可将 `rider_pelvis` 以上子树无缝拆分为独立实体并通过 `mount_socket` 挂接至 `horse_chest`。

- **26 关节父先子后层级表**（严格满足 `library.rs:140` 索引递增校验，上限远小于 `GpuDrawInstance` 的 255 关节限制）：

| 关节索引 | 关节名称 | 父关节 | 功能定位与蒙皮权重策略 |
| :-: | --- | --- | --- |
| `0` | `pelvis` | `None` | 战马腹腔重心根骨骼（$Y \approx 1.24\text{ m}$），承载疾驰俯仰与弹跳 |
| `1..3` | `horse_chest`, `horse_neck`, `horse_head` | `0 → 1 → 2` | 战马前胸、长颈与马头（含笼头/马耳/额鬃），**2–3 权重平滑过渡**防折痕 |
| `4..5` | `horse_tail_1`, `horse_tail_2` | `0 → 4` | 两段式飘动马尾链，按步态速度叠加延迟相位正弦摆动 |
| `6..8` | `fl_upper`, `fl_lower`, `fl_hoof` | `1 → 6 → 7` | 战马左前肢三节（肩肱 → 腕骨 → 马蹄），平滑关节权重 |
| `9..11` | `fr_upper`, `fr_lower`, `fr_hoof` | `1 → 9 → 10` | 战马右前肢三节 |
| `12..14` | `bl_upper`, `bl_lower`, `bl_hoof` | `0 → 12 → 13` | 战马左后肢三节（股骨 → 飞节 → 马蹄） |
| `15..17` | `br_upper`, `br_lower`, `br_hoof` | `0 → 15 → 16` | 战马右后肢三节 |
| `18..20` | `rider_pelvis`, `rider_spine`, `rider_head` | `1 → 18 → 19` | 骑手骨盆（坐于马鞍）、上躯干（斜背银剑+钢剑双剑鞘）、头部（银灰束发） |
| `21..22` | `rider_arm_l`, `rider_arm_r` | `19`, `19` | 骑手双臂（微曲持缰绳，随马颈节奏轻微缓冲） |
| `23..24` | `rider_leg_l`, `rider_leg_r` | `18`, `18` | 骑手双腿（夹紧马腹踏于马镫） |
| `25` | `cloak_tail` | `19` | 旅人斗篷/披风中后摆动骨骼（在无 XPBD 下模拟高速策马时披风向后翻飞） |

> 注：精确计数为 $1 + 3 + 2 + 12 + 3 + 2 + 2 + 1 = \mathbf{26}$ 个关节。所有马躯干、肩颈与披风顶点在 Blender 中按骨骼距离自动写入平滑 2–4 权重（总和严格归一化），直接发挥引擎 `GpuSkinVertex`（8 B，4 权重精确和量化）的完整能力，彻底告别刚性分段拼装感。

- **`KelpieRider` 动画库（`assets/kovir/kelpie_rider/`）二进制规格**（严格匹配 `crates/engine-uaf/src/motion_bank/library.rs:142`）：
  - 每帧浮点宽度 $W = 28 + 4 \times 26 = 132\text{ floats} = \mathbf{528\text{ B/frame}}$（前 12 floats 为 `0.2s / 0.4s / 0.6s` 未来轨迹，中间 12 floats 为前后蹄位置与速度，第 24 float 为航向，25–27 为根偏移，28–131 为 26 关节局部四元数 `(x,y,z,w)`）。
  - 3 套 30 Hz 无缝循环步态：
    1. `idle_01`（120 帧 = 4.0 s，$v = 0\text{ m/s}$）：战马胸腔呼吸起伏、低头甩鬃、马尾轻扫、骑手左右环视；
    2. `trot_01`（24 帧 × 4 = 96 帧，$v = 3.2\text{ m/s}$）：对角二拍小跑（左前+右后同步落地），适合过木桥与穿行集市；
    3. `gallop_01`（18 帧 × 6 = 108 帧，$v = 7.2\text{ m/s}$）：非对称四拍疾驰（左后 → 右后 → 左前 → 右前 → 凌空悬停期），马背剧烈俯仰、骑手前倾压鞍、披风高扬，用于 Act I 林间冲刺！
  - `poses.bin` 总大小：$324 \times 528 = 171,072\text{ B}$（167.1 KiB）。
  - **骑行控制状态机 `RiderRouteBehavior`**：实现 `AgentBehavior`，沿预设多段样条路点推进：林间古道段下发 `speeds = (7.2, 7.2)` + `clip = ("gallop", 7.2)` → 临近木桥与镇口自动减速为 `speeds = (3.2, 3.2)` + `clip = ("trot", 3.2)` → 抵达集市中心铁匠铺前短暂停驻 3.5 秒下发 `clip = ("idle", 0.0)` 勒马张望 → 继续缓步绕港口栈桥折返循环。

#### 4.2.2 骨架二：`Villager`（中世纪北欧村民/商人/卫兵 13 关节人形骨架）

- **13 关节父先子后层级表**（精准对齐 `SkeletonBankBinding` 的语义标签，自动激活 `FullBodyRig` 2-Bone 腿部锁脚 IK）：
  - `0: pelvis` → `1: spine` → `2: head`
  - `1: spine` → `3: upperarm_l` → `4: lowerarm_l`、`5: upperarm_r` → `6: lowerarm_r`
  - `0: pelvis` → `7: thigh_l` → `8: calf_l` → `9: foot_l`、`10: thigh_r` → `11: calf_r` → `12: foot_r`
- **多职业外观复用策略**：全部 64 名（或 `--npcs N`）NPC 共享同一 13 关节骨架与 `MotionBank`，在 Blender 中导出 4 个低开销材质变体组合（深棕皮袄渔夫、赭红粗呢摊贩、冷灰锁子甲港口卫兵、墨绿兜帽旅人），极大提升集市色彩层次同时零增加骨骼绑定开销。
- **`Villager` 动画库（`assets/kovir/villager/`）二进制规格**：
  - 每帧浮点宽度 $W = 28 + 4 \times 13 = 80\text{ floats} = \mathbf{320\text{ B/frame}}$；
  - 2 套 30 Hz 循环：`idle_01`（180 帧，摊位叫卖/暖手张望）+ `walk_01`（192 帧，自然步行 $v \in [0.95, 1.35]\text{ m/s}$）；
  - `poses.bin` 总大小：$372 \times 320 = 119,040\text{ B}$（116.25 KiB）。
- **64 名 NPC 分布**：集市主街与摊位通道 34 名、铁匠铺与长屋石阶 14 名、木栈桥码头与渔船旁 16 名（均配备对应坡道支撑碰撞盒，并设置 `DrawDistance::new(240.0, 340.0)`）。

---

### 4.3 材质、程序化 PBR 纹理与北方黄金时刻光照设计

#### 4.3.1 8 套程序化 PBR 纹理集与材质映射表

由 `scenes/kovir/blender/surfaces.py` 利用 Blender 5.3.1 内置 NumPy 无头生成 8 套无缝 `1024×1024`（路面与树皮为 `2048×2048`）贴图，输出至 `assets/kovir/maps/*_{color,normal,orm}.png`，由引擎自动烘焙为 `VTEX v5` 虚拟纹理：

| 材质名 | 着色模型 `ShadingModel` | 贴图集 / 物理参数 | 引擎附加标签与光学层（`OpticalLayers`） | 视觉角色 |
| --- | --- | --- | --- | --- |
| `PineBark` | `PBR` | `pine_bark`（粗糙度 `0.92`） | 随树干一起绑定 `wind: true` 12 骨蒙皮 | 纵裂鳞片状北方冷杉树皮 |
| `PineNeedle` | `FOLIAGE` | 程序化深青冷杉绿 + 顶梢微霜 | `DOUBLE_SIDED` + `wind: true` + `ALLOW_VOXEL_FALLBACK` + `subsurface: 0.25` | 树冠微几何与远景 SGGX `4×4×4` 体素砖 |
| `KovirTerrain` | `TERRAIN` | `mossy_basalt` + `mud_trail` + `snow_crust` | `MAT_FLAG_TRIPLANAR_LAYERS`（48 m 以上平缓区自动覆雪） | 山谷崖壁、远景冰川雪峰 |
| `WetCobble` | `PBR` | `wet_cobble`（粗糙度 `0.58`） | `clearcoat: 0.30, coat_roughness: 0.15` | 瓦尔德雷斯特集市海雾潮湿鹅卵石街面（映出火把与天空倒影） |
| `WeatheredWood` | `PBR` | `weathered_timber`（粗糙度 `0.84`） | 普通高光衰减 | 北欧原木长屋、木瓦屋顶、木拱桥、栈桥码头、维京船体 |
| `MarketCloth` | `PBR` | `wool_cloth`（4 色变体，粗糙度 `0.88`） | `DOUBLE_SIDED` + `subsurface: 0.14` | 集市布篷、风幡、村民披风与毛呢服饰 |
| `ForgedIron` | `PBR` | `forged_iron`（金属度 `0.86`, 粗糙度 `0.42`） | `anisotropy: 0.45` | 铁匠铺武器、铁砧、船锚、猎魔人双剑（钢剑+银剑） |
| `FjordWater` | `WATER` | 无贴图（6 频段定向波纹） | `water: [0.68, 0.42, 0.0, 0.0]` + `optics: { ior: 1.333 }` | 科维尔深冷峡湾水面反射与微浪泡沫 |
| `ForgeEmber` / `TorchFlame` / `HearthWindow` | `EMITTER` | 暖炽橙红 / 琥珀窗光 | `radiance: [14.0, 3.8, 0.6]` / `[9.5, 4.2, 1.1]` / `[2.4, 1.3, 0.6]` | 熔炉炭火、火把火舌、长屋透光暖窗（配套阴影点光喂给 MegaLights） |

#### 4.3.2 北方黄金时刻光照与峡湾晨雾参数（`scenes/kovir/src/sky.rs`）

为了最大化展现“冷冽北欧高纬空气 × 低角度琥珀斜阳 × 集市暖橙火光”的电影反差，默认锁定太阳时刻为 **`hour = 16.85`**（太阳仰角约 $14^\circ$，方位角斜照自西南山谷背后，穿过松林拉出斜向体积光柱并把瓦尔德雷斯特港镇半数置于峡湾冷蓝阴影中，凸显集市火把与铁匠炉火）：

- **主方向光（太阳）**：低仰角暖琥珀色 `[1.0, 0.72, 0.44]`，功率 `3.6`，开启 `casts_shadows: true`（默认 `--shadows auto` 走硬件光追软阴影，避免 VSM 在高密松林上的额外开销）。
- **集市局部阴影光（128 盏，喂给 `MegaLights`）**：
  - 铁匠铺熔炉 2 盏高权重点光（`color = [1.0, 0.36, 0.08]`, `power = 26.0`, `reach = 18.0 m`, `shadows = true`）；
  - 镇口哨卡、集市摊位、木栈桥火把柱与悬灯约 84 盏（`color = [1.0, 0.56, 0.22]`, `power = 5.5~9.0`, `reach = 11.0~14.0 m`, 主通道关键火把 `shadows = true` 共约 52 盏）；
  - 长屋窗口溢光与港口灯塔顶部巨型篝火 42 盏（灯塔篝火 `power = 48.0`, `reach = 36.0 m`, `shadows = true`，在 200 m 外清晰可见）。
- **大气与 160×90×64 Froxel 体积雾初值（`RenderConfig::atmosphere`）**：
  - `fog_height_params = [0.0014, 0.0046, 2.5, 0.055]`（贴近峡湾海面形成轻盈低空海雾，海拔升高后迅速清澈）；
  - `fog_extent = [45.0, 0.024, 380.0, 0.62]`（较高前向各向异性 $g = 0.62$，强化阳光穿林的丁达尔光束）；
  - `fog_albedo_and_aerial = [0.58, 0.69, 0.84, 0.65]`（北欧高纬冷青空气透视）；
  - `mist_band_params = [14.0, 12.0, 8.0, 96.0]`、`mist_density_and_globals = [0.006, 0.015, 1.0, 0.35]`；
  - `horizon_haze = [260.0, 560.0, 240.0, 0.04]`、`cloud_layer = [950.0, 320.0, 0.52, 1.45]`；
- **地表三平面积雪线参数（`RenderConfig::world_surface`）**：
  - `coat_altitude = [48.0, 115.0, 0.88, 1.0]`（海拔 48 m 起渐进积雪，115 m 以上雪峰完全覆盖）、`coat_tint_rough = [0.88, 0.92, 0.97, 0.42]`、`strata_tint_strength = [0.42, 0.45, 0.50, 0.72]`。

---

### 4.4 电影级 90 秒五幕巡游镜头轨道设计

完整复刻《巫师 4》UE 5.6 演示从林间幽径到港镇豁然开朗的叙事运镜（`scenes/kovir/scene.json` `tour_seconds = 90.0`，`fov_y_degrees = 52.0` 更具电影长焦压缩感，`near = 0.08`）：

| 幕次 | 进度区间 `t` | 镜头路径与高度 | 画面构图焦点（致敬演示名场面） | 核心验证子系统 | `--at` 验收点 |
| :-: | :-: | --- | --- | --- | :-: |
| **Act I：松林疾驰** | `0.00 → 0.22` | 紧贴山谷古道低机位（离地 `1.6–2.4 m`）沿 `(-175, 22, -48) → (-62, 16, -12)` 跟拍 | 策马 `KelpieRider` 从高密冷杉松林间疾驰穿出，黄金斜阳穿透针叶打出长光柱 | 12 骨风动松林 + `gallop` 蒙皮运动矢量 + Froxel 丁达尔光柱 | `0.08` |
| **Act II：出林瞰港** | `0.22 → 0.42` | 掠过溪涧木桥后平滑攀升至山坡观景位 `(-32, 26, -18)` 俯瞰东南方 | 眼前豁然开朗：瓦尔德雷斯特尖顶长屋群、石砌灯塔、维京渔船、峡湾海雾与远景雪峰同框 | 3 级 HLOD + SGGX 体素远景松林 + `SHADING_TERRAIN` 48 m 雪线 | `0.32` |
| **Act III：集市烟火** | `0.42 → 0.68` | 俯冲至人眼高度（`1.75 m`）穿行石板集市主街 `(0, 8.2, 2) → (26, 6.4, 16) → (52, 4.2, 12)` | 近距离掠过铁匠铺熊熊炉火、布篷摊位、湿润石板倒影与 64 名巡游 `Villager` + 缓步入镇的 `KelpieRider` | `MegaLights` 52 盏阴影局部光 + `Gi12` 暖光反弹 + 双骨架并行动画 | `0.55` |
| **Act IV：峡湾渔港** | `0.68 → 0.84` | 沿木栈桥低掠 `(68, 3.2, 10) → (104, 2.4, -14)`，贴近海面回望灯塔与渔船 | 维京双翘渔船剪影、木栈桥火把在 `FjordWater` 冰冷波纹上的拉长倒影 | `SHADING_WATER` 6 频段波纹 + 混合水面反射 + 港湾海雾 | `0.76` |
| **Act V：科维尔全景** | `0.84 → 1.00` | 绕石砌灯塔螺旋升空至 `(142, 135, -72)` 远眺西方整片山谷后平滑回环 | 鸟瞰 1.2 km 冰川峡湾、整片连绵风动针叶林海与集市万家暖灯 | `elevated_horizon` 820 m 视距拓展 + 全局零溢出与流送平滑度 | `0.92` |

---

### 4.5 Blender 5.3.1 无头管线与 Rust 工程集成步骤

#### 4.5.1 目录与模块规划（完全镜像 `scenes/afterlight` 成熟范式）

```text
scenes/kovir/
├── Cargo.toml                 # 依赖与 scene-afterlight 对齐
├── scene.json                 # 流送分区、默认 npcs=64、90s 五幕巡游相机轨
├── cameras/
│   ├── forest-ride.json       # Act I 穿林骑马特写测试轨
│   ├── market-forge.json      # Act III 铁匠铺与集市多光源测试轨
│   └── fjord-overlook.json    # Act II/V 峡湾与雪山全景测试轨
├── blender/
│   ├── build.py               # 无头入口：生成 maps/ + 8 个 GLB + district.json + 双 MotionBank
│   ├── catalog.py             # 复用 Catalog/Assembly，新增 multi-rig 导出校验
│   ├── surfaces.py            # 8 套程序化 PBR 纹理（NumPy）+ 材质调色板与 OpticalLayers
│   ├── terrain.py             # 科维尔山谷、溪涧、阶梯港地基、远景雪山与 FjordWater 水面
│   ├── conifers.py            # 3+2 变体高精北欧冷杉/云杉、灌木蕨类、苔藓玄武岩崖壁
│   ├── architecture.py        # 北欧尖顶木瓦长屋、铁匠铺与熔炉、石砌瞭望灯塔、镇口木栅
│   ├── harbor.py              # 木栈桥码头、石防波堤、维京双翘渔船/商船、集市布篷摊位与火把道具
│   ├── kelpie_rider.py        # 26 关节人马复合骨架 + 4 权重平滑蒙皮 + idle/trot/gallop 导出
│   ├── villager.py            # 13 关节北欧村民骨架 + 4 材质变体 + idle/walk 导出
│   ├── world_layout.py        # A/B/C 三区组装、灯位、骑行路线与 64+ 村民路线清单
│   └── check_tour.py          # 离线巡游镜头防穿模与净空校验脚本
└── src/
    ├── lib.rs                 # SceneRegistry 注册 ("kovir")、district.json 展开与分块发布
    ├── library.rs             # GLB 导入、风动树干/树冠共享包围盒 12 骨蒙皮、多材质加载
    ├── actors.rs              # 双骨架注册（KelpieRider + Villager）与 RiderRouteBehavior / VillagerBehavior
    └── sky.rs                 # 北方黄金时刻时钟、太阳方向光与峡湾晨雾/雪线配置
```

#### 4.5.2 工作区三处最小集成改动

1. 根 [`Cargo.toml`](../../Cargo.toml) 的 `[workspace].members` 增加 `"scenes/kovir"`；
2. [`apps/citadel-studio/Cargo.toml`](../../apps/citadel-studio/Cargo.toml) 的 `[dependencies]` 增加 `scene-kovir = { path = "../../scenes/kovir" }`；
3. [`apps/citadel-studio/src/packages.rs`](../../apps/citadel-studio/src/packages.rs) 的 `catalog()` 注册 `scene_kovir::register(&mut registry)?;`（并更新该文件内单测的 `discovered.len()` 断言）。

#### 4.5.3 一键无头构建、烘焙、实拍与基准验收命令（PowerShell）

```powershell
$blender = 'blender.exe'
$source  = 'scenes/kovir/blender'
$studio  = '.\target\release\citadel-studio.exe'
$out     = 'target/kovir-review'
New-Item -ItemType Directory -Force -Path $out | Out-Null

# 1. Blender 5.3.1 无头导出全部 PBR 贴图、8 个 GLB 库、双 MotionBank 与 district.json
& $blender -b --factory-startup --disable-autoexec --python-exit-code 1 `
    -P "$source/build.py" -- --blend "$out/Kovir.blend"
& $blender -b --disable-autoexec "$out/Kovir.blend" --python-exit-code 1 `
    -P "$source/check_tour.py"

# 2. 编译 Release Studio 并离线烘焙 NDAG v12 (含 SGGX 体素松林) 与 VTEX v5
cargo build --release --locked -p citadel-studio
& $studio --scene kovir --bake-dags

# 3. 拍摄五幕标志性静帧 (1080p，锁定北方黄金时刻 16.85 时，开启体积雾与云影)
& $studio --scene kovir --width 1920 --height 1080 --hour 16.85 `
    --fog scene --clouds scene --npcs 64 `
    --shots "$out/shots" --at 0.08 --at 0.32 --at 0.55 --at 0.76 --at 0.92

# 4. 性能、显存与流送全链路压测 (600 帧 + GPU 分项耗时 + 资源生命周期校验)
& $studio --scene kovir --width 1920 --height 1080 --hour 16.85 `
    --fog scene --clouds scene --npcs 64 --benchmark 600 `
    --gpu-profile "$out/gpu-1080p.csv" --gpu-overlap `
    --gpu-memory-report "$out/mem-1080p.csv" --stream-report "$out/stream-1080p.csv" `
    --validate-resources

# 5. 录制 30 FPS / 30 秒实机巡游展示短片
& $studio --scene kovir --width 1920 --height 1080 --hour 16.85 `
    --fog scene --clouds scene --npcs 64 `
    --record-video "$out/kovir_showcase.mp4" --fps 30 --seconds 30
```

---

### 4.6 量化性能、显存与视觉验收目标

基于本机 RTX 5070 12 GB 上 Afterlight（14.43 亿实例三角、13,992 盏灯，1080p 均帧 6.48 ms / 146.95 FPS，峰值局部显存 2,031 MiB）的实测基线，为 `scenes/kovir` 设定如下**严格可量化的上线门槛**：

| 验收维度 | 1080p（`1920×1080`）目标 | 1440p（`2560×1440`）目标 | 判定方式 |
| --- | --- | --- | --- |
| **整帧吞吐（开启雾+云+64 NPC+双骨架）** | **$\ge 95\text{ FPS}$**（`Graphics_mean` $\le 9.5\text{ ms}$） | **$\ge 65\text{ FPS}$**（`Graphics_mean` $\le 14.2\text{ ms}$） | `--benchmark 600 --gpu-profile` |
| **峰值本地显存（`peak_local_MiB`）** | **$\le 2,400\text{ MiB}$** | **$\le 2,850\text{ MiB}$** | `--gpu-memory-report` |
| **流送与剔除健壮性** | `ndag_overflow_frames = 0`、`shadow_overflow_frames = 0`、`WorldCell_failed = 0` | 同左，全巡游 HLOD 误差 $\le 0.85\text{ px}$ | `--stream-report` |
| **资源与渲染图合法性** | 0 泄漏、0 未初始化读取、0 屏障违例 | 同左 | `--validate-resources` |
| **五幕实拍画面审查清单** | ① Act I 针叶松林枝干清晰且无穿模、阳光光柱可见；② Act II 港镇与雪峰 48 m 雪线自然无空洞；③ Act III 铁匠炉火/火把暖光照亮湿鹅卵石与周围村民，双骨架动作自然；④ Act IV 峡湾水波与栈桥倒影连贯无噪点爆炸；⑤ Act V 升空无远景截断 | 叠加 `--flicker-audit` 确认静止帧严重亮度反转像素与 Afterlight 同级 | `--shots` 人工与指标双审 |

---

## 5. 真机落地实测与视觉诚实复盘（`scenes/kovir`）

我们已基于上述蓝图使用本机 **Blender 5.3.1**（[build.py](../../scenes/kovir/blender/build.py)）生成全套 `assets/kovir/` 资产并实现工作区场景包 [scene-kovir](../modules/scene-kovir.md)（已接入 `citadel-studio --scene kovir`），在 **RTX 5070**（Release 1280×720 Overlap + `--validate-resources`）完成真机实测与 5 幕日/夜实拍抓帧：

| 实测指标 | Kovir · Valdrest Fjord（实机结果） |
| --- | --- |
| **场景几何规模** | 76 个模型、188,706 唯一源三角形、2,210 个实例（4.64M 源三角形）、1,393 株 12 骨风动针叶林、34 盏局部火光（21 盏投射阴影） |
| **双骨架动画规模** | 65 名活跃 UAF 蒙皮角色（26 关节 `KelpieRider` 战马+猎魔人疾驰/小跑/待机 + 64 名 13 关节北欧村民/商人 2-Bone IK 步行） |
| **120 帧 Overlap 吞吐** | **118.2 FPS（8.46 ms/帧）**：GT `0.34 ms` · RT `1.19 ms` · RHI `0.48 ms` · Graphics `8.24 ms` · AsyncCompute `0.23 ms` |
| **显存与资源校验** | 活跃显存 `1,506 MiB`（RT 显存仅 `28.2 MiB`、RDG 动态瞬态堆省 `42.09 MiB`）；`--validate-resources` 130 次提交 **`faults: 0`、`live: 0`** |
| **实拍静帧产物** | 黄金午后：[shot_00.png](../../captures/kovir/shots/shot_00.png)（骑马穿松林）、[shot_01.png](../../captures/kovir/shots/shot_01.png)（木桥俯瞰集市与峡湾）、[shot_02.png](../../captures/kovir/shots/shot_02.png)（摊位与铁匠铺）、[shot_03.png](../../captures/kovir/shots/shot_03.png)（码头与积雪冷杉林）、[shot_04.png](../../captures/kovir/shots/shot_04.png)（雪峰全景）；港口夜景：[night/shot_01.png](../../captures/kovir/night/shot_01.png) |

### 实拍画面暴露的真实差距（诚实对照《巫师 4》演示）
1. **引擎底层光追/渲染能力已过关**：硬件光追阴影 + MegaLights 湿鹅卵石火光反射 + GI12 间接反弹 + 4 层三平面自动雪线 + `TOP_COAT` 积雪针叶林 + 双骨架 UAF 在 118 FPS 下稳定无错，证明核心渲染与模拟管线具备扎实承载力。
2. **与官方演示的视觉分水岭集中在 6 项硬缺口**（肉眼在实拍图中清晰可见）：
   - **资产精度差**：纯 Python 几何原语生成的角色、马匹与陶罐呈明显低多边形风格化，距离 ZBrush 雕刻 + 摄影测量扫描资产（数百万面微雕与 4K 贴图）有数量级差距；
   - **布料与毛发缺失**：披风、布篷与马鬃为刚体/静态切片，缺乏 `ChaosCloth` XPBD 实时风动褶皱与 `HairStrands` 纤丝毛发；
   - **火焰与体积云缺失**：火盆仍是发光椭球体，缺 GPU 流体/序列帧火焰烟雾粒子与 3D `VolumetricCloud` 投射云影；
   - **水体与地形细节**：峡湾水缺少 `SingleLayerWater` 深度吸收折射与岸线浪花，地形道路缺少 `Nanite Tessellation` 微置换与车辙泥泞贴花；
   - **人群互动与肌肉形变**：64 名村民仅沿固定车道巡游（广场偶发擦身穿模），缺少 `MassCrowd` CPA 预测避让、`SmartObjects` 翻箱物理互动以及 `MLDeformer` 马匹肌肉滑动形变；
   - **跨厂商超分与色彩**：缺少原生 TSR 抗闪烁超分与 ACES 2.0 / 电影景深运镜。

---

## 6. 结语：分阶段推进路线图

1. **第一阶段（已完成）**：落地 `scenes/kovir`（`scene-kovir`）并在 RTX 5070 上跑通 118.2 FPS 与零错误校验，建成可复现的视觉与性能试验场。
2. **第二阶段（P0 三大画质分水岭改造）**：在 `scenes/kovir` 上依次落地 **P0-1 高度图地形+RVT+贴花**、**P0-2 实时 XPBD 布料（披风/旗帜/布篷）+毛发卡片** 与 **P0-3 跨厂商原生 TSR + ACES 2.0**——每项改造立即可用 `kovir` 五幕 `--shots` 量化肉眼提升。
3. **第三阶段（P1/P2 次时代演进）**：引入 **P1-4 300 人 MassCrowd CPA 避让与翻箱掉落物理联动**、**P1-5 真双角色 `InteractionIsland` + DQS + 轻量 `MLDeformer`**、**P1-6 3D `VolumetricCloud` + `SingleLayerWater` 物理水体**，最终以 **P2-7 `LumenPT` / GGX 粗糙反射 / 2-Slab `Substrate`** 逼近 UE 5.6/6.0 官方演示标杆。
