# `engine-vfx` — Niagara 风格模块化粒子、刀光丝带与动态光效

- **所属层级**：Layer 1 — 资产与模拟领域层（Modular VFX Asset & Camera-Relative Frame Packet Compiler Layer）
- **Crate 路径**：`crates/engine-vfx`
- **工作区依赖**：仅 `engine-core`（及 `glam`、`bytemuck`、`serde`），**零 Vulkan / RHI / ECS 依赖**。

---

## 1. 模块职责与系统定位

`engine-vfx` 对标 Unreal Engine 6 Niagara 模块化架构，负责特效资产建模、CPU 发射生命周期推进、绑骨刀光/闪电几何细分以及向渲染线程编译大世界相机相对帧包 `VfxFramePacket`：

1. **`System -> Emitter -> Module Stack -> Renderer` 声明式特效模型（`asset`）**：支持循环/单次发射器、三路发射率（瞬时 Burst / 每秒 Rate / 每米移动 Per-Meter）、6 类生成形状（点/球/圆环/圆锥/盒/线段）、4 节点颜色与尺寸曲线、力场模块栈（重力、阻尼、3D Curl Noise、绕轴漩涡、点吸引子、地面弹性反弹）以及 Sprite（7 种程序化 SDF 形态）、Ribbon 与动态光源三类渲染器。
2. **零耦合事件通道（`VfxDataChannel`）**：动画通知（UAF）、移动与战斗逻辑仅向通道压入 `VfxBurstEvent` 或 `VfxLightningEvent`，无需直接持有渲染或 GPU 资源引用。
3. **完整声明式资产管线与零延迟绑骨丝带（`runtime`）**：
   - `VfxWorld` 采用 $O(1)$ 代际槽位表（`slots` / `free_slots` / `active_slots`，`VfxInstanceHandle` 打包 `(generation << 32) | slot_idx`）管理实例与`max_particle_life_remaining_s` 寿命上界跟踪（替代 180 帧硬编码驻留猜测）；完整支持 `VfxRenderer::Sprite` / `VfxRenderer::Ribbon` / `VfxRenderer::Light`、`SimSpace::World / Local`、`SimTarget::GpuCompute / Stateless`、实体挂载系统与视距外裁剪防补发；仅给含 `VfxRenderer::Sprite` 的发射器分配 GPU 持久发射器槽，并在实体销毁时清理对应附着丝带（配合 `VfxFramePacket::has_gpu_work()` 短路零粒子/丝带帧的 Niagara Pass）；
   - 在 `BoneSockets` 更新后同步采样附着实体与武器根部/剑尖双轨大世界坐标，执行均匀三次 Catmull-Rom 曲面细分生成平滑刀光网格，并在 `tick_and_compile` 中统一转换为相机相对 FP32 坐标交付 `render-effects::NiagaraStage`；场景特定战斗技能预设已迁出至 `scenes/afterlight/src/combat/vfx_presets.rs`，确保 `engine-vfx` 保持 100% 领域无关。

---

## 2. 真实源码目录结构

```text
crates/engine-vfx/src/
├── lib.rs             # 公共类型与常量重导出
├── asset.rs           # VfxSystemAsset, VfxEmitterAsset, ColorCurve4, SizeCurve4, EmitterSpawn, ForceModules, RendererSpecs
├── gpu_types.rs       # GPU 容量常量与 #[repr(C)] Pod ABI 结构体 (GpuVfxParticle, GpuVfxEmitterDesc, GpuVfxSpawnBatch, GpuVfxRibbonQuad, VfxFramePacket::has_gpu_work)
└── runtime/
    ├── mod.rs         # VfxWorld 主状态机、代际实例槽管理、三路发射累加器与 tick_and_compile 编排
    ├── types.rs       # VfxInstanceHandle, VfxRibbonStyle, VfxDataChannel, VfxBurstEvent, VfxLightningEvent, VfxAttachedRibbon 与内部槽结构
    ├── ribbons.rs     # 附着武器刀光采样、Catmull-Rom 双边丝带细分与分形闪电弧发射
    ├── compile.rs     # 相机相对发射器描述符、SpawnBatch、动态光源编码与数学辅助函数
    └── tests.rs       # 发射器、丝带、实体清理与 VfxFramePacket 单元测试
```

