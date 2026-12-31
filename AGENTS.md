---
description: NewRustEngine 的工程判断、协作边界和交付要求
---

# NewRustEngine 工程约定

适用于整个仓库。按用户授权区分审查、实施、提交与推送。只审查时给出证据、影响和建议，保留源码与 Git 历史。

## 动手前

1. 记录 `git rev-parse HEAD`、`git status --short --branch`、`git diff --stat` 和 `git diff --cached --stat`。保留已有工作。并行时先划定互斥的文件范围，由主协调者统一处理共享接口、Cargo 验证与交付。
2. 从[模块索引](docs/README.md)、[架构](docs/architecture.md)与[接口契约](docs/contracts-and-interfaces.md)追到生产调用。包归属以 `cargo metadata --no-deps --format-version 1 --offline --locked` 为准。
3. 写清不变量、复现方法与验收条件。优化和画质修改先保留基线，临时资料放在独占的 `target/tmp/<任务>/`。

## 设计与迁移

- 沿创建、写入、发布、消费、失效、退役说明所有权。优先复用[已有注册入口](docs/contracts-and-interfaces.md)。独立生命周期、依赖隔离或稳定复用契约能说明收益时再拆包。引擎保持项目无关，玩法归[项目库](docs/game-projects.md)。
- 按职责拆分准备与提交、调度与执行、算法与设备录制。长函数优先审查职责，保持紧密热循环与单一 ABI 表的连续性。纯清理维持行为、默认值、画面和格式，和功能变更分开说明。
- 迁移同时覆盖定义、生成器、生产者、全部消费端与退役路径，核实交互、无头、烘焙、各场景和回退。磁盘协议明确版本、缓存键与旧数据迁移或拒绝。验证等价后删除被替换的实现，保留有实际用途的低频扩展。
- 外部输入、磁盘、设备、FFI 和跨线程边界在分配前核对容量、范围与溢出。错误保留上下文，仅明确可丢弃的遥测或关停通知允许忽略。降级可观察且当帧完整。异步发布核对代次与取消，同路径重载、迟到回执和槽位复用都只能归还一次预算。避免工作线程等待同池任务。
- [GPU 接口](docs/data-structures-and-abi.md)同步核对 Rust、Slang 生成器、绑定与参与管线的布局和语义，尤其单位、哨兵、历史有效期、重试容量。RDG 声明阶段、队列、读写和间接地址依赖。瞬态别名互斥，历史按视口隔离，按已完成时间线退役资源。

## 验证与交付

- 缺陷先复现。选择能覆盖真实不变量的最低成本夹具。CPU 行为用普通单测，GPU 用轻量合成场景，城区流送、大世界光照、人群或 HLOD 才载入完整场景。真机多阶段复用设备，先测冷启动，阶段间恢复配置、临时实体和历史。
- 保留关键边界与回归，删除窄测试要给出覆盖证据。禁止靠放宽门槛、关闭功能或跳过用例过关。按[自动化手册](docs/automation.md)用 PowerShell 7 本地验证，检查每步退出码，按风险追加实测。设备和基准串行，校验、时间戳、采集和吞吐分开。区分通过、失败和跳过，重叠套件不累加。
- 代码、契约、测试与[文档](docs/writing-guide.md)同批更新。规则变化同步改检查器与反例。按可独立构建和撤回的边界提交，逐个 `git add -- <具体路径>` 并复核 `git diff --cached --check`。排除缓存、原始采集、个人路径和密钥。
- 获授权推送时确认 `git config --show-origin --get core.hooksPath` 指向 `.githooks`，核对分支与远端。主线执行 `git push origin main`，保留[本地门禁](.githooks/pre-push)。分叉先查差异，禁止强推。用 `git ls-remote origin refs/heads/main` 对照 HEAD，确认后保留交付物，运行 `pwsh -NoProfile -File scripts/clean-cache.ps1 -Apply`，复查工作树、远端与已知限制。
