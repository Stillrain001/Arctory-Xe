# Frame Timeline Audit

审计仓库：D:\vixtory-repos\trustno1-coder__VIctory-NVIDIA-intel2。仅离线源码/诊断能力审计；未运行游戏、构建、测试，未修改生产逻辑。

## 结论

现有 VICTORY_TIMELINE 已有统一进程内 QPC、预分配事件缓冲、跨线程 span、Wait/Wake/部分 Kernel 事件、ExecuteCommandLists/GPU 时间戳、Present/Frame-end 事件，以及 Chrome trace/文本摘要，应优先复用。

核心断点：Event 没有 Frame ID；PSO Key 不入时间轴；Fence Wait 缺稳定 Queue/Fence ID 与 target；Execute 缺 Batch ID、List ID+Generation；资源请求缺稳定 Resource ID；Present 独立 trace 使用 Instant 微秒且无 QPC 校准锚点；ETW/内存事件没有统一轴关联。

给定三条 10,219.6/10,293.5/10,410.0ms 长帧及 97% 未归属数据作为用户提供背景。本仓库搜索未找到 RUN87-23、RUN87-25 原始 trace/日志，不能复算帧号、窗口或把提交线程等待与长帧关联。不得跨运行拼因果链。

## 1. 现有诊断覆盖矩阵

状态：完整＝事件本身具备时间边界/字段；部分＝有相关记录但缺关联字段；未接入＝源码存在能力但未写入统一时间轴；无能力＝当前无观测。

| 项目 | 源码证据 | 状态 | 缺失 |
|---|---|---|---|
| Frame Begin/End | timeline/record.rs Kind::Frame、presented() 记录 Present 返回侧瞬时帧结束；timeline/report.rs 输出 frame end | 部分 | 无 Begin；a/b=0，无 Frame ID |
| QPC | record.rs QueryPerformanceCounter/Frequency、Event.t0/t1；GPU timestamp校准 | 完整（进程内） | 无 ETW/独立trace持久化时钟锚点 |
| Thread ID | record.rs put_of() 写 GetCurrentThreadId 和 CPU 编号 | 完整 | 线程角色名称非稳定字段 |
| Present Begin/End | host.rs present span、Present-aside worker span、record.rs presented() | 部分 | 无 Frame关联；Present Job.frame未写入timeline；调用边界与逻辑帧结束不同 |
| PSO 请求/缓存命中 | pipeline/make.rs Pending.key、made OnceLock、ready()/made_or_start()/now() | 未接入 | Key和cache状态不进入timeline，不能统计cache hit |
| PSO 创建/结果 | make.rs worker/building/HostPipeline创建；pipeline.rs Shader::translated() | 部分 | 无配对create时间、PSO Key、HRESULT/结果 |
| PSO 请求线程等待 | make.rs span “wait for demanded pipeline”、maker/waiters；hooks可捕获部分系统wait | 部分 | wait无Key/Frame；对象地址不等于PSO；自旋未必捕获 |
| Shader Translation | pipeline.rs Shader::translated() OnceLock/cache；有 tracing 统计 | 部分 | 无统一QPC区间和shader hash/frame/request关联 |
| Compile Memory Gate | compilemem.rs begin()、Condvar wait_timeout(200ms)、waited/waited_ms累计 | 部分 | 没有单次TID/QPC/Key/Frame，200ms轮询限制精度 |
| CPU Fence Wait | record.rs card_wait(fence)；hooks.rs Wait wrappers；host.rs fence/event等待 | 部分 | Wait保存对象地址及可选card注记，不保证Queue/Fence ID/target/Frame |
| Fence 值/Queue | record.rs Told/Poll/Sent含地址、值、完成值；Compute位 | 部分 | 指针可复用；缺稳定queue/fence ID、target语义、batch/frame |
| Execute/List | record.rs sent()含Execute区间、完成值、GPU timestamp槽、compute位；host.rs提交调用 | 部分 | 无Batch ID、List ID+Generation、Frame；queue身份不完整 |
| GPU Queue/完成 | Kind::Sent和GPU timestamps；report.rs导出GPU时长 | 部分 | 无稳定queue/batch join；不能仅凭GPU时间戳解释CPU提交空档 |
| 资源读取/提交/完成 | files.rs title_io::read()约2秒聚合ReadFile次数/字节/耗时；dstorage.rs有“streaming: a request” span/请求trace | 部分 | 无逐请求timeline、Resource ID/分配代次/Frame；聚合非物理磁盘时延 |
| Readback | host.rs Present capture/read_back路径及独立capture产物 | 未接入统一帧轴 | 无成对事件、Fence完成和Frame/Batch关联 |
| Wait/Wake/Kernel | timeline/hooks.rs包装Wait/Sleep/锁等；record.rs存t0/t1、object/bytes、TID，长事件可取栈 | 部分至完整 | 未包装API、自旋、语义未知的object仍不可解释 |
| 窗口/缓冲 | record.rs EVENTS=1<<20预分配；VICTORY_TIMELINE_AT/FRAMES/STALL；report.rs输出trace/摘要 | 部分 | 固定窗口/stall触发，不是长帧前后环形窗口；满后不追加；小于5us span过滤 |
| 内存/ETW | 指定源码无Hard Fault、Commit、pagefile字节/延迟统一事件 | 无能力 | 没有ETW QPC/PID锚点和程序事件关联 |

