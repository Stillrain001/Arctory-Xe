# Arctory-Xe 诊断系统升级第二轮报告

2026-12-03 · Windows · Rust 1.98.1

## 基线

源码仓库为 `D:\vixtory-repos\trustno1-coder__VIctory-NVIDIA-intel2`。本轮开始时实际分支为 `main`，HEAD 为 `669ce6c6d8b12b89553e3ac62491f0521f998d35`。基线有 28 个已跟踪文件修改、22 个未跟踪文件，暂存区为空。上轮诊断代码、DIRECT Journal、checkpoint 和其他用户改动均已包含在基线。完整基线 diff、工作区状态和文件 SHA-256 已取样保存。对照哈希确认本轮涉及哪些既有文件。原审计和上轮状态文档可用于还原前史。 [Luna 审计](frame-timeline-audit.md) · [上轮状态](frame-timeline-upgrade-status.md)

游戏未启动。Git 暂存区为空，HEAD 不变。Resource Barrier、HostList、card_steps 修复保留原有实现，`host.rs` 的本轮生产改动限于 Timeline 的 GPU 时间戳引用与提交标注。

## 本轮文件

| 路径 | 本轮改动 |
|---|---|
| `apps/victory/src/run/checkpoint.rs` | 保存 QPC 与 FILETIME 夹取锚点 |
| `crates/victory-gpu/src/diagnostics/clock.rs` | 同进程共享 Session 时钟锚点 |
| `crates/victory-gpu/src/host.rs`、`host/stamps.rs` | 约束 GPU bracket 与 Signal 的关联。时间戳槽在进程内单次使用 |
| `crates/victory-gpu/src/queue.rs`、`queue/behind.rs` | Present token 的诊断读取、跨线程传递用例、共享队列测试隔离 |
| `crates/victory-gpu/src/timeline.rs`、`timeline/correlation.rs` | 诊断作用域的窗口隔离和成对事件的发布门槛 |
| `crates/victory-gpu/src/timeline/record.rs`、`timeline/report.rs` | 使用窗口检查发布，修正换算，分离低频采样与 stall 导出，输出损失计数和元数据，加入回归测试 |
| `docs/diagnostics/frame-timeline-etw.md`、`capture-frame-etw.ps1`、`frame-timeline.wprp.txt`、`frame-timeline-sprint-2.md` | 新增采集说明、脚本、profile 模板和本报告 |

## 模块与证据

| 模块 | 已实现 | 已测试或仅静态审查 |
|---|---|---|
| 时钟与 Session | Windows Timeline 和 DIRECT Journal 统一用 QPC。频率为 Hz，原始事件为 ticks，展示为 µs。Session 含 GUID、PID、进程创建 FILETIME、可执行文件与 UTC/QPC 锚点。Checkpoint 另存宿主二进制 BLAKE3 | Journal 旧编码、QPC 时间和 checkpoint 导出已有测试。本轮另测整数换算和 Chrome 字段。独立 `VICTORY_PRESENT_TRACE` CSV 仍使用自己的 Instant 微秒，无法按原始 QPC 合并 |
| Frame / Present | `FrameBegin` 对应 origin token 发放，`FrameEnd` 对应带有效基平面 token 的标题 Present 结束。`TitlePresentBegin/End` 关联标题调用，`PresentBegin/End` 用独立操作 ID 记录宿主 DXGI 调用和重试结果 | 合成队列覆盖 enqueue、unfold、跨线程执行、合并和 Unknown。测试验证 token 探针在不可读地址返回 Unknown。真实 Present-aside、多个 Present 对应同一 token 和跨录制边界的覆盖率仍需运行样本 |
| PSO / Shader | `PsoRequest`、`PsoKey`、内存结果、入队/取出、构建锁、等待、构建区间和库加载均有标记。`ShaderTranslationBegin/End` 只覆盖实际翻译调用，`DriverPsoCreateBegin/End` 记录驱动 API 与 HRESULT。Compile Gate 记录每次 Condvar 等待、理由、超时和最终准入/推迟 | PSO 调度、驱动失败与重试用例通过。事件语义为静态审查。库加载成功表示命中，加载失败只表示该次 load 未取得 PSO。等待预算与实际耗时分别读取。共享构建可由不同请求等待，只有明确 request/operation ID 才能配对 |
| DIRECT Journal | 主 DIRECT 队列记录 QueueId、ExecuteBatchId、CommandListId、RecordingGeneration、FenceId 与 target。Timeline 的 `DirectJournalEvent` 把已发布的 Journal Event ID 关联到采样时的上下文 | Journal 覆盖稳定 ID、录制代次、批次、回卷、冻结、显式依赖、完成观察及部分链缺失。真实 GPU bracket 校准与跨日志帧覆盖率待实测 |
| DStorage / Readback | DStorage 用 request ID 关联 enqueue、源范围与大小。按 lane/sequence 关联 submit、start 与 done。Readback 分为 copy 命令记录与 capture saver 等待 | DStorage 调度和错误路径离线回归通过。新增事件语义为静态审查。普通 ReadFile 保留原有低频聚合。未接入路径、映射文件与 pagefile 的物理 I/O 要依赖 ETW |
| 系统内存 / ETW | 独立线程采样 Private Bytes、Working Set、Commit、可用物理内存和 GPU 两类 DXGI 内存段。交付外部 WPR 脚本和两个有界 profile | CPU 和系统内存采样在 Windows 测试中读到有效字节值，GPU 查询路径仅静态审查。WPR profile 已解析，脚本语法和非管理员分支已验证。升级进程或硬件的 ETL 采集与对齐尚未运行 |

