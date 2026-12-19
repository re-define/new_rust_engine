# 把光照流程对应到 GPU 执行图

[光照手册](README.md) · [差异总览](comparison.md) · [复现与定位](validation.md) · [虚幻源码索引](sources.md)

可以沿三条线读同一帧。**系统图**解释功能之间谁依赖谁，**GPU 图**告诉你这次真正录下了哪些读写，**队列批次**才决定哪些工作有机会重叠。下面用 Afterlight 的实际节点名演示。不同设备和开关会改变节点数与批次，查找时用名字与资源关系。

## 1　打开自己这帧的图

在仓库根目录运行，场景和着色器准备见[运行指南](../operations.md)。基础图不要求 NGX。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$view = @('--scene','afterlight','--hour','20.65','--npcs','48','--particles','off','--graph-frame','24')
& $studio @view --system-graphs target/lighting-default
& $studio @view --gi ibl --system-graphs target/lighting-ibl
& $studio @view --gi ibl --reflection-cache request --system-graphs target/lighting-reflect
```

[导出入口](../../apps/citadel-studio/src/graphs.rs#L13)为每个目录写出 `world.json`、`render.json` 和 `systems.html`。用浏览器打开本地 HTML，或用文本编辑器查 JSON。先核对实际后端和输入尺寸，再从 GPU 节点找信号的写入者和读者。图中局部资源编号会随分配顺序改变。跨图对比时，跟踪名字和用途比记住编号更可靠。

## 2　先读并行关系

在支持独立计算队列、本次使用的默认硬件视图里，材质解析完成后出现以下安排。箭头表示必须先完成的数据依赖或队列顺序。

```mermaid
flowchart LR
    A[图形队列 · 可见性与材质] --> B[图形队列 · 主光阴影与世界网格]
    A --> C[异步计算 · 相机灯网格与天空及遮蔽]
    B --> D[图形队列 · 直接光与后续合成]
    C --> D
```

相机灯网格只需视图与灯，世界灯网格服务于二次求光。它们有不同的坐标系和消费者。主方向光测遮挡时并不需要等天空预滤波完成，给表面算完整光照才需要两边都准备好。GPU 图上的列表顺序不能直接当作开始时间，异步队列的时间也不能直接加到图形队列的总耗时上。详见[图与队列](../system-graphs.md)。

## 3　沿着一张漫反射出射光表追踪

画面中的灯牌同时会出现在直接光、反射和 GI 的输入里。要判断它是在哪一步过亮，先跟随 `DiffuseExitance` 的生命期。

1. [MaterialShadeBin](surface.md) 恢复表面。[MegaLightsGenerate](direct.md) 负责选灯，[MegaLightsVisibility](shadows.md) 遍历每个接收点的样本包并写遮挡结果。`FilterLightVisibility` 从投票生成下帧选灯提示，不能用它替换本帧遮挡测量。
2. `MegaLightsDirect` 写直接光底值、环境间接底值与独立的 `SkySpecular`，按需要写 `DiffuseExitance` 和 `StochasticDirect`。启用内置重建时，待过滤的局部漫反射与镜面分量单独保存，此时直接光尚未完成。
3. [TemporalDirect](direct-filter.md) 分别更新两个分量的颜色与波动记录。`SpatialDirect` 按需修补，再把重新调制的贡献加回直接光。`DiffuseExitance` 只接收漫反射，避免把面向相机的镜面高光传给墙面。RR 生效时，跳过这两个像素重建阶段，采样与可见性提示仍在。
4. [TraceWorldCache](world-cache.md)与[Gi12TraceProbes](gather.md)等阶段可以在交点回投有效时借这份数据。离屏交点才需要[别的求光途径](hit-lighting.md)。关闭所有使用者后，单独的出射光表无需再生产。
5. `Gi12Resolve` 把像素级 GI 加入 `raw_indirect`。`DenoiseAtrousPass` 将直接、间接和环境镜面合成，并保留反射要用的遮蔽值。[ReflectionComposite](reflection.md)以实际倒影替换适用的环境分量。
6. [HybridTransmission 与 AtmosphereComposite](transmission.md)加入透射和观察路径上的介质，接着走[图像重建](reconstruction.md)与[显示输出](output.md)。RDG 会依据编译后的生命周期区间自动对瞬态渲染目标执行物理显存别名复用，一个资源被覆盖或归还别名区间之后，再截取同一地址已经未必是当初那种光。

## 4　沿着一条探针射线追踪

| 要解释的现象 | 先找哪个节点 | 沿什么数据往下查 |
| --- | --- | --- |
| 墙上有旧灯的余色 | `DirectWorldCache` → `PropagateWorldCache` → `PublishWorldCache` | 看灯光修订、当前直射与上一代反弹何时合并 |
| 前景细杆借到背景颜色 | `GiPlaceUniform` → `GiMarkAdaptive` → `GiSpawnAdaptive` | 跟踪表面标签、附加点索引，以及最终能否获得匹配支持 |
| 相机一转远处亮区跳动 | `RadianceMark` → `RadianceRank` → `RadianceBudget` → `RadianceCompact` → `RadianceScatterBrdf` → `RadianceBuildTiles` → `RadianceTrace` | 区分需求、允许读的旧页和被选中刷新的方向 |
| 亮点随采样方向改变 | `GiProjectBrdf` → `GiScheduleRays` → `Gi12TraceProbes` → `GiTraceBounces` | 核对母格、子方向、命中距离与颜色来源 |
| 墙角一条亮边越积越宽 | `GiScatterDirections` → `Gi12Filter1…3` → `GiIntegrate` | 分开方向历史与空间结果，确认邻点端点是否相容 |
| 反弹突然变暗 | `Gi12Resolve` → `DenoiseAtrousPass` | 比较主支持、放宽支持、表面补救与历史补救，检查底色乘回时机 |
| 辐照度场在墙角漏光 | `IrradianceRelocate` → `IrradianceTrace` → `IrradianceFilter` → `IrradiancePublish` → `IrradianceIntegrate` 与 `IrradianceOcclusion` → `IrradianceInterpolate` → `IrradianceResolve` | [独立场模式](radiance-cache.md)下核对重定位、正反面、遮挡矩与插值权重 |

## 5　三个读图陷阱

**关掉漫反射 GI，缓存为什么又回来了。** 比较开头三张图。默认硬件路径里，实时 GI 会申请缓存。切 `--gi ibl` 后，默认共享模式的反射只借现成结果，通常两种缓存都消失。再加 `--reflection-cache request` 后，有可用硬件表面查询及混合反射时，两种缓存又会出现，屏幕漫反射探针仍未打开。`--radiance-cache directional` 还能让反射单独驱动方向页。功能之间通过请求协商，不能靠一个总开关推断所有资源。

**节点名字一样，算法为什么改变了。** `--rays hardware` 与 `--rays mega` 下可以都有 `Gi12TraceProbes`。前者先硬件，后者允许先屏幕步进。两者都能做交点回投。[合成阶段](../../crates/render-denoise/src/lib.rs#L72)在关闭像素降噪时也可能存在，此时负责合成，空间过滤被旁路。

**多了一个节点，为什么未必增加实际射线。** `GiTraceBounces` 仅消费需要追加反弹的任务，`ShadowRetryRootCut` 需要有容量不足引出的重试任务才有实质工作。先查资源依赖，再查间接命令里到底有多少工作，最后用[队列与计时工具](../rendering.md#查看某个-pass-跑在哪个队列)确认代价。

---

[← 相机与输出](output.md)　[↑ 光照手册](README.md)　[复现与定位 →](validation.md)
