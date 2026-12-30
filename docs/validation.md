# 交付验证与性能基线

本页记录当前可复用的真机性能基线、渲染路径权衡、画质门禁与资源校验验收标准；本地自动化门禁与脚本用法见[推送前的本地检查](automation.md)，画质判定阈值明细见[采集手册](modules/engine-harness.md)。

## 参考环境与测量纪律

- **参考硬件与构建**：Windows x64、Ryzen 7 9700X、GeForce RTX 5070（驱动 621.47），工具链以 `rust-toolchain.toml` 为准（Rust 1.101.0），默认 Release 构建，1280×720（及 1080p 对照）离屏输出，运行前预热离线烘焙缓存并包含 10 帧内部预热。
- **口径分离**：普通吞吐关闭资源校验、HUD、录制与 GPU 时间戳；资源完整性使用 `--validate-resources` 单独执行；GPU Pass 耗时使用 `--gpu-profile <csv> [--gpu-overlap]` 单独采集。
- **指标边界**：GT（游戏线程）与 RT（渲染线程）为 CPU 耗时；`GPU slot-wait` 为宿主等待飞行帧槽时长，不等价于 GPU 耗时；Graphics、AsyncCompute 与 Transfer 队列并发执行，时间不可相加；峰值显存取引擎分配器报告的 `peak_local`（不含驱动内部池与桌面占用）。
- **对照原则**：路线进度由采样帧数决定，增减帧数会改变每帧位移与流送负载。回归对比须同机交替跑新旧版本并报告中位数、波动范围与尾部延迟；推送前门禁不按固定 FPS 拦截不同硬件。

## 代表性 Release 基准与渲染路径对照

### 默认配置与参考路径基线

以下为 RTX 5070 Release 关闭资源校验与时间戳时的多轮中位数参考（`--benchmark 240 --check-queues standard`，10 帧预热，默认 PTLAS + 屏幕优先混合反射）：

| 场景与配置 | FPS 中位数 | GT ms | RT ms | 帧槽等待 ms | 峰值显存 MiB |
| --- | ---: | ---: | ---: | ---: | ---: |
| Afterlight 720p（默认） | 119.4–123.9 | 2.92–3.20 | 4.91–5.38 | 2.71–3.08 | 2,190.3 |
| Afterlight 1080p（默认） | 71.1 | 3.22 | 5.17 | 8.70 | 2,910.2 |
| Afterlight 720p 逐灯参考（`clustered + vsm + ibl`，关反射/透射） | 134.9 | 2.83 | 3.65 | 3.63 | 1,227.1 |
| Meadow 720p（默认） | 184.6–187.8 | 0.10–0.11 | 0.74–0.83 | 4.52–4.54 | 1,638.3 |

独立队列时间戳（`--gpu-profile`，`Isolated` 模式多轮中位数，各队列并发不可相加）：

| 路线（720p） | 图形均值 / P95 ms | 异步计算均值 / P95 ms | 传输 P95 ms |
| --- | ---: | ---: | ---: |
| Afterlight 160 帧 | 7.42 / 9.31 | 2.96 / 3.78 | 0.29 |
| Meadow 240 帧 | 5.51 / 6.44 | 1.51 / 1.90 | 0.01 |

### 渲染路径与光追后端权衡（Afterlight 720p）

单轮路径对照（不用于区分 1 FPS 以内波动）；Meadow 240 帧在开启 HUD、切换 VSM、切换屏幕空间光线时参考吞吐分别为 ~193、~190、~273 FPS：

| Afterlight 配置 | 帧数 | FPS | RT ms | 峰值显存 MiB | 关键权衡说明 |
| --- | ---: | ---: | ---: | ---: | --- |
| 默认 PTLAS | 240 / 900 | 129.2 / 133.9 | 5.05 / 4.81 | 2,190.3 | 默认全特性硬件光追路径，长路线零溢出 |
| `--ray-backend khr-tlas` | 240 | 130.5 | 5.04 | 2,202.7 | 保留 CLAS 集群底层，顶层改用 KHR TLAS |
| `--ray-backend khr`（纯 KHR） | 240 | 52.1 | 16.95 | 7,409.7 | 按精确姿态复用并共享暂存，但动态蒙皮仍需独立 BLAS |
| `--shadows vsm` | 240 | 95.2 | 5.39 | 2,482.7 | 虚拟阴影贴图缓存路径，改变遮挡与缓存开销 |
| `--rays screen` | 240 | 174.4 | 4.74 | 1,780.3 | 仅屏幕空间追踪，缺失屏外几何与光源信息 |
| 开启 `--hud` | 240 | 129.7 | 5.02 | 2,190.3 | `HudComposite` GPU 均值 ~0.0014 ms（不含 CPU 组装） |
| `afterlight-combat` | 60 | 136.4 | 2.04 | 2,256.1 | 密集 Niagara 战斗特效舞台 |

### GPU 主要 Pass 热点与光追持久池容量

- **720p 240 帧热点均值（`--gpu-profile <csv> --gpu-overlap`，队列并发不可相加）**：
  - Afterlight：PTLAS 构建 ~0.86 ms、GI12 探针 ~0.84 ms、光追阴影 ~0.60 ms、混合反射追踪 ~0.45 ms、局部光可见性 ~0.36 ms。
  - Meadow：GI12 探针 ~0.86 ms、光追阴影 ~0.52 ms、首次簇可见性 ~0.43 ms；半分辨率 GTAO 直接采样双边滤波 ~0.033 ms。
- **光追持久池预算**：动态预留 65,536 槽、静态 131,072 槽（总计 196,608，含 256 个空间分区与全局分区），PTLAS 按高水位增长（满额 196,608 槽时存储 49.34 MiB、构建暂存 17.74 MiB），可完整覆盖 Afterlight 240/900 帧且零实例丢弃。

