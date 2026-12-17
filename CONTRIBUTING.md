# 开发与验证

先按 [README](README.md) 配置 Rust、Slang 和 Vulkan，以下命令在仓库根目录运行。修改前先阅读 [模块职责](docs/modules.md)，尤其是场景与运行时的接口。跨模块修改可以沿[完整帧生命周期](docs/architecture.md)核对数据归属，用[排查手册](docs/operations.md)记录对照。[文档入口](docs/README.md)按问题整理原理和实现。当前场景的复现步骤见[潮汐港实验](docs/afterlight.md)，[早期整帧评审](docs/engineering-review.md)保留旧场景的工作负载与结论。

## 同步文档

新增工作区包时，可在 [模块手册](docs/modules.md) 标出它在一帧中的位置。包内手册从具体输入和使用者讲起，沿实际调用顺序解释数据如何变化、何时可用、失败如何处理，最后给出源码与验证入口。跨包的约定写在[模块边界](docs/module-boundaries.md)。可复现实验注明版本和条件，原始数据放在[测量目录](docs/measurements/README.md)。

## 基本检查

```powershell
cargo fmt --all -- --check
cargo check --workspace --all-targets --locked
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked
git diff --check
```

完整测试会创建设备，部分测试还会读取仓库资源。只修改任务调度、分区或模拟时，可以先运行较小的集合。

```powershell
cargo test --locked -p engine-core -p engine-jobs -p engine-world -p engine-physics -p engine-mover -p engine-uaf
```

## 修改系统图或组件时

- 先核对[系统边界](docs/system-graphs.md)。World 的只读任务显式声明结果和提交顺序，类型化组件任务遵守阶段可见性。新增跨帧输入必须标明所属帧，不能生成帧内反向依赖。
- 改动组件存储时验证迁移、卸载、代次复用、过期游标和不可见构建。用 `cargo run --release --locked -p engine-world --example partition_bench -- 1000000 4 wcell mesh` 检查带渲染组件的整区生命周期。
- 录制系统改动后导出默认和 VSM 两套 `--system-graphs`，对照 GPU 资源边、裁剪、实际队列与时间线。按[对照报告](docs/dual-ecs-benchmark.md)复测，分别报告 CPU 和端到端结果。
- 改动流送或表示规则时，分别检查共享实体身份、四个域、普通网格和 CLOD、聚合冷载回退、回程释放。照[复现步骤](docs/afterlight.md)记录 `--stream-report`。用 `--trace` 和 `--resource-report` 排错，性能轮次单独跑。

## 改变渲染行为时

1. 将设备与着色器共同使用的布局放在 [layout.rs](crates/engine-render-core/src/layout.rs)。[构建脚本](crates/engine-render-core/build.rs) 生成 `OUT_DIR/engine_layout.slang`，并将该目录传给 Slang。新增入口点还需登记编译目标。
2. 保持 Rust 和 Slang 的结构大小、对齐、数组长度、索引单位和间接参数偏移一致。新增 GPU 系统时在 `GpuSystemGraph` 中登记图像子资源、缓冲、加速结构和访问类型。
3. 构建 Release 后对比基线与改动。固定设备、分辨率、场景、人数、缓存状态和帧数。将带计时的样本与关闭计时的吞吐分别记录。见 [测量方法](docs/rendering.md)。

安装 Khronos 验证层后，可以在一个临时 PowerShell 会话中启用同步验证。若加载器找不到验证层，设置 `VK_LAYER_PATH` 指向本机的层清单目录。

```powershell
$env:VK_INSTANCE_LAYERS = 'VK_LAYER_KHRONOS_validation'
$env:VK_LAYER_VALIDATE_SYNC = '1'
cargo test --locked -p engine-rhi-vulkan -- --nocapture
cargo test --release --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
New-Item -ItemType Directory -Force -Path target/measurements
& $studio --scene afterlight --npcs 0 --width 16 --height 16 --benchmark 9 --gpu-profile target/measurements/tiny.csv
& $studio --scene afterlight --npcs 0 --width 641 --height 359 --benchmark 9 --gpu-profile target/measurements/odd.csv
& $studio --scene afterlight --width 640 --height 360 --npcs 0 --benchmark 60 --shadows vsm --shadow-job-limit 1024
```

小尺寸应只出现实际存在的 Bloom 层级。最后一条刻意压低阴影任务预算，用于验证重试、丢弃计数和队列边界。随后移除限制，分别验证 Afterlight 的默认阴影与 VSM 路径。检查输出中的 VUID、设备错误、提交失败及溢出帧。退出临时会话即可结束该组环境设置。

## 变更交付

- 修复问题时，保留能触发原始故障的测试，并加入尺寸、顺序、容量或输入变化的对照。场景专用资源和逻辑留在各自目录。
- 变更公共接口、缓存格式或默认预算时，同步修改相应文档。涉及第三方资产时，更新 [资源来源](assets/README.md) 并保留随附许可。
- 生成的时间表、热图和视频放在 `target/` 下。缓存目录、机器本地路径和临时捕获文件不随代码提交。
