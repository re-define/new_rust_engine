# render-lighting · 天空、直接光与间接光

[模块索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

这个包负责算光，并把不同用途的结果分开交付。一块地砖朝相机反射的亮点、它能给旁边墙面照去的漫反射、来自天空的镜面光，后续使用者不同。如果只交一张已经相加的颜色图，墙面就容易错误地借到朝向相机的高光，反射也难以替换天空。

## 从哪一处进入

[默认装配](../../crates/engine-runtime/src/render_systems.rs#L24)把本包拆成环境、直接光、间接光三组，中间穿插[独立滤波系统](render-denoise.md)。[调度表](../../crates/render-lighting/src/schedule.rs)声明逻辑依赖，实际资源访问在各系统的 `record` 中登记。系统名与 GPU 名的对照见[读执行图](../lighting/passes.md)。

## 每组在做什么

1. [环境](../../crates/render-lighting/src/schedule.rs#L9)读取视图、主光和可见表面。[天空积分](../../crates/render-lighting/src/lib.rs#L71)输出透射、多重散射、天空视图、空中透视、球谐和镜面预滤波。[GTAO](../../crates/render-lighting/src/lib.rs#L182)估计局部遮蔽。二者在直接着色处汇合，算法见[环境与主光](../lighting/sky.md)。
2. [快照](../../crates/engine-render-core/src/snapshot/extract/lights.rs#L19)在 CPU 侧分别挑主视图灯和次级灯。GPU 按需要建[相机格](../../crates/render-lighting/src/light_grid.rs)、[世界格及遮挡修订](../../crates/render-lighting/src/world_grid.rs)。相机格加速查询眼前这块砖能收到的灯，世界格还要覆盖从砖反射或反弹后看到的墙。两者的候选集合允许不同。
3. [直接光申请](../../crates/render-lighting/src/direct.rs#L196)决定选灯与阴影由谁执行。抽样时先产生候选包，可选[重采样](../../crates/render-lighting/src/direct/resample.rs)，再按队列查可见性。枚举时由着色阶段直接遍历。两条路在[同一个着色入口](../../shaders/lighting_direct.slang#L106)合流。选灯提示的更新见[世界可见记录](../../crates/render-lighting/src/light_guide.rs)和[局部直接光](../lighting/direct.md)。
4. [发布着色结果](../../crates/render-lighting/src/direct.rs#L344)后，局部光的噪声部分可以由另一个包修正。[间接光请求](../../crates/render-lighting/src/gi.rs#L149)按阶段申请次级查询、表面出射光、空间缓存和局部修订。分配与布点有机会提前进行，读取出射光的追踪必须等内容就绪。
5. [表面更新](../../crates/render-lighting/src/cache.rs)记录墙面等交点的光，[空间探针更新](../../crates/render-lighting/src/radiance.rs)提供远处方向估计。屏幕探针决定从哪里看、向哪里看。[追踪和积分](../../crates/render-lighting/src/schedule.rs#L360)把射线结果散射回方向格，过滤、积分后由 `Gi12Resolve` 将结果送到像素。需要理解次序时，先读[间接光入口](../lighting/hit-lighting.md)，再读[探针与方向](../lighting/probes.md)与[追踪与积分](../lighting/gather.md)。

## 换实现时必须保住什么

| 产物 | 下一位使用者 | 为什么分开 |
| --- | --- | --- |
| `Direct` 和 `Indirect` | 漫反射合成 | 前者已着色。后者保留尚未乘接收面基色的照明，初始环境光可由 GI 更新 |
| [DiffuseExitance](../../crates/engine-render-core/src/signals.rs#L23) | 需要屏幕命中着色的次级射线 | 只含直接漫反射与发光。漏发时读取端会报错，把完整画面塞进去会重复计光 |
| [SkySpecular](../../crates/engine-render-core/src/signals.rs#L59) | 合成与反射 | 环境镜面应能单独保留、扣除或替换 |
| [StochasticDirect](../../crates/engine-render-core/src/signals.rs#L64) | 直接光滤波 | 只替换随机项。样本间距和可选的可见记录影响历史是否可信 |
| [DiffuseSignal](../../crates/engine-render-core/src/signals.rs#L76) | 重建导引 | 用首段有效距离和遮挡变化描述间接结果，避免下游猜测探针布局 |

替换选灯器时，先保留后续可见性查询、着色与输出约定。替换 GI 时，从[间接光注册](../../crates/render-lighting/src/schedule.rs#L195)进入，核对反射是否还独立请求缓存。`--gi ibl` 会让直接阶段提供的环境漫反射继续流向合成。不能假定所有空间资源都随屏幕探针一起消失。

## 从异常回到生产者

* 画面内的灯完全消失，先查快照入选和相机格，再看候选概率与投影。灯没有进表时，加滤波没有作用。
* 相机转过墙角才变色，比较屏内出射光、世界灯与[表面缓存](../lighting/world-cache.md)的修订。离屏的灯可以照亮反弹点，即使它从未进入主视图表。
* 主体静止，遮挡物移动后仍留下颜色，核对遮挡修订的覆盖范围及[方向缓存](../lighting/radiance-cache.md)的更新选择。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |
| 仅测试 | [engine-rhi-vulkan](engine-rhi-vulkan.md) |

## 验证

先用[隐藏灯照亮次级表面](../../apps/citadel-studio/src/capture/tests/optics.rs#L265)核实离屏光源，再用[复现与定位](../lighting/validation.md)分开观察地面底色与倒影。运行 GPU 场景测试需要本机设备和已准备的资源。

```powershell
cargo test --locked -p render-lighting
cargo test --release --locked -p citadel-studio hidden_lamp_lights_only_the_secondary_surface -- --ignored --test-threads=1
```