## 如何关联事件

**时间**。内部文件按非空 Session GUID 配对，再核对 PID、创建 FILETIME 和频率。运算顺序为先减原始 ticks，再按频率转换。导出中的绝对 QPC、FILETIME 和关联 ID 有十进制字符串字段，避免 JavaScript 把 64 位整数舍入。Chrome `pid` 使用真实进程 PID，`tid=0` 是 GPU 展示轨道。新时间段从本窗口起点开始记录，跨窗口的区间可能只有开端，分析器应保留不完整状态。

**帧**。`logical_frame_id` 来自显式 origin token，`present_id` 来自标题 Present 操作，`observer_frame_id` 是写入时读到的 origin 计数。队列、Present-aside、PSO worker、DStorage 与 capture saver 在入队或交接时复制来源。合并条目的各个字段只有一致时保留，缺乏明确来源时输出 `null`。进入新录制窗口时，旧的线程作用域失效。后续任务可重新安装其真实入队上下文。一帧需有可靠的同 token 起止边界，多个 Present 或不完整帧需分别检查。异步 DXGI 调用可能在逻辑帧结束后完成，直接相加各线程的耗时会把并发时间重复计入。

**PSO**。用 `request_id` 连接请求、来源上下文和单次等待，以成对点事件的 `a` 作为区间操作 ID。`PsoKey` 将同一键拆成两个 64 位数。将 worker 取出减去其受理入队时间可估计排队，以实际 translation、driver create、library load、build lock 和 gate 的配对区间查看开销。区间可以嵌套，计算关键路径时要取交集和因果关系。翻译缓存命中时无真实翻译区间。编译门控已有约 200 ms 条件变量轮询，等待结束的超时状态仍需配合最终准入或推迟事件看。

**DIRECT**。从 `ExecuteBegin`、成员及 `ExecuteReturn` 取 batch、queue 和录制代次。`GpuBracketSignal` 的 `b` 是 `SignalEnd` 事件 ID，通过 `related` 回到 `SignalBegin` 再查询其确认的批次。Fence ID 表示对象，target 是该对象上的 numeric value。Signal 成功代表 CPU API 接受。`CompletionQuery/Result` 代表查询及 CPU 观测。GPU 开始和结束只取有效 bracket 的校准时间戳。逐组计时时单个 Signal 不能覆盖同一对 bracket，本轮省略该关联。同时间段出现的事件只表示共现，缺少 receipt 或因环形覆盖失去前序时保持 Unknown。

**I/O**。`DStorageEnqueue` 表示收到入队请求，`DStorageSubmit` 表示调度器将请求送入可运行队列，含 scheduler 自动提交，`DStorageStart` 发生在 worker 执行处理前，`DStorageDone` 跟在执行结果后，早于 status/fence 发布。start–done 包含实现路径上的 CPU 工作、解压及内存复制。`ReadbackBegin/End` 测量 copy 命令的 CPU 记录阶段。`ReadbackWaitBegin/End` 只测 capture saver 等待已有提交完成计数的区间。缺乏稳定资源 ID、明确批次或 ETW 文件证据时保持 Unknown。

## 热路径静态审查

