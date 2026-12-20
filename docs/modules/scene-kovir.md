# scene-kovir · Kovir · 瓦尔德雷斯特峡湾演示场景

[模块索引](../modules.md) · [包清单](../../scenes/kovir/Cargo.toml) · [场景配置](../../scenes/kovir/scene.json) · [《巫师 4》演示可行性与蓝图](../ue6-audit/06-witcher4-demo-feasibility-and-scene-plan.md)

## 1. 模块作用与定位

`scene-kovir` 是受《巫师 4》UE 5.6 技术演示（Kovir / Valdrest）启发构建的完整 Blender 5.3.1 + Rust 演示场景包。通过 Blender 无头 Python 脚本生成零 Alpha 卡片的 3D 针叶林、北欧原木石砌港镇建筑、峡湾地形与双骨架动画库，验证本引擎现有 4 层三平面雪线地形、`MAT_FLAG_TOP_COAT` 积雪冷杉、12 骨风动与 Mega Geometry 共享模板、多骨架 UAF 动作匹配与硬件光追/MegaLights/GI12 全链路表现。

---

## 2. 核心架构与文件布局

| 源码 / 脚本路径 | 核心职责 |
| --- | --- |
| [scene.json](../../scenes/kovir/scene.json) | 场景清单（`builder: "kovir"`、64 名集市 NPC、48 m 流送分区、90 s 五幕巡游样条相机） |
| [src/lib.rs](../../scenes/kovir/src/lib.rs) | 导出 `register()`，解析 `assets/kovir/kovir.json` 并展开静态建筑、地形、森林、灯具与分区单元 |
| [src/library.rs](../../scenes/kovir/src/library.rs) | 装载 11 组 GLB 库与 9 套 512×512 PBR 纹理；绑定 `ShadingModel::TERRAIN` + `TRIPLANAR_LAYERS`、`TOP_COAT` 积雪、`FOLIAGE` + 12 骨风动 + SGGX 体素回退与 `WATER` |
| [src/sky.rs](../../scenes/kovir/src/sky.rs) | 配置 `GpuWorldSurfaceParams`（18–36 m 高海拔雪线、玄武岩岩层、苔藓林地、0.18 港口湿润度）、北方黄金午后斜阳（默认 `hour = 15.25`）与峡湾低雾 |
| [src/actors.rs](../../scenes/kovir/src/actors.rs) | 双骨架注册：26 关节骑乘主角 `KelpieRider`（`idle`/`trot`/`gallop` 三档动态切步）与 64 名 13 关节北欧村民/商人 `NordicVillager`/`NordicMerchant`（自动触发 2-Bone 腿部 IK） |
| [blender/build.py](../../scenes/kovir/blender/build.py) | Blender 5.3.1 无头总入口，调用 `surfaces.py`、`nature.py`、`architecture.py`、`characters.py`、`world.py`、`catalog.py` 导出 `assets/kovir/` 与 `captures/kovir/Kovir.blend` |

---

## 3. 实测规模与 RTX 5070 Vulkan 基准（1280×720 Release Overlap）

- **资产规模**：76 个模型、188,706 唯一源三角形、2,210 个实例（4.64M 源三角形）、1,393 株 12 骨风动 3D 针叶林、34 盏局部火光/灯具（21 盏投射阴影）、65 名蒙皮 UAF 角色（`KelpieRider` + 64 村民）。
- **性能与显存**：**118.2 FPS（8.46 ms/帧）**，GT `0.34 ms` | RT `1.19 ms` | RHI `0.48 ms` | Graphics `8.24 ms` | AsyncCompute `0.23 ms`；活跃显存 `1,506 MiB`；`--validate-resources` 130 次提交 `faults: 0`、`live: 0`。

---

## 4. 构建、重导出与验证命令

```powershell
# 1. 使用 Blender 5.3.1 重新生成全部 GLB、PBR 纹理、MotionBank 与 .blend
& 'D:\entertainment\game\steam\steamapps\common\Blender\blender.exe' -b --factory-startup --disable-autoexec --python-exit-code 1 -P scenes/kovir/blender/build.py -- --blend captures/kovir/Kovir.blend

# 2. 运行交互视口、抓取黄金午后/港口夜景静帧与 120 帧资源校验基准
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene kovir
& $studio --scene kovir --shots captures/kovir/shots
& $studio --scene kovir --hour 20.5 --shots captures/kovir/night
& $studio --scene kovir --benchmark 120 --gpu-overlap --validate-resources
```
