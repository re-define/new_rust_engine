# render-lighting · 天空、直接光与间接光

[模块索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

这个包负责算光，并把不同用途的结果分开交付。一块地砖朝相机反射的亮点、它能给旁边墙面照去的漫反射、来自天空的镜面光，后续使用者不同。如果只交一张已经相加的颜色图，墙面就容易错误地借到朝向相机的高光，反射也难以替换天空。

## 从哪一处进入

[默认装配](../../crates/engine-runtime/src/render_systems.rs#L24)把本包拆成环境、直接光、间接光三组，中间穿插[独立滤波系统](render-denoise.md)。[调度表](../../crates/render-lighting/src/schedule.rs)声明逻辑依赖，实际资源访问在各系统的 `record` 中登记。系统名与 GPU 名的对照见[读执行图](../lighting/passes.md)。

## 每组在做什么

1. [环境](../../crates/render-lighting/src/schedule.rs#L10)读取视图、主光和可见表面。[天空积分](../../crates/render-lighting/src/lib.rs#L71)输出透射、多重散射、天空视图、空中透视、球谐和镜面预滤波。[GTAO](../../crates/render-lighting/src/lib.rs#L182)估计局部遮蔽。二者在直接着色处汇合，算法见[环境与主光](../lighting/sky.md)。
2. [快照](../../crates/engine-render-core/src/snapshot/extract/lights.rs#L19)在 CPU 侧分别挑主视图灯和次级灯。GPU 按需要建[相机格](../../crates/render-lighting/src/light_grid.rs)、[世界格及遮挡修订](../../crates/render-lighting/src/world_grid.rs)。相机格加速查询眼前这块砖能收到的灯，世界格还要覆盖从砖反射或反弹后看到的墙。两者的候选集合允许不同。
3. [直接光入口](../../crates/render-lighting/src/direct.rs#L147)把局部光拆成生成、可见性、着色。采样包驻留在固定像素地址，单个队列项拥有一个包，按槽完成阴影并发布票数。枚举路径直接遍历光格。两者共享着色入口。[可见性位图](../../shaders/light_screen_guide.slang)给下帧选灯，[局部光滤波](../../crates/render-lighting/src/direct/filter.rs)在本包内完成双通道时域与空间重建。见[局部直接光](../lighting/direct.md)和[直接光降噪](../lighting/direct-filter.md)。
4. [World Cache](../../crates/render-lighting/src/cache.rs)维护世界表面出射光。[空间探针更新](../../crates/render-lighting/src/radiance.rs)根据消费者分派远场方向缓存，或为 `--gi irradiance` 构建独立辐照度场。两种空间探针使用同一套页更新算法，保留各自的页表、有效期、方向数据和输出。见[表面缓存](../lighting/world-cache.md)与[方向缓存](../lighting/radiance-cache.md)。
5. 默认的[屏幕探针](../../crates/render-lighting/src/gi.rs)先分布接收点，预计算邻域 BRDF，再调度方向射线。[追踪和积分](../../crates/render-lighting/src/schedule.rs#L400)依次处理追踪、方向散射、邻域过滤、辐照度、像素重建与时间累积。`--gi irradiance` 走场采集，`--gi ibl` 留用环境漫反射。反射可以在这些路径之外独立请求空间缓存。

## 换实现时必须保住什么

| 产物 | 下一位使用者 | 为什么分开 |
| --- | --- | --- |
| `Direct` 和 `Indirect` | 漫反射合成 | 前者已着色。后者保留尚未乘接收面基色的照明，初始环境光可由 GI 更新 |
| [DiffuseExitance](../../crates/engine-render-core/src/signals.rs#L23) | 需要屏幕命中着色的次级射线 | 只含直接漫反射与发光。漏发时读取端会报错，把完整画面塞进去会重复计光 |
| [SkySpecular](../../crates/engine-render-core/src/signals.rs#L59) | 合成与反射 | 环境镜面应能单独保留、扣除或替换 |
| [DirectSamples](../../crates/render-lighting/src/direct/filter.rs) | 模块内的直接光滤波 | 含去材质调制的信号、历史对和采样步长。外部系统不用猜测采样包布局 |
| [DiffuseSignal](../../crates/engine-render-core/src/signals.rs#L67) | 重建导引 | 用首段有效距离和遮挡变化描述间接结果，避免下游猜测探针布局 |

替换选灯器时，先保留后续可见性查询、着色与输出约定。替换 GI 时，从[间接光注册](../../crates/render-lighting/src/schedule.rs#L194)进入，核对反射是否还独立请求缓存。`--gi ibl` 会让直接阶段提供的环境漫反射继续流向合成。不能假定所有空间资源都随屏幕探针一起消失。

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

先用[隐藏灯照亮次级表面](../../apps/citadel-studio/src/capture/tests/optics.rs#L430)核实离屏光源，再用[复现与定位](../lighting/validation.md)分开观察地面底色与倒影。运行 GPU 场景测试需要本机设备和已准备的资源。

```powershell
cargo test --locked -p render-lighting
cargo test --release --locked -p citadel-studio hidden_lamp_lights_only_the_secondary_surface -- --ignored --test-threads=1
```
