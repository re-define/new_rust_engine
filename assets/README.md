# Afterlight 美术资源

当前场景只读取 [afterlight](afterlight/)。所有模型、灯位、材质、贴图与角色动作都由仓库里的 [Blender 脚本](../scenes/afterlight/blender/)生成。运行 Studio 不依赖 Blender。资源导入、实例组装、地图坐标和渲染策略见 [场景模块](../docs/modules/scene-afterlight.md)。

## 对照文件

| 文件 | 内容 | 修改入口 |
| --- | --- | --- |
| [inventory.csv](afterlight/inventory.csv) | 每件模型在 Blender 中的顶点、三角形和材质数 | [catalog.py](../scenes/afterlight/blender/catalog.py) 在导出后写入 |
| [district.json](afterlight/district.json) | GLB 对象、装配、局部灯、根放置、轨道、步行路线、材质附加属性 | [district.py](../scenes/afterlight/blender/district.py) 和各模型文件 |
| `*.glb` | 17 个库，几何、材质槽、UV、骨架和权重 | [build.py](../scenes/afterlight/blender/build.py) 按库导出 |
| [maps](afterlight/maps/) | 六套程序生成的 PBR 纹理，每套含底色、法线与 ORM | [surfaces.py](../scenes/afterlight/blender/surfaces.py) |
| [dispatch](afterlight/dispatch/) | Pico 动作目录，30 Hz 待机与步行采样，周期内不重复写尾帧 | [parcel.py](../scenes/afterlight/blender/parcel.py) |
| `baked_dag/` 与 `baked_vtex/` | 可丢弃的派生数据，不进版本库 | `citadel-studio --bake-dags` |

## 从空目录重建

以下命令在仓库根目录执行。`$blender` 设成实际可执行文件。已验证 Blender 5.3.1 自带的 Python、NumPy、glTF 导出器和一个可用的中文字库。没有在线素材依赖。字形来自本机已安装的字体并转换为网格，仓库不附带字体文件。[geometry.py](../scenes/afterlight/blender/geometry.py) 按操作系统查找 Arial Bold、Consolas Bold、等线粗体或黑体等字体。字体和导出器版本可能改变字形、三角形数与缓存键。

```powershell
$blender = 'blender.exe'
$source = 'scenes/afterlight/blender'
$studio = '.\target\release\citadel-studio.exe'
cargo build --release --locked -p citadel-studio
& $blender -b --factory-startup --disable-autoexec --python-exit-code 1 -P "$source/build.py" -- --blend captures/afterlight/Afterlight.blend
& $blender -b --disable-autoexec captures/afterlight/Afterlight.blend --python-exit-code 1 -P "$source/check_tour.py"
& $studio --scene afterlight --bake-dags
& $studio --scene afterlight --shots target/review --hour 20.65 --at 0 --at 0.17 --at 0.657 --at 0.89
```

- `build.py` 默认写回 `assets/afterlight`，更新同名源文件。试验时用 `--output target/variant/afterlight` 隔离导出，随后给引擎传 `--assets target/variant`。只修改几何且目标已有整套地图时可附加 `--skip-maps`。
- 编辑 Blender 文件时，`01   MODEL LIBRARY` 和 `02   PREFABS` 保存可复用对象。`03   AFTERLIGHT` 用集合实例组成城区，远区视口默认隐藏。`04   IN SERVICE` 存放运行中的列车。切换到姿态显示后可以检查 Pico 骨架的步行循环。运行时路线由 Mover 驱动。
- 引擎使用独立的 PBR、发光强度、风、天空、雾和反射参数。验收图来自 Vulkan。用 Blender 调整姿态时要同步更新生成器和动作采样，直接保存 `.blend` 不会更新 GLB、地图清单或被烘焙的世界。
- `--bake-dags` 会按内容复用旧结果，`mesh_costs.csv` 记录本次载入的网格。日志最后的磁盘容量会计入缓存目录里留存的其他版本。修改源资源后应重新生成使用它的外部世界包。

## 复现检查

在同一台 Windows 主机、相同字体和 Blender 5.3.1 下，选两个新的输出目录独立导出，做两次引擎冷烘焙，再用相同的烘焙器写出索引。对照结果如下。

| 目录 | 本次文件数 | SHA-256 比较范围 |
| --- | ---: | --- |
| `afterlight` | 40 | 17 个 GLB、18 张图、清单、模型统计和三份动作数据 |
| `baked_dag` | 1,198 | 374 份几何档案、757 份光追模板、66 份聚合模板判定和 1 份网格统计 |
| `baked_vtex` | 18 | 虚拟纹理磁盘缓存 |

两套输出和项目中本次使用的文件逐个哈希相同。若有历史缓存，先对照本次生成的文件名再比较。`.blend` 是交互式工程，包含环境路径和编辑器状态，未纳入字节比较。不同 Blender、字体、编译目标或浮点环境可能给出不同结果。

两个容易被误判为几何变化的来源已经在代码中处理。

1. 同权重的蒙皮关节在量化前按关节编号升序排列。旧排序受哈希表迭代顺序影响，部分三角形簇的关节表次序和相应页校验值会变化。[排序与回归](../crates/engine-assets/src/dag_bvh.rs)和[缓存键](../crates/engine-assets/src/dag_paging.rs)只要求有效带蒙皮的网格更新缓存键。
2. 多个图元可共享同一几何归档，离线[网格统计](../apps/citadel-studio/src/bake.rs)按名称排序后去重。材料别名的变化可能改变表中显示的名称。对照几何时使用 `archive` 列。

以下命令比较两次构建。整个过程在独立目录执行，避免覆盖正式资产或复用首轮派生数据。

```powershell
$roots = @(1, 2) | ForEach-Object { Join-Path target ("afterlight-verify-" + [guid]::NewGuid()) }
foreach ($dir in $roots) {
    & $blender -b --factory-startup --disable-autoexec --python-exit-code 1 -P "$source/build.py" -- --output "$dir/afterlight"
    if ($LASTEXITCODE) { throw 'Blender 导出失败' }
    & $studio --assets $dir --scene afterlight --bake-dags
    if ($LASTEXITCODE) { throw '烘焙失败' }
}
function Get-AfterlightChecksums($folder) {
    $base = (Resolve-Path -LiteralPath $folder).Path
    Get-ChildItem -LiteralPath $base -File -Recurse | ForEach-Object {
        $_.FullName.Substring($base.Length) + ' ' + (Get-FileHash -LiteralPath $_.FullName).Hash
    }
}
Compare-Object (Get-AfterlightChecksums $roots[0]) (Get-AfterlightChecksums $roots[1])
```

本地脚本格式检查可使用 `ruff check scenes/afterlight/blender scenes/afterlight/review` 和 `ruff format --check scenes/afterlight/blender scenes/afterlight/review`。烘焙和运行不依赖 Ruff。
