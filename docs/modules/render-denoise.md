# render-denoise · 按光照信号重建与合成

[模块索引](../modules.md) · [包清单](../../crates/render-denoise/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

降噪器首先要知道正在估计什么。主光阴影在估计可见比例，随机选灯在估计颜色，倒影还要验证另一处命中。给三者同一段颜色历史，会让已经移开的阴影和已经滑走的倒影继续停在地面上。

## 滤波插在哪里

[调度表](../../crates/render-denoise/src/schedule.rs)把本包插在四个不同的时间点。[装配顺序](../../crates/engine-runtime/src/render_systems.rs#L25)说明了谁消费结果。

| 插入点 | 输入与输出 | 做这一步的原因 |
| --- | --- | --- |
| 主光投影后 | `ShadowMask` → `FilteredShadow` | 主光着色前尽量稳定半影，不模糊材质 |
| 直接光着色后 | `StochasticDirect` → `DirectHistory` → 修正 `Direct` 与 `DiffuseExitance` | 本屏与二次命中都应拿到修正后的漫反射 |
| 漫反射 GI 后 | `Direct`、`SkySpecular`、`Indirect` → `ResolvedLighting` | 合成前还能对未乘接收面基色的间接光滤波 |
| 反射追踪后 | `SpecularSignal` → `FilteredSpecular` | 保留反射相对原环境项的变化，再由效果包合成 |

## 先判断历史能否复用

1. [视图历史比较](../../crates/engine-render-core/src/history.rs#L95)分别检查主光、直接光、间接光、反射与最终显示。局部投影改变时，可以只让相关信号重新积累。
2. [需求申报](../../crates/render-denoise/src/temporal.rs#L52)按需申请世界灯格和遮挡修订。屏外有人挡住一盏灯时，地砖本身的速度仍可能为零。
3. [PixelHistory](../../crates/engine-render-core/src/signals.rs#L89)区分可选的旧记录与本帧记录。消费已有历史对时，`read_pair` 只为存在的缓冲登记读访问。没有上一帧时，先用新观测建立历史。
4. [像素级验证](../../shaders/sampling/validation.slang#L56)根据无抖动运动和两帧抖动差找前帧位置。核对预计深度、表面、法线和各信号自己的条件。整体视图可复用，仍可能在新露出的栏杆处拒绝单个历史点。

## 再按估计对象处理

* **主光**　[十字邻域](../../shaders/temporal.slang#L55)用当前中心和四邻域判定可接受的明暗范围，历史方差给半影留余量。一片刚变亮的区域应能尽快摆脱旧的全黑值。
* **直接光**　[随机选灯](../../shaders/direct_denoise.slang#L131)对漫反射和镜面分别估计颜色及其波动。完整枚举灯时，若只有面光源遮挡带噪，[可见比例](../../shaders/direct_denoise.slang#L156)可利用未遮挡上界。[空间阶段](../../shaders/direct_spatial.slang#L106)识别记录类型，必要时修补随机颜色，再用新旧差值更新输出。详见[直接光降噪](../lighting/direct-filter.md)。
* **间接光**　方向历史、跨探针过滤和像素历史在[探针求解器](../lighting/gather.md)内。这里的 [DenoiseAtrousPass](../../crates/render-denoise/src/lib.rs#L37) 只做末端屏幕合成。开启空间核时，[间接光邻域](../../shaders/denoise_atrous.slang#L56)按法线与三维距离降低邻点权重，归一后乘中心基色，再加中心直接光和环境镜面。直接高光不会经过这个核。
* **反射**　[端点验证](../../shaders/reflection_denoise.slang#L51)既看地砖是否匹配，也看被反射物的命中位置。若启用反射重采样，还要核对记录的实际射线方向。详见[反射](../lighting/reflection.md)。

## 旁路、替换与常见误判

[启动条件](../../crates/render-denoise/src/temporal.rs#L41)和[重建所有权](../../crates/engine-render-core/src/config.rs#L256)决定分路滤波是否执行。缺少随机信号时对应阶段可以直接返回。`--denoise off` 保留颜色合成。光线重建接管时也保留合成，且仍需上游探针路径提供的间接照明。单独开启超分不会接管这些去噪阶段。各组合见[图像重建](../lighting/reconstruction.md)。

替换本包的某条支路时，保留生产者的样本间距、信号类型和读写声明。新的时域格式不能直接沿用老地址中的记录。若想判断最后一次空间滤波的作用，应给它同一份输入，只切这一处。改变整个降噪模式还会影响上游探针过滤。

## 如何读静态回归

[固定镜头测试](../../apps/citadel-studio/src/capture/tests.rs#L173)停用 TAA、抖动、角色和粒子，保持采样变化，在同一个渲染器上交替旁路和恢复降噪。每轮预热后比较连续帧的平均 RGB 绝对差。它能检验总体噪声是否降低、切换后是否仍然生效。占少数像素的白点、运动拖尾与反射错位应再看[局部连续帧](../lighting/validation.md)。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[细倒影测试](../../apps/citadel-studio/src/capture/tests/optics.rs#L920)补充了带抖动的细线场景。下列 GPU 用例需可用 Vulkan 设备，固定镜头还需 Afterlight 资源。

```powershell
cargo test --release --locked -p citadel-studio gi_history_reduces_stationary_noise_without_taa -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio thin_reflected_signs_survive_jitter_without_flashing -- --ignored --test-threads=1
```
