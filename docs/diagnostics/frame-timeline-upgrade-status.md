# Frame Timeline 诊断升级状态记录

日期：2026-12-03（Asia/Shanghai）

## 目的与范围

记录本轮 Arctory-Xe / VIctory 诊断升级在暂停时可确认的代码状态、已验证范围和剩余工作。Luna 的源码审计位于 [frame-timeline-audit.md](frame-timeline-audit.md)。本文不把诊断埋点描述成 FPS 或 Device Hung 根因修复。

## 审计和工作区基线

仓库实际路径为 `D:\vixtory-repos\trustno1-coder__VIctory-NVIDIA-intel2`。预期的 GTA6 安装目录只是数据目录，不是 Git 源码仓库。

开始本轮工作时，HEAD 为 `669ce6c6d8b12b89553e3ac62491f0521f998d35`，分支为 `main`。工作区已有用户修改和未跟踪文件。本轮开始前已经存在的修改包括 `apps/victory/Cargo.toml`、`apps/victory/src/run.rs`、`crates/victory-gpu/src/host.rs`、`host/card_steps.rs`、`host/place.rs`、`host/send.rs`、`host/spans.rs`、`host/stamps.rs`、`host/upcheck.rs`、`host/upq.rs`、`lib.rs`、`shadow.rs`、`streamline/probe/combined.rs` 和 `crates/victory-hle/src/lib.rs`。当时已存在的未跟踪文件包括 checkpoint 实现和测试、`crates/victory-gpu/src/diagnostics/` 下的 DIRECT Journal 实现及测试、`host/removal_tests.rs`，以及 Luna 审计本身。

其中 `card_steps.rs`、`host/send.rs`、`host/place.rs`、`host/upcheck.rs`、`host/upq.rs`、`shadow.rs` 和部分 `host.rs` 包含既有修改。不能把这些文件的整个 diff 归因于本轮诊断工作。本轮没有暂存、提交、清理或还原文件，也没有启动游戏。

## 本轮已写入的诊断改动

当前工作区新增或修改了以下诊断相关位置：

- 时钟和导出：`crates/victory-gpu/src/diagnostics/clock.rs`、`event.rs`、`direct.rs`、`direct_host.rs`、`mod.rs`、`timeline.rs`、`timeline/record.rs`、`timeline/report.rs`、`timeline/correlation.rs`、`host/stamps.rs`。
- 帧和 Present 上下文：`frame.rs`、`queue.rs`、`queue/behind.rs`、`host.rs`。
- PSO、Shader 和 Compile Gate：`pipeline/make.rs`、`pipeline/library.rs`、`pipeline/refused.rs`、`shader_cache.rs`、`compilemem.rs`。
- I/O 和 Readback：`crates/victory-hle/src/modules/dstorage.rs`、`screenshot.rs`、`capture.rs`。
- Session 元数据：`apps/victory/src/run/checkpoint.rs` 和 `checkpoint_tests.rs` 已在开始时存在；本轮修改了 checkpoint 元数据和 Journal 时间字段。

完整工作区状态应以当前 `git status --porcelain=v1 --untracked-files=all` 为准。以上代码改动与开始前的用户修改有交叠，尤其是 `host.rs`、`host/stamps.rs`、checkpoint、DIRECT Journal 和诊断模块。

## 统一时间和 Session

Timeline 原先就在 Windows 上使用 QPC。DIRECT Journal 时间在 Windows 改为 QPC ticks，增加 QPC frequency 和单位标记；非 Windows 测试仍使用进程内 `Instant` 纳秒。事件解码保留旧的 `ProcessInstant/nanoseconds` 类型，避免把旧 Journal 事件误读成 QPC。

Checkpoint 元数据现在记录 Session GUID、PID、进程启动 FILETIME、可执行文件路径、QPC frequency 和 clock source。Journal 事件自身保存 clock source 与单位，线程行保存 OS TID。Chrome trace 尾部附加 Session、PID、进程启动信息、可执行文件、QPC frequency、QPC 原点和微秒展示单位。Present trace 的既有八列独立 `Instant` 微秒格式尚未转换；它仍不能直接与 QPC Timeline 排序。可执行文件 BLAKE3 当前只在已有 checkpoint 元数据中记录，Timeline Session 元数据未加入该 hash。GUID 生成失败时使用 unknown。