### 分区流送与 ECS 基准

使用 Release 版[分区基准](../crates/engine-world/examples/partition_bench.rs)在 16 个 32 m 区块、100,000 实体、4 个 I/O 线程、单次构建上限 2,048 行条件下 6 轮中位数：

| 指标 | 普通网格（`wcell mesh`） | 共享父级（`wcell linked`） |
| --- | ---: | ---: |
| 流送至收敛 | 18.76 ms | 19.34 ms |
| 有提交调用 P95 | 0.614 ms | 0.651 ms |
| 16 区块卸载总计 / 最慢单块 | 5.59 ms / 0.512 ms | 42.82 ms / 2.854 ms |

同世界上先校验实体 ID 与顺序一致，再交替执行 31 轮查询中位数：全激活（100,000 / 100,000）时逐行 `1,002.95 µs` vs 按页 `34.60 µs`（29.0×）；部分激活（18,750 / 100,000）时逐行 `992.00 µs` vs 按页 `11.20 µs`（88.6×）。该基准仅衡量 ECS 分页查询与区块流送，不覆盖物理、动画与 GPU 负载，且 2,048 行上限不等于帧时间上限。

```powershell
cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell mesh
cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell linked
cargo run --release -p engine-world --example partition_bench -- 100000 4 json mesh
```

## 画质门禁、光影不变量与资源验收标准

### 闪烁审计与舍入/抖动/运动区分

`--quality-gate` 与 `--flicker-audit` 在原生 1280×720 TAA 下检查 4 组对照：`held_no_jitter`、`held_jitter`、`steady_jitter`、`steady_motion`（亮度采用 Rec.709、0–255 量程，三帧反转仅计连续反向变化的较小振幅）。

- **深度 1 ULP 舍入过滤**：静止无抖动时相邻正深度的 1 ULP 浮点舍入在剔除后统计变化率（零深度与可见几何切换始终计入），与真实抖动组（深度变化 ≥ 64.5%）以 1% 为分界；抖动组同时要求相邻颜色帧有变化，防停帧漏检。
- **运动对照双下限**：运动组逐对同时满足绝对下限与同轮同相位冻结抖动组的 2× 下限，避免抖动噪声冒充真实运动。
- **冻结与稳态基线**：参考机位下 `held_no_jitter` 反转峰值 ≤ 4.7，`steady_jitter` 峰值 5.9–7.0（Afterlight / Meadow），两组严重反转（>22）均为 0；开启屏幕优先混合反射时，冻结与稳态抖动严重反转同样为 0。

### 光影与连续性不变量

- **日间 VSM 遮挡与恢复**（[daylight.rs](../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs)）：晴天 13.5 时固定市场机位关闭局部灯阴影，依次开启、关闭、恢复 VSM。开启相对关闭在树冠与路缘须产生 >16 级变暗像素（参考 82.1% / 51.3%），受光路面平均绝对差 ~1.94 级，复原前后三区误差均 <2 级。`--check-queues vsm` 核对实际阴影页命中与零丢弃；将 `--shadow-job-limit` 压至 1 的负例须触发重试并返回退出码 1。
- **屏外反射与混合追踪**（[optics.rs](../crates/engine-gpu-tests/tests/gpu_suite/optics.rs)）：全黑非金属接收面在默认自动路径下可反射屏外发光体（红通道均值 225），纯屏幕路径保持低值（3.49）。湿路反射按 GGX 宽度 `α = r²`（粗糙度 0.18–0.38）混合；TAA 抖动下移走并放回镜外红墙时接收面即时响应且无 >8 级反向跳变；近场风动反射在默认 PTLAS 与 `khr-tlas` 路径生效。
- **HLOD 往返与三季过渡**（[continuity.rs](../crates/engine-gpu-tests/tests/gpu_suite/continuity.rs)）：细长店招灯管采用 4 对确定性采样，固定机位 6 镜头 3 轮往返相邻帧 >8 / >22 差异峰值 35 / 5（门槛 <64 / <16）。Meadow 18 秒三季过渡（432 帧）在采样时应用线性 RGB 调色矩阵与 `winter_w²` 覆雪曲线，最大单帧亮度跳变 ≤ 1.95/255，风格化半影在原生 TAA 前与反照率对齐。

### 资源验证与窗口验收标准

- **全路径 `--validate-resources` 零缺陷门槛**：覆盖 Afterlight（默认 40/240/900 帧、KHR-TLAS、纯 KHR、战斗、HUD+VSM、日间 VSM）与 Meadow（默认 60 帧、VSM、KHR-TLAS、纯 KHR、HUD+VSM），全部路线均须满足 **`live = 0`、`faults = 0`、队列 `overflow = 0`、动态光追实例 `dropped = 0`**。
- **真实 GPUI 窗口验收**：Afterlight 默认仅显示视口与控制台，Meadow `--ui-tab assets` 显示资产面板；两者均验证非零视口、真实 RDG Pass 执行与 GPUI 绘制，覆盖启动关闭、正常关闭与最小化后关闭，销毁时满足 `live = 0, faults = 0`。

## 已知局限

- 纯 KHR 回退路径仍具较高显存（~7.4 GiB）与 CPU 提交成本，植被走静态 BLAS 不含风动反射变形，且运动矢量不补上一帧骨骼变形。
- `engine-input` 已覆盖原生窗口钩子、失焦释放、重载清键、手柄死区、热插拔与振动路由测试，但实体 XInput 手柄的物理摇杆、扳机与震动手感需接真机外设人工复核。
- 画质门禁仅覆盖内置参考机位与既定镜头序列，不能排除其他资产、驱动或视角的局部伪影；动态镜头的全画面计数混含真实运动与遮挡变化。