---

## 3. 核心数据结构与 GPU ABI 布局

- **全局 GPU 预算常量**：
  - `GPU_VFX_MAX_PARTICLES = 65_536`（瘦身至 **4.0 MiB**，较旧 208 B 布局直降 **69%**）
  - `GPU_VFX_PERSISTENT_EMITTERS = 1_024`（持久 GPU 发射器常量表 **256 KiB**，空闲槽 FIFO 与延迟回收）
  - `GPU_VFX_MAX_EMITTERS = 256`（单帧增量更新上限）
  - `GPU_VFX_MAX_SPAWN_BATCHES = 512`
  - `GPU_VFX_MAX_RIBBON_QUADS = 16_384`

| `#[repr(C)]` 结构体 | 精确大小 | 核心布局说明 |
| :--- | :---: | :--- |
| `GpuVfxParticle` | **64 B** (`4 × 16 B`) | 瘦身逐粒子热状态：相机相对 `pos_age`、`vel_life`、`size_rot`、`meta`（持久发射器槽索引与标志、随机种子、压缩半精度染色值），消除 128 B 发射器常量冗余拷贝 |
| `GpuVfxEmitterDesc` | **256 B** (`16 × 16 B`) | 持久 1,024 槽发射器常量：相机相对 `origin_scale`、`rotation`、重力/阻力、Curl Noise/相对地面高度、漩涡轴、吸引子、反弹恢复系数、`render_flags[3]`（bit0 地面反弹 / bit1 `SimSpace::Local` / bit2 `SimTarget::Stateless`）、`pad0[0]`（持久槽号按位写入，着色器以 `asuint(fresh.pad0.x)` 解码）、`color_stops: [[f32; 4]; 4]` 与 `size_stops` |
| `GpuVfxSpawnBatch` | **112 B** (`7 × 16 B`) | `header: [persistent_emitter_slot, count, shape_kind, vel_kind]`、形状参数、初始速度锥、寿命/尺寸范围与随机种子 |
| `GpuVfxRibbonQuad` | **112 B** (`7 × 16 B`) | 双边四边形四个相机相对顶点 `(p0, p1, p2, p3)` + `u0/u1`、噪声侵蚀、UV 滚动速度、首尾颜色与材质风格参数 |
| `VfxDynamicLight` | **48 B** | CPU 结构体，`position: [f64; 3]` (24 B) + `color: [f32; 3]` + `intensity` + `range` + `radius`（自动注入当帧场景点光源列表） |

---

## 4. 跨模块协议与大世界坐标契约

- **FP64 权威存储 $\to$ 相机相对 FP32 编译协议**：`VfxWorld` 内部所有发射器原点、移动历史、刀光采样与闪电端点均采用 `DVec3` 双精度世界坐标；`tick_and_compile(dt, camera_world_pos)` 在生成 `VfxFramePacket` 时统一减去 `camera_world_pos`（含地面反弹平面 $y_{\text{rel}} = y_{\text{ground}} - P_{\text{cam},y}$），渲染侧 `render-effects` 每帧再向存活 GPU 粒子池注入 `cam_shift = prev_cam - cur_cam`，确保远离世界原点数十公里时特效零抖动。
- **提取与渲染**。游戏线程的 `engine-sim::VfxExtractor` 依次同步挂载变换、采样丝带、编译帧包。它通过 `SnapshotExtensions` 发布 `VfxFramePacket`，并在有动态灯时同时发布 `DynamicLightPacket`。首个有 GPU 工作的帧包及空闲后恢复的首包设置 `reset_pool`，仅含灯光的帧无需启动粒子计算。
- **注册与实例**。同名注册保留 `VfxSystemId`。运行中的实例持有创建时的 `Arc<VfxSystemAsset>`，新实例读取新版本，避免旧实例的爆发记录和发射器布局错配。外部使用代际句柄，实例和累加器均为模块内部状态。
- **持久槽位与单帧预算**。创建前检查整个系统的 Sprite 槽位需求。槽位不足或系统 ID 无效时，`spawn_system` 与 `spawn_attached_system` 返回 `None`，不会部分占槽。事件通道仅尝试当帧投递。退役时仍有粒子的槽位保留至模拟时钟达到最后一批粒子的寿命上界，按需回收。视距外和超出单帧描述符预算的发射器都推进爆发记录与位移原点，恢复时不会补发过期粒子。


