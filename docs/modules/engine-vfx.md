# `engine-vfx` — 粒子发射器、丝带与灯光数据

- **Crate 路径**　[`crates/engine-vfx`](../../crates/engine-vfx/Cargo.toml)
- **实现入口**　[asset.rs](../../crates/engine-vfx/src/asset.rs) · [gpu_types.rs](../../crates/engine-vfx/src/gpu_types.rs) · [lib.rs](../../crates/engine-vfx/src/lib.rs)

## 职责与边界

特效包管理发射器配置、CPU 侧运行状态以及交给 GPU 的记录。粒子模拟和绘制由 `render-effects` 录制，场景负责触发、挂点和销毁。

## 数据流与生命周期

场景注册资产并创建实例，仿真按游戏时间累计发射量，采样附着点并更新丝带历史。准备帧时按视图原点编码记录。实例结束后停止新增记录，历史和关联灯光按各自寿命退出。

### 协作模块与运行条件

`engine-vfx` 采用 Niagara 模块化架构，保持领域无关（场景预设由各场景包定义），负责特效资产建模、CPU 发射生命周期推进、绑骨刀光/闪电细分以及大世界相机相对帧包 `VfxFramePacket` 编译：

1. **声明式特效模型（`src/asset.rs`）**　`System -> Emitter -> Module Stack -> Renderer` 四级模型，支持循环/单次发射器、三路发射率（Burst / Rate / Per-Meter）、6 类生成形状（点/球/圆环/圆锥/盒/线段）、4 节点颜色与尺寸曲线、力场模块栈（重力、阻尼、3D Curl Noise、绕轴漩涡、点吸引子、地面弹性反弹），以及 Sprite（7 种程序化 SDF 形态）、Ribbon 与动态光源三类渲染器。
2. **解耦事件通道（`VfxDataChannel`）**　动画通知（UAF）、移动与玩法逻辑仅压入 `VfxBurstEvent` 或 `VfxLightningEvent`，不持有渲染或 GPU 资源引用。
3. **实例运行时与绑骨丝带（`src/runtime/`）**
   - `VfxWorld` 通过 $O(1)$ 代际槽位表（`VfxInstanceHandle` 打包 `(generation << 32) | slot_idx`）管理实例，并以 `max_particle_life_remaining_s` 跟踪粒子寿命上界；支持 `VfxRenderer::{Sprite, Ribbon, Light}`、`SimSpace::{World, Local}`、`SimTarget::{GpuCompute, Stateless}`、实体挂载与视距外裁剪；仅为含 `Sprite` 的发射器分配 GPU 持久发射器槽，实体销毁时同步清理附着丝带（`VfxFramePacket::has_gpu_work()` 短路无粒子/丝带帧的 Niagara Pass）。
   - 在 `BoneSockets` 更新后采样附着实体与武器双轨世界坐标。投影时用三次 Catmull-Rom 曲线细分生成刀光网格，交付相机相对 FP32 坐标给 `render-effects::NiagaraStage`。

### 一次推进，多原点编译

[`VfxWorld::advance_frame`](../../crates/engine-vfx/src/runtime/mod.rs) 每步消费一次事件、推进时钟、更新发射状态和轨迹年龄。主相机与附加原点共同决定激活范围。每个实例只需进入任一原点的视距，各视图共用描述符预算、生成环上限、持久槽和随机种子。发射记录保留对应资产版本，即便最后一次爆发后实例立即退役，该帧仍可编译。下一步清空记录并复用容器容量。

在下一次修改世界前，对每个视图调用只读的 [`compile_frame`](../../crates/engine-vfx/src/runtime/compile.rs)。发射器和丝带从世界坐标投影，闪电按该视图朝向重新展开。单视口可直接调用 `tick_and_compile`。所有投影描述的是同一次模拟，同一设备粒子池不得重复执行这一帧的生成和积分。

### 帧包和设备布局

[GPU 类型与容量](../../crates/engine-vfx/src/gpu_types.rs)区分粒子池、持久发射器表、当帧描述符更新、生成批次和丝带四边形。`GpuVfxParticle` 的 `meta.x` 低位是持久槽，高位是标志，负年龄表示死亡。生成批次指向持久槽，丝带四顶点相对当前相机。动态灯在 CPU 保留双精度世界坐标，注入当帧光源列表。结构大小与编译检查见[数据结构与 ABI](../data-structures-and-abi.md)。
### 跨模块协议与大世界坐标契约