位置补充：record.rs 的Span忽略小于5us；Wait至少2us才记，超过50us取栈；hooks.rs负责系统等待/唤醒和部分kernel包装，timeline关闭时直通。pipeline/make.rs有Pending.key、maker、waiters、building、retry_at，后台worker建PSO，请求线程可等预算，超预算draw/dispatch可丢弃。compilemem.rs是全局门控，200ms Condvar超时轮询并累计等待。host.rs中Present-aside Job已有frame字段；VICTORY_PRESENT_TRACE八列以独立Instant微秒计时、128行批量写。files.rs ReadFile为低频聚合且需调用数阈值。dstorage.rs为请求span/worker信息，不含Frame/稳定Resource键。

## 2. 事件关联图与断点

当前链：`Thread ID + QPC → Wait(object地址, optional card note) → Sent(Execute时间、完成值、GPU timestamp槽) → GPU timestamp → Present span/Frame-end(无ID)`

PSO分支：线程 → PSO wait span/system wait → 缺PSO Key、request ID、Frame ID。
I/O分支：线程 → DirectStorage span 或 ReadFile 2秒聚合 → 缺Resource/request ID、逐请求实际I/O及Frame。
Fence对象地址非稳定ID，Queue/target缺失；Execute缺Batch/List Generation，不能join资源状态和DRED。
Present-aside有frame字段但span没携带；不可按“最近Present”猜异步任务归属。
timeline内部QPC跨线程可比；Present trace/ETW没有共同校准锚点。
RUN87原始trace未在当前仓库找到，所以不能重建10秒窗口。

## 3. 最小新增事件方案

扩展版本化事件：QPC t0/t1、PID/TID、kind、Frame ID（未知则明确空）、关联ID、结果/标志；文件头尾记录版本、QPC频率、事件数、溢出数。Frame ID必须沿调用上下文/参数/Present Job显式传递，禁止线程最近帧推断。

| 事件 | 写入位置/字段 | 作用 |
|---|---|---|
| FrameBegin/End | title Present入口、host Present调用/返回、Present-aside handoff/return；frame_id、present_id、TID、QPC、HRESULT | 区分逻辑帧和DXGI present/异步工作 |
| PsoRequest/Cache/CreateBegin-End | make.rs请求/命中/worker取得创建权及完成点；pipeline.rs translation边界；pso_key hash、request_id、shader_hash、cache层、maker/request TID、结果/HRESULT/duration | 分开请求、命中、实际创建、失败；创建可被多帧请求 |
| PsoWaitBegin-End | make.rs等待/超时/唤醒；Frame、Key、TID、reason、预算、时长、结果 | 定量每帧PSO等待，不将拒绝数视为成本 |
| CompileGateWait | compilemem.rs Condvar前后；TID、request/Key、可空Frame、QPC、running/expected/verdict | 将门控等待与编译区分 |
| FenceWaitBegin-End | CPU Wait封装；Frame、queue_id、stable fence_id、target/completed、TID、reason、timeout/result、QPC | CPU Wait与queue-side Wait分开 |
| ExecuteBegin/End、GpuComplete | host提交点；batch_id、queue_id、list_id+generation、Frame、fence_id+target、list_count、timestamp槽/QPC | 关联提交到GPU完成，避免地址复用 |
| ResourceReadBegin/End/Ready | files.rs实际ReadFile、dstorage worker、GPU上传点；request/resource ID+generation、offset/bytes、source(buffered/mapped/direct)、TID、Frame、QPC、result、batch/fence | 区分缓存/API、DirectStorage、上传与磁盘事件 |
| ReadbackBegin/End | host.rs read_back和对应Fence完成点；Frame、resource、batch/list generation、bytes/QPC | 独立归属回读 |
| ClockAnchor | timeline/ETW启动；QPC tick/frequency、ETW session/PID、Instant↔QPC配对 | 跨trace对齐 |

复用现有原子事件槽，不在热路径刷盘。长帧阈值触发后保存固定容量环形缓冲前窗，延后约2秒后窗，再交低优先级线程落盘。不得增加全局锁、GPU Wait、同步刷盘或改变执行顺序；普通函数不打点；满缓冲只计drop。Frame ID未知就显式unknown。共享PSO创建保留request ID和create ID，不强归属单一帧。