- Timeline 关闭时走分支快路径。启用后事件边界要读取 QPC、线程上下文和逻辑帧观察计数。发布使用全局原子活动计数及槽号预留，热点可能在多核心产生 cache line 争用。Win32 TID 按线程缓存在 TLS，每次事件采集处理器编号。普通点事件和上下文传播没有显式逐事件堆分配。捕获 Present token 使用一次 8 字节 `ReadProcessMemory`，仅在诊断采集期间执行，且不会调用 title memory materialization 路径。
- Timeline 为固定窗口，每窗预分配 1,048,576 个事件槽和 65,536 个最多 14 帧的栈槽。每槽单写者以 release 发布。离线导出线程关闭接收，等待已进入的写者发布后再读与重用。写满继续计数并导出 `events_lost` / `stacks_lost`。事件缓冲分配失败时跳过 Timeline 并记录日志。窗口过滤属于覆盖边界，和容量损失分开解释。
- Journal 的主 DIRECT 环形配置为 64 个 producer 通道、每通道 4096 事件。首次 producer TLS 注册用 registry `try_lock`，失败或通道满可观测为 loss；checkpoint 的分配、聚合、编码和写盘在冷路径。Journal Event ID 代表实例内身份，分配顺序不能作为跨线程因果证据。
- GPU bracket 槽在整个进程最多使用 1024 次。导出读已填入的映射值，旧 GPU 工作仍可能未完成，因此后续窗口不会清零并重用槽位。只新增诊断采集限制，未增加 GPU Wait 或 Flush。
- 系统资源采样线程在捕获窗口内约 1 Hz，空闲时挂起。DXGI 查询和 stall 导出使用不同线程。代码复用既有锁与队列，测试隔离的 Mutex 只在测试模式编译。本轮新增事件发布路径没有同步文件写入。独立旧 Present CSV 的批量同步写入仍存在。
- 尚未测量诊断开关对帧 P50/P95、事件线程争用、实际事件密度或丢失率的影响。上述为静态审查与离线正确性测试结果。

## 构建和测试

| 离线命令或用例 | 结果 |
|---|---|
| `cargo check --offline --locked -p victory --features diagnostics --all-targets` | 基线和交付版本均通过 |
| `cargo check --offline --locked -p victory --all-targets` | 默认配置通过 |
| `cargo test --offline --locked -p victory-gpu --features diagnostics --lib diagnostics::` | 基线 50 通过、3 忽略 |
| `cargo test --offline --locked -p victory-gpu --features diagnostics --lib -- timeline:: diagnostics:: queue:: frame:: pipeline::make:: removal_tests` | 交付版本 133 通过、3 忽略。包含新增并发、窗口、容量、内存采样和帧传播测试 |
| GPU 测试二进制按 `compare_submission` 过滤 | 3 个已有提交顺序用例通过 |
| `cargo test --offline --locked -p victory --features diagnostics --bin victory run::checkpoint::tests::` | 3 通过 |
| `cargo test --offline --locked -p victory-hle --features diagnostics --lib dstorage::tests::` | 36 通过、10 忽略 |
| `git diff --check` | 通过 |
| `cargo run --quiet --offline --locked -p xtask -- policy` | 一条基线违规。`crates/victory-shader/src/native.rs` 含 560 字符的连续编码串。本轮对此文件无改动 |

首次扩展并行回归有 131 项通过，`queue::tests::a_queued_wait_or_signal_keeps_its_fence` 的原断言收到错误引用计数。用例单跑通过，与 `a_present_keeps_another_queues_wait_for_one_frame` 并跑时复现。模拟 Present 的用例通过进程共享的等待队列推进其它用例的 Fence。相关测试现在用仅在测试模式编译的互斥量隔离，原断言保留。修复后完整定向回归通过，两个用例并跑 40 轮均通过。

基线和失败输出在本机临时记录目录 `C:\Users\Stillrain001\AppData\Local\Temp\arctory-timeline-cd6c4b3e490a4a15a416f2283bd87994`。其中 `final-gpu-tests.log`、`queue-pair-reproduction.log` 保留原始失败，`delivered-*.log` 保留交付版本结果。编译仍有既有 warning。

## WPR 与未知项

两个 WPR profiles 均为 256 × 256 KiB 的 Memory mode。基础版启用 Hard Faults、Disk/File I/O 和进程线程生命周期。调度版另启用 CSwitch/ReadyThread。手动命令、默认停止时长、ETL 位置、Session 对齐、Pagefile I/O 判读和可选 Dedicated/Shared 计数器见采集说明。当前终端为 Windows Medium integrity，已验证两个 profile 的解析、脚本语法和权限分支，实际内核采集与标记对齐待管理员环境验证。 [WPR / ETW 采集说明](frame-timeline-etw.md)

**性能诊断**。当前事件可以支持已归属帧的 CPU 时间分析，区分 PSO、翻译、编译门控、Present 与部分提交、I/O 的等待。实际游戏帧覆盖率、长帧主因、Hard Fault/Pagefile I/O 命中与探针开销仍未知。

**稳定性诊断**。可用同 Session 的 DIRECT Journal 复核主队列批次、命令列表代次、Fence API 结果和完成观察。真实 Device Hung 前的日志留存、其他队列关联及 DRED 验证仍缺本轮样本。Luna 审计中的 RUN87-23/25 原始 trace 未随工作区提供，历史长帧与 Device Hung 的因果关系仍未知。