---

## 5. 核心算法与数学公式

### 5.1 三路发射率分数累加器（`runtime/mod.rs`）
- **连续速率**：$A_r \leftarrow A_r + r_{\text{sec}}\Delta t,\ n_r = \lfloor A_r \rfloor,\ A_r \leftarrow A_r - n_r$。
- **每米位移发射**。初始原点包含缩放和旋转后的局部偏移，静止实例首帧位移为零。$A_d \leftarrow A_d + \|\mathbf{x}_t - \mathbf{x}_{t-1}\|_2 \cdot r_{\text{meter}},\ n_d = \min(64, \lfloor A_d \rfloor),\ A_d \leftarrow A_d - \lfloor A_d \rfloor$。
- **4 节点分段线性曲线**：对归一化年龄 $u \in [0, 1]$，令 $t = 3\operatorname{clamp}(u, 0, 1)$，$i = \min(\lfloor t \rfloor, 2)$，$f = t - i$，输出 $(1 - f)S_i + f S_{i+1}$。

### 5.2 静止防堆积过滤与双轨三次 Catmull-Rom 刀光细分
- 当新采样与队首采样的剑柄与剑尖位移平方同时小于 $0.0025\text{ m}^2$（$< 5\text{ cm}$）时自动丢弃，避免角色持剑静止时重叠退化四边形。
- 对每对相邻历史采样 $(s_1, s_2)$ 取端点钳制控制点 $(s_0, s_1, s_2, s_3)$，按 `SUBDIV = 4` 等分 $t \in [0, 1]$，对根部 `base` 与尖端 `tip` 同步求值三次 Catmull-Rom 曲线：
  $$\mathbf{C}(t) = \frac{1}{2}\Big(2\mathbf{P}_1 + (-\mathbf{P}_0 + \mathbf{P}_2)t + (2\mathbf{P}_0 - 5\mathbf{P}_1 + 4\mathbf{P}_2 - \mathbf{P}_3)t^2 + (-\mathbf{P}_0 + 3\mathbf{P}_1 - 3\mathbf{P}_2 + \mathbf{P}_3)t^3\Big)$$

### 5.3 端点锁死正弦包络闪电弧
在起止点连线的正交基 $(\hat{\mathbf{e}}_1, \hat{\mathbf{e}}_2)$ 上，对内部折点 $t = i/N$ 施加随寿命二次衰减的正弦包络随机横向抖动：
$$\mathbf{p}_i = \operatorname{lerp}(\mathbf{p}_{\text{start}}, \mathbf{p}_{\text{end}}, t) + (r_x\hat{\mathbf{e}}_1 + r_y\hat{\mathbf{e}}_2)\cdot J_m \sin(\pi t)$$
保证首尾两端点严格锚定在施法者与受击点上（$\sin 0 = \sin\pi = 0$），中间弧段呈现自然分形电弧跳动。

---

## 6. 相关文档

- GPU Compute 粒子模拟与 HDR 光栅化（`NiagaraStage`）：[render-effects.md](render-effects.md)
- 武术战斗与四季天气特效应用：[scene-afterlight.md](scene-afterlight.md)、[scene-meadow.md](scene-meadow.md)