## 4. WPR/ETW和虚拟内存

首轮短窗口、QPC时钟、保留WPR profile/session元数据：
- 目标PID/TID进程线程生命周期、CPU Sampled Profile；必要时有限Context Switch/ReadyThread，识别关键线程Running/Ready/Waiting。
- Hard Fault含PID/TID/地址/文件来源；目标PID Disk I/O起止、路径/设备、字节、延迟。
- 低频Process Private Bytes、Working Set、Commit及系统Commit Charge/Limit。
- GPU local/non-local budget/usage分列，Dedicated和Shared不混报。

第二阶段才加pagefile专项I/O、密集调度栈、资源映射/VA生命周期和GPUView/DxgKrnl队列事件。

判读：Soft fault无磁盘取页；Hard Fault代表需从存储取页，来源可能映射文件或pagefile，需看来源。映射文件读取不等于pagefile交换；ReadFile耗时可能由缓存满足。Private Bytes、Working Set、系统Commit、GPU Shared Memory不是同一指标。CPU Wait不证明GPU Queue空闲，反之亦然。

## 5. 实施顺序与开销

1. P0 Frame ID + ClockAnchor +版本/drop计数：先提高帧事件归属率。
2. P1 PSO request/cache/create/wait + CompileGate事件：测实际创建数、命中率、失败率、wait P50/P95/P99。
3. P1 Fence/Execute/Queue/List generation：测CPU Wait、提交空隙、GPU完成间隔。
4. P1 文件/DirectStorage request与上传ready：测慢请求P95/P99及同帧读取比例。
5. P2 WPR短窗口；仅当需要区分Hard Fault、物理I/O、CPU Ready时扩大事件。
6. 长帧前后缓冲+异步落盘。首轮关闭record.rs title_thread()采样路径；当前采样循环约250us，避免探针挂起被采样线程。
7. QPC/原子写仅限事件边界，不加锁/分配/flush；对比诊断开关下正常帧CPU P50/P95和drop数，给探针开销设预算。

性能线看Frame CPU/GPU、PSO/IO/Fence wait、Present间隔、CPU提交空洞。Device Hung线独立看Queue/Fence/Batch/List generation、Barrier/resource state、DRED、ID 538/527。可共享基础ID，但长帧、PSO wait、ID 538均不能单独认定Hung根因。

## 6. Sol 第一阶段任务书

**文件**
- timeline/record.rs：事件字段/Kind、QPC/ETW锚点、Frame begin/end、drop统计。
- timeline.rs：feature-gated轻量API。
- host.rs：Frame沿Present-aside Job/提交上下文传递；Fence、Batch、List generation。
- pipeline/make.rs：Pending.key hash、request/cache/create/wait事件，显式传Frame/request ID。
- pipeline.rs：Shader translation begin/end + shader hash。
- compilemem.rs：gate wait begin/end，由调用者传Key，不猜Frame。
- victory-hle/modules/files.rs：真实ReadFile begin/end、handle generation；正常请求低频聚合，慢调用详细记录。
- victory-hle/modules/dstorage.rs：request/resource ID贯穿worker；排队、读取、完成、staging等待。
- timeline/report.rs：兼容旧trace，输出帧/PSO/Resource/Queue关联及未知归属。

**验收**
1. 新旧trace均可读；并发、句柄/List地址复用不串ID；PSO多帧共享可分request/create。
2. 诊断关闭不分配、不改变调度；开启写事件不全局加锁、不刷盘。
3. 合成10秒帧能拆并发区间，不把多线程耗时简单相加冒充帧时间。
4. Present异步、stall、drop、创建失败、未知Frame可解释。
5. 后续采集有正常与长帧，输出归属覆盖率、PSO分布、wait来源、资源慢请求、CPU提交到GPU完成和ETW对齐误差。
6. 对照诊断开/关CPU P50/P95和drop数，达到预设扰动预算后才用于性能结论。

## 7. 事实等级

**已证实（源码）**：QPC/固定槽、多线程wait/wake/span、部分Kernel、Execute/GPU timestamp、Present/frame-end、PSO key/worker状态、CompileGate累计等待、ReadFile低频聚合、DirectStorage request span。

**有证据支持、需同帧验证**：PSO等待、内存门控、资源读取、Fence/Present等待均可能耗时；现有trace能部分重建但关联缺口会留下未归属时间。

**未知**：97%具体去向；是否Hard Fault/pagefile I/O；RUN87-25是否落在相同长帧；延迟是否提高Device Hung概率。ID 527为0仍Hung、2,416条ID 538后Hung和三条长帧数据为用户提供背景，非本仓库可复核原始记录。需同一进程QPC trace、ETW、DRED及关联ID验证。