这些改动尚未验证所有 checkpoint 消费者都一定携带元数据，也未验证第三方旧 trace 阅读器对新增 Chrome trace 尾字段的兼容性。

## Frame 和 Present 关联

新关联上下文包含 `logical_frame_id`、`present_id` 和 `request_id`。Timeline 报告也输出 `observer_frame_id` 及 QPC 起止值。关联上下文按显式作用域保存，异步 Present-aside Job、渲染队列条目和 PSO worker 任务尝试携带创建时捕获的上下文。来源不一致的合并任务会把不一致 ID 清空，表示 Unknown。

逻辑帧 token 来源于标题传入的 token；present 平面和 Execute token 有显式来源时可记帧 ID。现有 `FRAMES`、Present 次数或最近活动时间没有被直接用作统一 ID。存在 FrameBegin、FrameEnd、标题 Present 和 DXGI Present 的事件标记。DXGI Present 记录的是 API 调用边界，不等于整个逻辑帧的完整 CPU 或 GPU 时间。

Frame 上下文异步传播尚未完成端到端并发验证。TITLE Present 帧 token 的布局来源、无 token Present 的 Unknown 比例、Present-aside 重试和 stalled frame 的边界仍需用合成离线用例验证。Timeline 原有的 Frame-end 计数继续表示 Present 返回附近的观察点，不能单独代表准确的全帧耗时。

## PSO、Shader 和 Compile Gate

现有改动加入 PSO request、pipeline key、内存缓存命中/未完成状态、worker enqueue/dequeue、pipeline build、请求线程等待、pipeline library load、驱动 PSO create、Shader Translation、Compile Gate wait/allowed/deferred 标记。

可观测范围仍有限。当前没有完整的独立 Cache Hit/Miss 层级分类；pipeline key 分成两个 64 位参数写成点事件，结果和编译层级需在报告端解码。driver create event 的结果字段记录 HRESULT 或成功值，编译等待统计仍受现有 Condvar 200 ms 轮询影响。Shader translation ID 采用 hash 派生信息，尚未验证其在各 cache 分支和失败分支的覆盖。一次 PSO create 可能由多个请求共享，事件关联仍需测试，不能仅凭附近时间强行归属单帧。

## DIRECT Journal、Fence、Execute 和 GPU timestamp

原有 DIRECT Journal 已包含稳定的 Queue、Fence、Command List、Recording Generation 和 Execute Batch 身份，也有 Execute Begin/Return、Signal Begin/End、CPU Wait、Queue Wait、Completion Query 等事件。Fence numeric target 作为 payload 值使用，不当作 Fence ID。已有语义会区分 Signal API 接受、CPU 查询观察以及可用的 GPU timestamp 证据。

本轮加入 Timeline 点事件用于引用 Journal Event ID，并把 GPU timestamp 槽位和 Signal receipt ID 写在一起。Timeline GPU timestamp 仍是 bracket 列表在 GPU 时间戳，使用既有 GPU/CPU calibration 映射到 QPC。它表示该 bracket 的执行区间，不等同于所有 Queue 上的 GPU 完成时间。缺少完整匹配时必须报告未知。Journal 的每线程 publication 顺序不代表跨线程因果顺序。

新加的 Timeline 到 Journal Event ID 桥接尚未验证能覆盖所有 DIRECT 入口和失败路径。Queue ID、Execute Batch 和 List generation 的证据可在 Journal 内分析，Timeline Frame ID 与这些对象的精确连接仍待验证。

## I/O 和 Readback

DStorage enqueue、submit、worker start、完成、源 offset 和大小已有标记尝试，异步 worker 从 enqueue 时捕获上下文。普通 ReadFile 仍只有既有低频聚合，不提供逐请求磁盘时延或映射页故障证据。

Readback Begin/End 标记记录 copy 记录阶段；部分 capture saver 路径额外记录对提交计数的异步等待。这个提交计数等待不等同于 Fence 完成证明，也没有证明所有 capture/readback 路径都被覆盖。资源稳定 ID、allocation generation、每个上传 batch 与 Ready 事件的关联尚未完成。DStorage 的统计也不能单独证明物理磁盘 I/O。

## ETW / WPR 和资源观测

