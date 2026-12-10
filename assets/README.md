# 场景资产、程序化配方与许可署名

所有实验预设在仓库根目录运行，glTF 模型、HDR 环境贴图、动作数据库与压缩纹理均按仓库相对路径加载。导入后的几何、材质、纹理与蒙皮通过稳定实体 ID 共享，流式页包等大体积派生文件在运行或测试时按需生成于临时或输出目录。

## 引擎内置资产入口

| 类别 | 代码与数据入口 | 说明 |
| --- | --- | --- |
| 导入模型 | [src/assets/library.rs](../src/assets/library.rs) · [src/import.rs](../src/import.rs) | 统一管理银狼与 Dragon 的 glTF 层级、PBR 贴图、蒙皮关节与逆绑定矩阵导入。 |
| 基础图元 | [src/assets/primitives.rs](../src/assets/primitives.rs) | 生成单位立方体、球体等共享基础网格，供物理碰撞体、IBL 与混合场景复用。 |
| 程序化植被内核 | [src/assets/foliage.rs](../src/assets/foliage.rs) · [src/experiments/vegetation/library.rs](../src/experiments/vegetation/library.rs) | 固定随机种子生成云杉、松树、白桦、橡树与草丛叶片，附带风动骨骼、天空遮蔽曝光度与 `4×4×4` 稀疏体素块配方。 |
| Citadel 高精度预烘焙资产库 | [assets/citadel/](citadel/) · [src/experiments/citadel/assets.rs](../src/experiments/citadel/assets.rs) · [src/render/geometry/clusters/archive.rs](../src/render/geometry/clusters/archive.rs) · [src/render/geometry/clusters/paging.rs](../src/render/geometry/clusters/paging.rs) | 预烘焙 `CLOD\x02` 常驻根簇归档（`18.22 MiB`）+ 伴随 `.pages/.index` 64 KiB 虚拟几何页包（`23.27 MiB`）与 `regions/` 区域索引（`0.51 MiB`，合计 `42.00 MiB`）：涵盖浑天星象尖塔、科林斯柱廊拱门、双螺旋符文方尖碑、星晷圆坛与高浮雕勋章等硬表面 Cluster LOD 资产，以及神圣气根榕树、迎客奇松、羽状花蕨等混合 Cluster LOD + 亚像素 `4×4×4` 稀疏体素化植物资产。 |
| UAF 姿态栈与角色配置 | [character-profile.json](motion/character-profile.json) · [default.json](motion/pose-graphs/default.json) · [upper-body.json](motion/pose-graphs/upper-body.json) | 定义语义骨骼映射、跳跃/翻越接触窗口以及声明式 UAF `TraitStack` 姿态图资产。 |

资产烘焙清单可参考 [library-inventory.json](library-inventory.json)，原始第三方许可文件随附于 [Dragon](scenes/dragon/LICENSE.txt) 与 [银狼](characters/silver-wolf/license.txt)。

## 第三方美术资产署名

