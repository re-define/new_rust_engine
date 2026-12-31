# `scene-afterlight` — 港城主场景、交通与战斗变体

- **Crate 路径**　[`scenes/afterlight`](../../scenes/afterlight/Cargo.toml)
- **实现入口**　[lib.rs](../../scenes/afterlight/src/lib.rs) · [library.rs](../../scenes/afterlight/src/library.rs) · [sky.rs](../../scenes/afterlight/src/sky.rs)

## 职责与边界

这个包登记港城与战斗变体的构建规则、资产引用、角色和特有的天空参数。通用移动、动画、流送和 GPU 调度分别由对应引擎模块实现。

场景构建类型通过 `engine_sim::authoring` 导入，保持烘焙与运行时装配共用。

## 数据流与生命周期

注册表读取场景配置，构建器装配道路、建筑、灯光和可活动对象。静态内容按区块和远景组织，车流、行人及战斗逻辑随游戏时间更新。角色离开源区块时沿世界迁移规则保留身份。车队持续控制车身与车灯，创建时经 `engine_sim::authoring::KeepResident` 明确声明句柄所有权，车辆仍可跨区。

### 主场景与战斗变体

`scene-afterlight` 向宿主 `SceneRegistry<SceneClock>` 注册两套共享海滨都市资产库（[`assets/afterlight/district.json`](../../assets/afterlight/district.json) schema v2，由 `scenes/afterlight/blender/` 导出；水体按材质走 `TRADITIONAL_MESH`，其余原型统一进入 `CLUSTER_LOD`）的旗舰场景：

1. **`afterlight`（`scenes/afterlight/scene.json`）**　大规模高密度开放街区——128 m 世界区块流送、往返高架轻轨、**320 辆 Zero-Flatten `NaniteAssembly` 智能车流**、**默认 640 名 UAF Motion Matching + 社会力避障行人**以及海量投影霓虹/街灯，综合检验 MegaLights、WorldCache、Gi12、异步物理与四线程流水线吞吐。
2. **`afterlight-combat`（`scenes/afterlight/combat.json`）**　12 秒四幕双人武术对决舞台——程序化烘焙 7 段三次 Hermite 15 骨骼全身战斗动画，经 `BoneSocketAttachment` 将等离子大剑挂至右手骨骼，在 `Phase::LateTransform` 零延迟驱动双边 Catmull-Rom 刀光丝带（`BladeSlash`）、分形闪电弧与 5 套 Niagara GPU 粒子技能爆发；`SharedClock` 以 `OnceLock<f64>` 记录首个游戏时刻，双角色与特效系统共享同一循环原点。

### 场景契约

#### 高架轻轨无界时间反射（`src/lib.rs`）

对任意单调或跳变仿真时刻 $t$，无状态闭式计算往返列车位移增量，保持多节车厢固定间距且不越界：
$$\Delta x(t) = L - \Big|\big((x_0 + L + v t) \bmod 4L\big) - 2L\Big| - x_0$$

#### 车辆装配、Treiber IDM 跟驰与路口调度（`src/traffic/mod.rs`）

- **车身与灯光**　每辆 `FireflyEV` 的 20 个子网格共用一个车身实体，GPU 从 `AssemblyTransforms` 展开部件。车灯另有独立实体。跨区、距仿真原点不超过 340 m 或车身已激活时，系统统一计算车身旋转并发布车身与灯光变换。其余车辆仍推进轨迹并更新行人感知网格。
- **绕行停放车辆**　[ParkedLanes](../../scenes/afterlight/src/traffic/sim/mod.rs) 在装配时按路口和方向预筛静态车。各直路段的包围盒向四周扩展 15 m，保留清单顺序。初始布置、直行和出路口均按当前车道查询，再以实际纵向距离和侧偏计算避让。索引随场景退役，若以后允许停放车辆移动，需要同步重建受影响的车道。
- **Treiber IDM 跟驰模型**
  $$s^* = s_0 + \max\!\left(0,\ v T + \frac{v\,\Delta v}{2\sqrt{a b}}\right), \qquad \dot{v} = a\!\left[1 - \left(\frac{v}{v_0}\right)^4 - \left(\frac{s^*}{s}\right)^2\right]$$
  参数为 $a = 3.4\text{ m/s}^2,\ b = 4.2\text{ m/s}^2,\ s_0 = 2.8\text{ m},\ T = 1.05\text{ s}$，并由纵向加速度与转向曲率合成车身俯仰/侧倾悬挂四元数。
- **绿波带与交叉口**　周期 $24\text{ s}$，路口相位偏移 $\Delta\phi = 3.5(i_x + i_z)\text{ s}$。`paths_conflict` 允许对向直行、对角右转与对向左转并发通行。[路口跟驰](../../scenes/afterlight/src/traffic/sim/step.rs)优先考虑行程进度领先超过 0.03 的车，差值在 0.03 内时优先考虑序号较小的车。出口防溢流与停滞超过 1.2 s 时的清场策略用于减少互锁。

#### 双层人行道基座、Helbing 社会力与空间网格（`src/dispatch/mod.rs` & `src/traffic/mod.rs`）