- **相机相对坐标**　`VfxWorld` 内部发射器原点、移动历史、刀光采样与闪电端点均采用 `DVec3`。[`encode_emitter`](../../crates/engine-vfx/src/runtime/compile.rs) 将资产中的 `ground_bounce_y` 从 `f32` 扩为 `f64`，减去相机高度后才将差值写入 `curl_ground.w`。这能保留相机的亚米位移，地面本身仍受资产精度限制。[`niagara_sim.slang`](../../shaders/effects/niagara_sim.slang) 每帧以 `cam_shift = prev_cam - cur_cam` 更新存活粒子和持久表，世界空间有状态粒子使用该平面反弹。
- **提取与渲染**　游戏线程在 [`PreparedFrame::prepare_for_views`](../render-snapshot.md) 同步挂载变换、采样丝带、编译主视图包。`VfxExtractor` 对主原点共享 `VfxFramePacket`，其他原点按需编译，并将动态灯追加到 `DynamicLightPacket`。首个有 GPU 工作的帧包及空闲后恢复的首包设置 `reset_pool`，仅含灯光的帧不启动粒子计算。
- **注册与实例版本**　同名注册保留 `VfxSystemId`。运行中实例持有创建时的 `Arc<VfxSystemAsset>`，新实例读取新版本，避免旧实例的爆发记录和发射器布局错配。
- **持久槽位与单帧预算**　创建前整体检查 Sprite 槽位需求，不足或系统 ID 无效时 `spawn_system` / `spawn_attached_system` 返回 `None` 且不部分占槽。事件通道仅尝试当帧投递。退役时仍有存活粒子的槽位保留至模拟时钟达到最后一批粒子的寿命上界后按需回收。视距外和超出单帧描述符预算的发射器仍推进爆发记录与位移原点，恢复时不补发过期粒子。
- **生成环的并发上限**　`VfxFramePacket::requested_particles` 按发射器顺序累加通过视距和描述符筛选的请求（单个请求饱和至 `u32::MAX`）。同一派发最多生成 `GPU_VFX_MAX_PARTICLES` 个粒子。末批按剩余容量截断，后续请求当帧丢弃，仍消费爆发、位移和时间。下一帧仅继承有限的小数余量。这样并发线程不会在同一轮写入同一环槽，旧帧粒子仍按环形池语义被替换。

### 计算方法与适用条件

#### 爆发时刻与连续发射（[`src/runtime/types.rs`](../../crates/engine-vfx/src/runtime/types.rs)）
- **爆发**　`register_system` 将发射时刻排序一次，无法触发的 NaN 排在末尾。每个 Sprite 实例独立维护下一条记录的位置，单帧只消费到期项，同刻计数饱和相加。视距和描述符预算裁剪仍推进位置，循环重启时归零。同名替换的旧实例继续沿旧资产的时间表推进。
- **连续速率**　$A_r \leftarrow A_r + r_{\text{sec}}\Delta t,\ n_r = \lfloor A_r \rfloor,\ A_r \leftarrow A_r - n_r$。
- **每米位移发射**　初始原点包含缩放和旋转后的局部偏移，静止实例首帧位移为零。$A_d \leftarrow A_d + \|\mathbf{x}_t - \mathbf{x}_{t-1}\|_2 \cdot r_{\text{meter}},\ n_d = \min(64, \lfloor A_d \rfloor),\ A_d \leftarrow A_d - \lfloor A_d \rfloor$。
- **4 节点分段线性曲线**　对归一化年龄 $u \in [0, 1]$，令 $t = 3\operatorname{clamp}(u, 0, 1)$，$i = \min(\lfloor t \rfloor, 2)$，$f = t - i$，输出 $(1 - f)S_i + f S_{i+1}$。

#### 静止防堆积过滤与双轨三次 Catmull-Rom 刀光细分（`src/runtime/ribbons.rs`）
- 新采样与队首采样的剑柄与剑尖位移平方同时小于 $0.0025\text{ m}^2$（$< 5\text{ cm}$）时丢弃，避免静止重叠退化四边形。
- 对每对相邻历史采样 $(s_1, s_2)$ 取端点钳制控制点 $(s_0, s_1, s_2, s_3)$，按 `SUBDIV = 4` 等分 $t \in [0, 1]$，对根部 `base` 与尖端 `tip` 同步求值三次 Catmull-Rom 曲线：
  $$\mathbf{C}(t) = \frac{1}{2}\Big(2\mathbf{P}_1 + (-\mathbf{P}_0 + \mathbf{P}_2)t + (2\mathbf{P}_0 - 5\mathbf{P}_1 + 4\mathbf{P}_2 - \mathbf{P}_3)t^2 + (-\mathbf{P}_0 + 3\mathbf{P}_1 - 3\mathbf{P}_2 + \mathbf{P}_3)t^3\Big)$$

#### 端点锁死正弦包络闪电弧
在起止点连线的正交基 $(\hat{\mathbf{e}}_1, \hat{\mathbf{e}}_2)$ 上，对内部折点 $t = i/N$ 施加随寿命二次衰减的正弦包络随机横向抖动：
$$\mathbf{p}_i = \operatorname{lerp}(\mathbf{p}_{\text{start}}, \mathbf{p}_{\text{end}}, t) + (r_x\hat{\mathbf{e}}_1 + r_y\hat{\mathbf{e}}_2)\cdot J_m \sin(\pi t)$$
保证首尾两端点锚定在起止位置（$\sin 0 = \sin\pi = 0$）。

## 修改与扩展

新增发射方式先确定时间单位、分数余量、暂停和突发上限。扩展 GPU 记录时同步 CPU 定义、生成器、上传容量与 Slang 读取。挂点失效时应明确停止或脱离动作。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-vfx`。

[`runtime/tests.rs`](../../crates/engine-vfx/src/runtime/tests.rs) 在 CPU 帧包中核对错峰生成的实例、乱序与同刻爆发、循环和裁剪恢复。跨视图检查生成批次和种子相同、丝带年龄一致、闪电随相机转向，并在 $2^{24}$ 米高度对照地面、吸引点与发射器的相机相对坐标。布局变更还要跑实际上传和绘制，排查跨帧残留。

参阅 [render-effects](render-effects.md) · [scene-afterlight](scene-afterlight.md) · [scene-meadow](scene-meadow.md)。
