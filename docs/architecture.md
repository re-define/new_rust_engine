# 引擎架构与一帧的生命周期

[项目首页](../README.md) · [模块手册](modules.md) · [扩展边界](module-boundaries.md) · [执行图](system-graphs.md) · [运行与排查](operations.md)

把镜头停在 Afterlight 夜市。送货员走到路线尽头，转身，背后的列车仍在移动。地砖上既有招牌的倒影，也有车灯扫过的亮带。屏幕上这些变化在同一时刻出现，产生它们的计算却可能来自不同帧。

读完整帧时只跟踪三件事。**谁拥有当前状态，下一位读者何时看见变化，这份数据何时可以重用。** 下面从打开街区开始，跟着送货员走到最终像素。

## 启动与退出

[Studio 入口](../apps/citadel-studio/src/main.rs#L19) 解析运行模式和场景，[注册表](../apps/citadel-studio/src/packages.rs#L24) 把清单中的构建器名对应到 Rust 函数。场景包可以使用现有构建器改变清单与资产。引入全新的 Rust 行为需要登记对应实现。

[场景加载](../crates/engine-runtime/src/scene.rs#L344) 先用清单里的流送策略创建运行时。[初始化](../crates/engine-runtime/src/runtime.rs#L455) 准备资源表、World、工作池、异步 IO、查询视图、物理线程和渲染线程。交互模式带原生窗口，离屏模式仍会创建设备。[场景构建](../scenes/afterlight/src/lib.rs#L286) 安装内容、行为和系统，再由运行时登记外部区块并校验执行计划。

退出时方向相反。停止产生新帧，取回仍在途的回复，等相关工作完成，再释放使用它们的资源。基准和抓图使用 [flush](../crates/engine-runtime/src/render_thread.rs#L269) 划出明确的完成边界。[报告导出](../apps/citadel-studio/src/main.rs#L124) 在相应运行模式返回后进行，此时才能检查报告是否完整、资源是否按预期退役。

## 一帧的读写顺序

[EngineRuntime::step_frame](../crates/engine-runtime/src/runtime.rs#L619) 是游戏线程的主入口。图中实线表示本次更新需要的数据，虚线表示以后某次更新才能使用的结果。桌面界面、基准和录像都可以进入这条路径。

```mermaid
flowchart TD
  I["输入、早期相机、统一时钟"] --> P["领取已完成的刚体结果"]
  P --> W["流送、组件提交和活动选择"]
  W --> E["场景系统与固定步"]
  E --> Q["同步环境查询"]
  Q --> M["Mover 推进角色并更新胶囊"]
  M --> A["动画、接触修正与骨骼碰撞"]
  A --> S["提交本轮物理输入"]
  S --> B["后台刚体求解"]
  B -.-> P
  A --> L["挂点、晚期变换与迁移"]
  L --> X["提取只读渲染快照"]
  S --> X
  X --> R["渲染线程准备 GPU Scene 与执行图"]
  R --> H["RHI 提交队列和呈现"]
  H -.-> R
```

### 先让上一轮完成的物理结果生效

[物理回收与写回](../crates/engine-runtime/src/runtime/physics.rs#L152) 领取已提交的求解结果。刚体的步末位置写入 World，显示插值单独保存。冲击按对象归并，动态碰撞形状同步到查询视图。若物体重生，运行时安排传送并使旧运动历史失效。读取尚未完成的物理输入，无法得到本轮接触冲量。

### 再决定街上哪些对象需要工作

[WorldStreaming](../crates/engine-runtime/src/runtime/frame.rs#L45) 同时考虑模拟中心、当前视点和预测视点。[分区与 ECS](modules/engine-world.md) 据此处理三类相关但独立的选择。

- 路灯和交互道具的区块是否需要发布。异步读盘完成后还要验证结果是否属于这一轮请求，并在允许提交时装配。
- 送货员是否需要移动、查询与模拟、行为或新姿态。各域有自己的进入退出条件。角色已经有可见外壳，不代表脚下碰撞准备好了。
- 远处建筑使用原始页还是聚合页，下一批网格何时预热。大量静态放置可以绕开逐实体动画和行为处理。

镜头升高时可以扩大渲染覆盖，桥下或街面的模拟范围仍由各自来源决定。物体所在的空间块与其同类组件所在的连续页是两套索引。移动到另一格时保持实体身份，遍历组件时仍可成批处理。实现细节见 [World ECS](world-ecs.md) 与 [流送专题](streaming.md)。

### 让送货员转身并踩在地上

[World 系统图](../crates/engine-runtime/src/runtime/graph.rs#L165) 在组件提交后选择工作集合，再运行预模拟和固定步场景系统。[SceneQuery](../crates/engine-runtime/src/runtime/physics.rs#L180) 同步本帧物理输入，包括已经准备好的碰撞体和运动学目标。此时可查询新地面，动态箱子的位置来自已交付的求解结果。

[派送行为](../scenes/afterlight/src/dispatch.rs#L34) 发现路线到头，交换目的地并短暂停留。[Mover](modules/engine-mover.md) 根据输入、速度和胶囊扫掠得到能走的距离，发布脚底、朝向、支撑和预测轨迹。角色集合移动完才批量更新胶囊，因而同一批角色的结果不会取决于哪个工作线程先完成。

[动画作业](../crates/engine-runtime/src/runtime/animation.rs#L160) 将移动事实、物理反馈和显示姿态交给 [UAF](modules/engine-uaf.md)。动作相位和通知可以继续推进，即使这次跳过了昂贵的骨骼采样。姿态插值、正向运动学和接触修正后，各外壳引用同一角色的蒙皮切片。骨骼碰撞目标还有一次查询增量同步。

### 提交刚体任务，封装这一帧

[PhysicsSimulation](../crates/engine-runtime/src/runtime/physics.rs#L262) 交出本轮求解输入。正常推进时，只要输入已经移交，游戏线程就能继续做骨骼挂点、晚期变换和跨区迁移。若求解较慢，等待可能出现在下一轮回收处。调试单步有意在提交后等待并刷新结果，便于检查刚算完的状态。

[ExtractSnapshot](../crates/engine-runtime/src/runtime/frame.rs#L96) 使用本次实际显示的相机、变换、骨骼和光源。相机跟随时，最终镜头可能已经和预取时的镜头不同。[提取缓存](../crates/engine-render-core/src/snapshot/extract.rs#L148) 根据变更重新投影受影响的数据，稳定部分复用只读批次。快照发布后，`EndFrame` 再改动 World 也不会改变已经交出的这一帧。

## 帧时间与模拟步

[EngineClock::advance](../crates/engine-core/src/time.rs#L168) 将接受的游戏时间折成完整固定步和剩余小数。当前固定步频率为 60 Hz。假设从整步边界开始，连续两个显示帧各用半个固定步。第一帧记录按键，却还没有步能让角色离地。第二帧凑齐一步，角色只起跳一次。若某帧要追赶多步，场景固定阶段会逐步执行，Mover 在自己的系统里遍历同一段步号，最后依然只交一份显示快照。

| 时间或标识 | 谁读它 | 为什么要区分 |
| --- | --- | --- |
| `frame_id` | 游戏、快照和渲染任务 | 一次主循环的身份，暂停或预热也能递增 |
| `steps.ids()` | 固定阶段、Mover 与物理求解 | 实际要推进的模拟区间，可能为空 |
| `steps.alpha` | 显示插值 | 表示从上一步到当前步的显示进度，单步检查时直接看最新状态 |
| `history_epoch` | 显示与时间重建 | 相机切换开始新历史，不需要倒回游戏时间 |
| `query_stamp` 与 `simulation_stamp` | 查询使用者和接触使用者 | 前者记录同步输入，后者标出消费的求解批次 |

交互模式限制单次接纳的游戏时间，避免长时间卡顿后无限追赶。暂停不积累之后要补的模拟时间，自由相机仍可使用视图时间。离线录制按输出帧率推进。关闭游戏时间也不能冻结异步 IO、投影抖动、渲染历史或 GPU 资源退役。详见 [统一时钟](engine-time.md) 与 [查询、动画和物理同步](animation-physics-sync.md)。

## 从渲染系统到硬件队列

1. **接住快照。** [渲染派发](../crates/engine-runtime/src/render_thread.rs#L213) 先收上一次回复再发送新快照。交互时可以返回最近的统计，像素回读要等对应帧。渲染线程等的是即将复用的帧槽，并从已退役槽读取几何或纹理需求。
2. **建立 GPU Scene。** [准备与录制](../crates/engine-render-core/src/systems.rs#L284) 处理资产修订、网格与表面池、实例槽、光源和蒙皮。等实例与材质就位后，再合并各功能对灯光网格、缓存和射线的需求。普通网格与层级几何能共享实例来源，进入不同可见性路径。
3. **还原像素。** [可见性](modules/render-geometry.md) 选出画面里是哪块外壳或地砖。[材质解析](modules/render-material.md) 找回表面与上一帧位置。[光照手册](lighting/README.md) 解释主光、局部光、间接光与反射怎样分别求值、降噪再合成。[后处理](modules/render-post.md) 将场景颜色变为最终显示图。
4. **编译依赖。** [GPU 图](../crates/engine-render-core/src/rdg/plan.rs) 从外部输出反推必要的工作，处理对子资源的访问。[批次计划](../crates/engine-render-core/src/rdg/batches.rs) 决定哪里能跨队列重叠。[命令生成](../crates/engine-render-core/src/rdg/lower.rs) 把资源状态和别名交接转成屏障与命令。
5. **提交与回收。** [Vulkan RHI](modules/engine-rhi-vulkan.md) 组织实际上传、图形和计算批次。完成值保护仍被使用的表、图像、描述符和命令缓冲。可呈现的结果交给窗口，离屏任务则按请求读回。迟到的 GPU 计时保留原始提交帧号。

### 显示端的可选重建

应用注入 [外部提供者](modules/render-ngx.md)，运行时协商可用模式和输入尺寸，图像引导与显示输出由渲染端按实际选择组织。目标窗口尺寸、几何着色尺寸与模拟步长互相独立。若比较两种重建模式，应同步检查内部视图尺寸、抖动和历史是否被重置。分辨率变化也能改变簇的投影误差和细节需求。

## 从一次异常倒查这一帧

假设送货员站定后外壳偶尔跳一下。可以沿交接位置停下来，找出首次出现异常的结果。

| 检查点 | 先比较什么 | 若这一层已稳定 |
| --- | --- | --- |
| 模拟 | 同一实体的步号、脚底位置与支撑对象 | 看 [显示插值](modules/engine-mover.md#交给动画和渲染的两份结果) 和跟随相机 |
| 动画 | 图状态、求值版本、足锁目标与实际关节位置 | 看部件是否读同一姿态源 |
| 快照 | 当前和上一份骨骼范围、实体代际、相机原点 | 看 [运动向量](modules/render-material.md#同一像素如何拿到两帧位置) 与历史验证 |
| 像素 | 可见性标识、表面深度、直接光和反射 | 若只是亮斑位移，转到 [固定机位对照](lighting/validation.md) |

验证时可以先导出 [同一帧系统图](modules/citadel-studio.md#用系统图确认谁生产谁等待)。`world.json` 展示数据在何处提交，`render.json` 连接渲染节点、GPU 工作和 RHI 批次。两张图给出依赖关系，具体哪一帧的等待拖慢了下一帧，还要结合 [Trace](infrastructure.md) 和 [记录来源](modules/engine-telemetry.md)。