| 路径 | 原作、许可与用途 |
| --- | --- |
| [Dragon](scenes/dragon/dragon_core.gltf) | Delatronic，CC BY 3.0。用于层级网格簇 LOD、遮挡剔除与光线检视对照。[原作](https://blendswap.com/blend/15891) |
| [银狼](characters/silver-wolf/scene.gltf) | 基于 X9_YT 的 “Star Rail - Silver Wolf”，CC BY 4.0。用于卡通描边、骨骼重定向、UAF 姿态图与物理接触测试。[原作](https://sketchfab.com/3d-models/star-rail-silver-wolf-7fc76dd8fe5444ccb559cc497d4bfb23) · [作者](https://sketchfab.com/X9_YT) · [许可](https://creativecommons.org/licenses/by/4.0/) |
| [Mistwood 扫描树和林地表面](environments/mistwood/README.md) | Poly Haven 的 Tree Small 02 紧凑派生版和 Forest Floor 基色、ARM，均按 CC0 分发。 |
| [Boulder 01](environments/boulder_01/) | Rico Cilliers，Poly Haven，CC0。Highlands 公路旁的扫描岩石。仓库中的 glTF 为 66,122 三角形，使用 1K 贴图，细层共 99 页。[原作](https://polyhaven.com/a/boulder_01) · [许可](https://polyhaven.com/license) |
| [Tree Stump 01](environments/tree_stump_01/) | Rob Tuytel，Poly Haven，CC0。Highlands 林缘树桩。仓库中的 glTF 为 41,046 三角形，使用 1K 贴图，细层共 50 页。[原作](https://polyhaven.com/a/tree_stump_01) · [许可](https://polyhaven.com/license) |
| [Studio Small 02](environments/studio_small_02_1k.hdr) | Greg Zaal，Poly Haven，CC0。用作 IBL 环境光输入。[来源](https://polyhaven.com/a/studio_small_02) |
| [Rock Face 03](environments/rock_face_03_diff_1k.jpg) | Dario Barresi 摄影，Rico Cilliers 处理，Poly Haven，CC0。用于喀斯特岩壁反照率贴图。[来源](https://polyhaven.com/a/rock_face_03) |
| [Rocky Terrain](environments/rocky_terrain_diff_1k.jpg) | Amal Kumar，Poly Haven，CC0。用于林地地表反照率贴图。[来源](https://polyhaven.com/a/rocky_terrain) |
| [Kovir 高精度摄影测量模型集](kovir/models/) | Poly Haven，CC0（16 套 1K Diffuse + OpenGL Normal + ARM 完整 PBR 模型）：高精 3D 针叶树套件 **`fir_sapling_medium`**（3 变体 421k–685k 3D 针叶三角面，8.7m 真实摄影测量冷杉，[原作](https://polyhaven.com/a/fir_sapling_medium)）、**`pine_sapling_small`**（3 变体 122k–142k 3D 松针三角面，[原作](https://polyhaven.com/a/pine_sapling_small)）与 **`fir_sapling`**（3 变体 125k–157k 3D 冷杉，全部自动绑定 12 骨骼 Nanite Skinning 风动并离线烘焙统一混合三角 + SGGX 体素 Cluster DAG）、`namaqualand_cliff_01`、`namaqualand_cliff_02`、`mountainside`、`coastal_cliff_01`、`rock_face_01`、`rock_moss_set_01`、`modular_fort_01`（中世纪石堡塔楼与城墙套件）、`modular_wooden_pier`（木质港口栈桥）、`dutch_ship_medium`（帆船）、`wooden_barrels_01`、`wooden_crate_01`、`wooden_lantern_01`、`stone_fire_pit`。 [许可](https://polyhaven.com/license) |
| [Kovir 高山 PBR 材质贴图集](kovir/textures/) | Poly Haven，CC0（7 套 1K Diffuse + `nor_gl` + `arm` 材质）：`snow_02`、`cliff_side`、`terrain_red_01`（红铁矿岩层）、`forest_ground_04`、`roof_slates_02`、`medieval_blocks_05`、`weathered_brown_planks`。用于 3.2 km 峡湾三平面地形着色与中世纪北境村落建筑。 [许可](https://polyhaven.com/license) |

## 音效与动作库

- **合成撞击音**：[audio/impact.wav](audio/impact.wav) 为仓库自合成的 24 kHz 单声道 16 位 PCM 短音（240 ms），用于刚体碰撞冲量与音频混音器测试。
- **动作数据库**：`motion/source` 保存 39 段 SOMA 源动作，`motion/bank.json`、`motion/poses.bin` 与 `motion/search.json` 提供 30 Hz 动作匹配特征与 PCA 检索树，`motion/traversal/` 存放跳跃、翻越与钻行二进制轨迹。动作由 NVIDIA Kimodo-SOMA-RP-v1.2 生成。[项目主页](https://github.com/nv-tlabs/kimodo) · [模型与许可](https://huggingface.co/nvidia/Kimodo-SOMA-RP-v1.2) · [运行时接入说明](../docs/algorithms/animation-physics.md)
