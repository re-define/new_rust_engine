# 资源目录与来源

[首页](../README.md) · [场景加载](../docs/scenes.md)

`--assets` 指向本目录或相同结构的资源目录。场景清单和构建代码位于 [scenes](../scenes)，场景相对分区文件以各自的清单目录为起点。

| 目录 | 用途 |
| --- | --- |
| [citadel](citadel/) | 场景模型、簇归档及分页数据。已有的离线数据应保留。 |
| [kovir/models](kovir/models/) 与 [kovir/textures](kovir/textures/) | 模型及表面材质，具体选择和组合由场景构建器负责。 |
| [characters](characters/)、[scenes](scenes/) 与 [environments](environments/) | 角色、示例模型和环境材质。 |
| [motion](motion/) | 动作检索、姿态图、角色骨骼配置和穿越轨迹。 |
| `baked_dag/` 与 `baked_vtex/` | 运行或烘焙时生成的派生缓存。仓库忽略这两个目录。 |

重新建立派生数据可运行 `citadel-studio.exe --bake-dags`，也可加 `--scene highpass` 限定场景。原始模型、动作数据和已有的场景归档不属于这两个缓存目录。

## 模型和纹理署名

| 资源 | 作者及来源 | 许可 |
| --- | --- | --- |
| [Dragon](scenes/dragon/dragon_core.gltf) | Delatronic，[Blend Swap 原作](https://blendswap.com/blend/15891) | [CC BY 3.0 随附许可](scenes/dragon/LICENSE.txt) |
| [银狼](characters/silver-wolf/scene.gltf) | [X9_YT](https://sketchfab.com/X9_YT)，基于 [Star Rail - Silver Wolf](https://sketchfab.com/3d-models/star-rail-silver-wolf-7fc76dd8fe5444ccb559cc497d4bfb23) | [CC BY 4.0](https://creativecommons.org/licenses/by/4.0/)，[随附许可](characters/silver-wolf/license.txt) |
| [Boulder 01](environments/boulder_01/) | Rico Cilliers，[Poly Haven](https://polyhaven.com/a/boulder_01) | CC0 |
| [Tree Stump 01](environments/tree_stump_01/) | Rob Tuytel，[Poly Haven](https://polyhaven.com/a/tree_stump_01) | CC0 |
| [Rock Face 03](environments/rock_face_03_diff_1k.jpg) | Dario Barresi 摄影、Rico Cilliers 处理，[Poly Haven](https://polyhaven.com/a/rock_face_03) | CC0 |
| [Rocky Terrain](environments/rocky_terrain_diff_1k.jpg) | Amal Kumar，[Poly Haven](https://polyhaven.com/a/rocky_terrain) | CC0 |

Kovir 的下列模型和纹理来自 [Poly Haven](https://polyhaven.com/license)，许可为 CC0。工程使用了贴图、模型变体和烘焙后的数据。

- 树木有 [fir_sapling_medium](https://polyhaven.com/a/fir_sapling_medium)、[pine_sapling_small](https://polyhaven.com/a/pine_sapling_small)、`fir_sapling`。
- 地貌有 `namaqualand_cliff_01`、`namaqualand_cliff_02`、`mountainside`、`coastal_cliff_01`、`rock_face_01`、`rock_moss_set_01`。
- 建筑与道具有 `modular_fort_01`、`modular_wooden_pier`、`dutch_ship_medium`、`wooden_barrels_01`、`wooden_crate_01`、`wooden_lantern_01`、`stone_fire_pit`。
- 表面材质有 `snow_02`、`cliff_side`、`terrain_red_01`、`forest_ground_04`、`roof_slates_02`、`medieval_blocks_05`、`weathered_brown_planks`。

历史示例还引用过 Poly Haven 的 Tree Small 02、Forest Floor 和 Greg Zaal 的 [Studio Small 02](https://polyhaven.com/a/studio_small_02)，均为 CC0，这些资源未随当前仓库分发。

## 动作数据

[motion/source](motion/source/) 中的源动作由 NVIDIA Kimodo-SOMA-RP-v1.2 生成。参见 [Kimodo 项目](https://github.com/nv-tlabs/kimodo) 和 [模型与许可](https://huggingface.co/nvidia/Kimodo-SOMA-RP-v1.2)。`bank.json`、`poses.bin` 和 `search.json` 共同提供动作检索数据。[角色配置](motion/character-profile.json)、[移动动画图](motion/pose-graphs/locomotion.json)、[姿态程序](motion/pose-graphs/evaluation.json) 和 [穿越轨迹](motion/traversal/) 属于运行时输入。走跑、跳跃和原始翻越来自已有动作资产。新增的滑铲、冲刺、两种翻越和两种攀上由 [bake_actions.py](motion/source/bake_actions.py) 离线编排和烘焙，详见[根轨迹与接触窗口](../docs/mover.md#动作资产)。