`install_city_ground` 铺设连续沥青路面（$y = 0.0\text{ m}$，$\pm 640\text{ m}$）与覆盖内外环的 $10 \times 10$ 抬升人行道台基（$y = 0.161\text{ m}$，含 $\pm\text{GRID\_HALF}$ 外侧街沿），行人通过斑马线时由 `MoverComponent` 自动跨上 `0.161 m` 路肩。并行 `NpcMover` 线程通过共享读锁访问 `TrafficBoard` 快照，叠加 $2\text{ m}$ 邻域行人平方排斥力 $1.35(1 - d/2)^2$、对迎面与路肩驻足行人的右行切向绕行偏置，以及 $10\text{ m}$ 来车包络横向闪避冲量与斑马线加速冲刺。

`AfterlightCrowdGrid` 在 `SceneQuery` 后、`NpcMover` 前按 ECS 查询顺序将全部移动器写入 4 m 行人网格（含驻足角色）；车流系统同步更新 12 m 车辆网格。两者每帧重建坐标到桶的映射并复用桶容量，跨格扫描按固定 $3\times 3$ 顺序、桶内保留输入序。路口占用位按 $9\times 9$ 路口、每处 4 方向编码，每份缓冲占 6 个 64 位原子字。

#### 渲染默认值与投影店招灯带

- `sky.rs` 启用场景云量、萤火虫与生态散布作为默认配置；宿主与离屏 CLI 在场景加载后统一应用显式 `--clouds`、`--particles` 与 `--pcg` 覆写。受控对照测试如需关闭环境效果须显式指定。
- [店招导出器](../../scenes/afterlight/blender/signage.py)的 `lintel` 为每个 `*Marquee` 的 9.1 m 横灯与 8.8 m 下沿灯设置 `shadows=True`；[城区清单](../../assets/afterlight/district.json)将 8 种店招模板展开到 12 处店面，共 24 条灯带参与局部阴影，竖招与室内补光保持各自投影配置。

## 修改与扩展

添加一个街区时先明确静态和可移动内容，核对实例包围盒、资产复用、灯源投影与远景交接。公共玩法经 `authoring` 接入，避免在场景内创建自己的设备或时间源。

从[交通](../../scenes/afterlight/src/traffic/mod.rs)追踪路口与跟驰，从[行人调度](../../scenes/afterlight/src/dispatch/mod.rs)追踪规划、避障与步态。战斗变体由[竞技场](../../scenes/afterlight/src/combat/mod.rs)装配，修改[动作时间线](../../scenes/afterlight/src/combat/choreography.rs)时一并检查[导演](../../scenes/afterlight/src/combat/director.rs)和[特效](../../scenes/afterlight/src/combat/vfx_presets.rs)。
## 验证与排障

在仓库根目录运行 `cargo test --locked -p scene-afterlight`。

[车流单测](../../scenes/afterlight/src/traffic/tests.rs)在全部路口和四个方向上将索引绕行量与全表扫描逐位比较，覆盖直路起终点及侧偏边界。另用 320 辆车推进 600 步，检查有限姿态、平均行程、滞留车辆与非红灯停滞时间。该测试不测 GPU 帧时间，也不验证整条路线无碰撞。

重复经过区块边界并折返，观察人群、车流、建筑切换与灯光一致性。用 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu` 复核夜间和白天路线，检验远景空洞、实例丢弃与资源退役。

### 离线画面对照

从仓库根运行 [`review/build.py`](../../scenes/afterlight/review/build.py) 可生成百秒巡游、逐帧流送和同机位阴影对照。另用 [`reconstruction.py`](../../scenes/afterlight/review/reconstruction.py) 对比五种重建模式，需要 [NGX](render-ngx.md)。后者校验实际后端、固定步、录像与关键帧，发生回退即失败。

```powershell
. ./scripts/release-binary.ps1
$studio = Build-ReleaseBinary -Name citadel-studio -Options @('--features','dlss')
$run = Join-Path 'target/tmp' ("afterlight-" + [guid]::NewGuid().ToString('N'))
foreach ($task in 'build','reconstruction') {
    python -B -X utf8 "scenes/afterlight/review/$task.py" --capture --studio $studio --output (Join-Path $run $task)
    if ($LASTEXITCODE -ne 0) { throw "$task capture failed" }
}
```

复用同一 `--output` 并省略 `--capture` 可重建页面。仅当需要附上独立历史基准时传 `--reference <目录>`，巡游读取 `afterlight-culling.csv` 和 `afterlight-layers.csv`，重建读取 `reconstruction.csv`。缺项、重复或分辨率不匹配要检查报表来源。不要把录像耗时当作实时性能。

### 回归观察点

- **行人与足锁**　行人名册按注册顺序保留远处休眠者。Pico 行走样本每 24 帧前进 0.8 m（30 Hz），足锁回归在往返两向纵向速度达 1 m/s 且持续 0.5 s 后比对 `display_pose(alpha)` 与蒙皮调色板计算的踝关节世界位置，水平偏移须 $< 4\text{ mm}$。
- **水域与烘焙区块**　路线往返经过水面与内陆，烘焙区块回归逐段对照 CPU 选出的 `GeometryMode::Traditional` 水面行数与 GPU 索引绘制行数，并校验街灯卸载/回访位置与簇几何驻留。

参阅 [scene-meadow](scene-meadow.md) · [engine-sim](engine-sim.md) · [engine-runtime](engine-runtime.md) · [engine-gpu-tests](engine-gpu-tests.md)。
