# `render-post` — 图像重构、曝光、色调映射与 HUD

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-post`
- **实现入口**　[系统注册与录制](../../crates/render-post/src/lib.rs) · [reconstruct.rs](../../crates/render-post/src/reconstruct.rs) · [bloom.rs](../../crates/render-post/src/bloom.rs) · [hud.rs](../../crates/render-post/src/hud.rs) · [debug_view.rs](../../crates/render-post/src/debug_view.rs)

## 职责与边界

后处理接收场景 HDR 与运动、深度等引导信号，输出适合显示或回读的最终图像。场景提供 HUD 数据，重构提供者管理自己的设备资源。

- **工作区依赖**　`engine-render-core`、`engine-rhi`、`engine-telemetry`、`engine-hud`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

[默认渲染图](../../crates/engine-runtime/src/render_systems.rs)在表面合成之后、天空与粒子之前注册 `add_reconstruction_guides`。所有场景 HDR 内容齐备后，`add_post_systems` 依次注册图像重构、自动曝光、最多六级 Bloom 和色调映射。调试视图和 HUD 合成在显示分辨率上运行，先于呈现与回读，不参与曝光和历史积累。

### 选择重构路径

[重构引导](../../shaders/post/reconstruction.slang)只为外部提供者派发。DLAA、DLSS-SR 和 DLSS-RR 都使用输入分辨率的反向深度与运动图。RR 再增加漫反射反照率、高光反照率、世界法线与粗糙度、镜面命中距离、漫反射命中距离和遮挡变化掩码六张图。运动从当前像素指向上一帧，去掉抖动。几何运动失效时，`previousOffset` 返回的 `(-2,-2)` 还要乘以输入尺寸才写入像素偏移。

| 路径 | 解析与历史 | 半影调色开启时 |
| --- | --- | --- |
| 原生 TAA 连续帧 | `TaaResolvePass` 采样当前 HDR、上一帧历史和运动 | 当前样本在混合前调色，历史不重复调色 |
| 原生 TAA 首帧、切镜或显示历史失效 | 仍运行 `TaaResolvePass`，只采当前帧并重建历史标签 | 仍在解析阶段调色，保留反照率与风格参数 |
| 原生等分辨率、关闭 TAA | 复制当前颜色并保存天空标记 | 色调映射按天空标记跳过天空 |
| 外部求值或空间回退 | 预留全屏计算回退。失效后异分辨率帧执行 `SpatialResolve`，等分辨率帧恢复原生路径 | 色调映射从最近输入像素的 `GBuf_Normal.w < -0.5` 判定天空，提供者 Alpha 无约定 |

[视口历史](../../crates/engine-render-core/src/history.rs)决定哪些帧需要重置。[相机上传](../../crates/engine-render-core/src/gpu_scene/view.rs)从同一个 `CAMERA_FLAG_RESET_DISPLAY` 生成 `reset_reconstruction`。它同时控制原生 `PostPush::bind_history` 的资源声明和外部求值的 `reset`。重置只停止重用旧样本，不能改变当帧的半影调色阶段。

### 计算方法与适用条件

#### GCS 感知压缩空间 5-Tap Catmull-Rom TAA 与单帧抖动保护（`shaders/post/post_taa_aces.slang`）
- **GCS 压缩感知空间与 `10×10` LDS 邻域统计**　`cs_taa` 先将 3×3 邻域（含 1 px 环绕边）载入 `10×10` LDS，邻域统计与历史混合在有界感知域内进行，解码以 `min(g, 0.9998)` 守卫奇点：
  $$\operatorname{GCS}(c) = \frac{c}{c + 0.17}, \qquad \operatorname{GCS}^{-1}(g) = \frac{0.17\,g}{1 - \min(g,\ 0.9998)}$$
- `gatherDisplayFootprint` 在同一 3×3 邻域计算滤波色、颜色区间、均值、标准差、变化量与最大 Alpha。天空运动矢量由正交视空间反投影与单次 `prev_view_proj` 求得；几何边缘执行 5-tap Catmull-Rom 历史采样（零运动像素复用已载入中心纹素），`cs_tonemap` 在非原生重构（`enable_taa == 2`）跳过 `10×10` LDS 填充与屏障。运动像素同时受颜色区间与方差盒约束，静止细线将裁剪系数从 `1.25` 放宽至最多 `2.25`。
- **历史 Alpha 编码与防闪烁门控**　历史 Alpha 编码 32 个表面桶、4 种状态与 64 档对比度（位布局见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。同桶孤立亮度偏移由 `deferDisplayClamp` 延迟一次裁剪并按延迟权重将局部反射响应从 `r` 混合至 `r²`。静止镜头下仅在有效表面连续换桶时，`displayCoverage` 放宽裁剪并积累子像素覆盖率（每帧移动 `< 0.01 px` 权重为 1、`0.09 px` 降为 0，失效标记与天空不参与）。
- **纯天空透明粒子残影消除**　当 3×3 全为无点光源标记的普通天空时，关闭静止细线历史放宽与跨帧对比度余量，`resolveChange` 按历史色与当前滤波色最大通道感知差（`0.035..0.21`）平滑提高当前帧权重。星点、日月盘与环境亮点写入 `0.25` 以保护细节历史。邻域接触几何时，快速响应需中心反射变化标记与邻域支持，抖动帧的静止细线与高对比细节抑制单次反射命中重置历史，无抖动帧保留整片反射切变的首帧响应。

#### 64 桶截尾对数自动曝光（`shaders/post/auto_exposure.slang`）
每帧在每个 2×2 区域选择一个抖动样本。第 0 桶排除过暗值，其余 63 桶覆盖 24 档对数亮度。剔除最暗 10% 和最亮 5% 后，用剩余样本的对数均值还原几何平均亮度，再按相机中灰键与调节范围求目标 EV。有效样本不足 16 时沿用上帧曝光，重置时采用基准 EV。适应使用游戏时间增量。
$$E_{t} = E_{\text{target}} + (E_{t-1} - E_{\text{target}})\exp(-k\,\Delta t), \qquad k = \begin{cases} 1.8, & \text{变亮} \\ 2.6, & \text{变暗} \end{cases}$$

[自动曝光](../../shaders/post/auto_exposure.slang)的直方图与适应在 `AsyncCompute` 队列共用视口的 272 B 缓冲。适应时清空桶并写入跨帧输出。首帧、帧号不连续、`CAMERA_FLAG_RESET_PROBES` 或上帧 EV 非有限时重置。仅触发 `CAMERA_FLAG_CAMERA_CUT` 的连续快速转向仍平滑适应。固定曝光与物理曝光不派发这两步。

#### 曝光自适应 5 象限 Karis Bloom、CAS 与风格化半影
- **Bloom**　`BloomPrefilterDownMip0` 读取 `prod::Exposure::NAME` 并与 `cs_tonemap` 共享 `shaders/core/lighting_exposure.slang` 的 `resolvedExposureEv`（读取本帧 `ExposureAdapt` 已更新的 `stamp == frame + 1` EV），按曝光缩放自适应阈值、软膝与保色相萤火虫上限，将 13-tap 采样拆为 5 个重叠 $2\times 2$ 象限分别乘以 $w_k = \frac{1}{1 + Y_k}$ 合成。上下采样采用 `10×10` / `9×9` LDS 瓦片预载。
- **CAS、半影与 ACES**　`gradePenumbra` 按场景线性亮度与反照率亮度之比定位明暗交界（`SHADING_EMITTER` 取单位反照率）。原生 TAA 在读取当前 HDR 与 `GBuf_Albedo` 时先调色再执行统计、钳制与混合（不重复处理历史，测光与 Bloom 消费调色后图像）；其他路径在 `cs_tonemap` 调色。`cs_tonemap` 对原生几何执行 5-tap CAS，合成 Bloom、应用曝光与 ACES 输出 sRGB；`DebugViewPass` 仅在调试视图 `1..=7` 内派发。

#### 最终显示空间 HUD 合成
`CasBloomAcesTonemapPass` 之后，`Tonemap` 依次按需录制 `DebugViewPass` 与 `HudComposite`（均位于呈现与回读之前）：
1. [hud.rs](../../crates/render-post/src/hud.rs) 从 `RenderSnapshot.extensions` 读取 [`HudFrame`](engine-hud.md)，空帧或全被裁掉时跳过上传与派发；非空时按最终输出尺寸生成稀疏 `16×16` 分块。超出 32 位索引范围或分块分配失败时传播 `HudBatchError`，不写入映射槽。
2. `HudUploads::prepare` 只复用宿主已等待完成的帧槽，按[布局](../data-structures-and-abi.md)检查地址及容量，依次写入图元、分块和索引。`HudDisplayList` 最小 4 KiB，按二次幂增长。扩容时三段写入全部成功才替换旧槽。错误会中断录制并保留出错阶段。锁在登记 RDG 访问前释放。
3. `HudComposite` 在 `Graphics` 队列以计算任务对 `ldr_output` 声明 `ComputeStorageReadWrite`；[hud.slang](../../shaders/post/hud.slang) 用 `linearGroup` 还原二维派发分块号，单线程按索引顺序以源 Alpha 混合显示空间 RGB 并仅写回命中像素。

## 修改与扩展

接入新重构方式时优先实现 `ReconstructionProvider`。改变合成顺序时明确每个节点的色彩空间和屏幕坐标，检查原生路径、降级路径、调试视图及抓帧。

### 录制契约

- [构建脚本](../../crates/render-post/build.rs)声明 10 个计算着色器目标。[管线表](../../crates/render-post/src/pipelines.rs)按设备延迟创建。修改推送常量时同步核对 Slang 字段和 Rust 的 `assert_push_abi!`。
- 所有使用相机地址的阶段都声明 `prod::View` 及相机缓冲读取。外部提供者从 `prod::ReconstructionInputs` 取得引导，输出声明 `ExternalWrite`，预留的计算回退读取相机和 HDR。原生路径输出声明 `ComputeStorageWrite`。
- [Bloom](../../crates/render-post/src/bloom.rs)首级读取重构 HDR 与当前曝光，降采样按层读前一级，升采样对目标级读改写。输出尺寸不足时同时省略不存在的降采样和对应升采样。
- [调试着色器](../../shaders/post/debug_view.slang)所有内置模式都读相机、可见性描述和 `vis64`。模式 1–4 额外读取十个传统网格、三角簇和体素列表。模式 1–6 采样法线图，模式 7 只采样运动图。新增分支要同步更新 [debug_view.rs](../../crates/render-post/src/debug_view.rs) 的描述符与缓冲依赖。

## 验证与排障

在仓库根目录运行 `cargo test -p render-post`。CPU 测试用[渲染图编译](../../crates/render-post/src/tests.rs)核对重置时的历史依赖与剔除，用[主机映射缓冲](../../crates/render-post/src/hud/tests.rs)检查图元顺序、地址溢出、跨槽隔离及扩容写入失败后的复用。

运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`，按[真机夹具](engine-gpu-tests.md)核对冷曝光与模式切换、切镜后的边缘像素、外部求值失败当帧和后续帧、调试视图后的 HUD 字形与透明叠加。NGX 真机分支另需 SDK 和 RTX 设备。

### 关联文档

- 显示历史 Alpha、HUD 结构体与 ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)
- NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生重构插件：[render-ngx.md](render-ngx.md)
- ISO 12232 EV100 物理曝光基准：[engine-render-core.md](engine-render-core.md)