本轮没有实现或启动 WPR/ETW 会话。审计提出的第一阶段采集应窄范围、短窗口和 circular，至少收集目标进程的 Hard Fault、Disk I/O、进程线程生命周期；仅在需要时增加 Context Switch/ReadyThread。分析 Hard Fault 时要同时查文件来源，区分映射文件和 pagefile。低频采样 Private Bytes、Working Set、系统 Commit、可用物理内存和 GPU Local/Non-local budget/usage。

代码中加入了 Timeline stall watcher 每秒一次的进程、系统和 GPU memory point 采样尝试。它依赖 Timeline stall watcher 启动，并非独立、持续的系统资源监控。Hard Fault、pagefile I/O 和进程 Disk I/O 仍没有内部 ETW 采集实现；低频采样及 watcher 生命周期尚未通过新编译验证。

WPR 的具体 profile、provider 配置、目标 PID 过滤、文件保留和 QPC 对齐命令尚未交付，因此本项仍未完成。内部 Timeline QPC 可作为后续 ETW 对齐的基准，但实际 ETW clock synchronization 和误差尚未测量。

## 验证、开销和线程安全

暂停前记录的验证结果如下：

- `cargo test --offline --locked -p victory-gpu --features diagnostics --lib diagnostics::`：在时钟与 Session 首批改动后，50 passed、0 failed、3 ignored。
- `cargo check --offline --locked -p victory --features diagnostics --all-targets`：PSO、Frame/Present 初步关联、DIRECT、DStorage、Readback 改动后通过。
- 以上命令均在最后一批 Timeline writer admission、内存 watcher、后台队列上下文传播等改动之前运行。对当前完整工作区没有最终编译或测试结论。
- 游戏未启动。没有运行任何现场性能采集，也没有重新计算用户背景中的长帧。

事件缓冲仍使用预分配槽和原子预留。新事件边界没有同步刷盘。新增上下文作用域以线程局部数据传递，队列条目只携带轻量 ID；但事件发布增加了额外原子操作，事件量和扰动尚未测量。新 Timeline 结束时等待活动 writer 退出的并发路径尚未验证。PSO 相关埋点使用现有请求/队列/构建位置，没有加入额外 GPU Wait、Flush 或渲染状态转换；当前也没有针对渲染语义不变的系统级验证结论。

## 分阶段状态

| Phase | 状态 | 当前证据 |
|---|---|---|
| 1. 统一时钟与 Session | 部分完成 | Timeline、DIRECT Journal 和 checkpoint 已采用或标注 QPC；Present trace 保持 Instant；完整工作区未经最后编译 |
| 2. Frame / Present | 部分完成 | 显式上下文和异步携带已写入；完整边界、并发传播和覆盖率待验证 |
| 3. PSO / Shader / Compile Gate | 部分完成 | 有事件埋点尝试；缓存分类、关联完整性和失败分支待验证 |
| 4. Fence / Execute / Queue | 部分完成 | Journal 内稳定身份和关系已存在；Timeline bridge 和跨系统 Frame join 待验证 |
| 5. I/O / Readback | 部分完成 | 有 DStorage 与部分 Readback 标记；普通 ReadFile、物理 I/O 证据和完整资源关联未完成 |
| 6. ETW / WPR | 未完成 | 有采集设计和低频内存采样尝试；无 profile、ETW session 或 Hard Fault/Disk I/O 事件 |

## 后续恢复工作的顺序

1. 首先审阅当前诊断改动与启动时已有的 dirty diff，特别是涉及资源和提交路径的文件，确认没有覆盖用户已有改动。
2. 编译当前完整诊断配置，修正编译问题；随后运行离线诊断测试和必要的事件关联测试。
3. 验证 Timeline JSON 有效、时钟/session 元数据完整、旧 Journal 事件仍能解码。
4. 用合成事件验证未知帧、重复 Present、Present-aside 传播、PSO 多帧共享、失败/超时和 writer stop race。
5. 补齐稳定 Fence/Queue/Batch/Recording 与 Timeline frame/request 的桥接证据，并明确 GPU timestamp 观察边界。
6. 补充 WPR/WPRP 方案和可执行命令，验证 QPC 对齐和 Hard Fault 来源识别。
7. 最后测诊断开关对正常帧 CPU P50/P95 和事件丢失率的影响。只有取得实际同进程 Timeline、DIRECT Journal、WPR 和 DRED 证据后，才分析 FPS 或 Device Hung 根因。
