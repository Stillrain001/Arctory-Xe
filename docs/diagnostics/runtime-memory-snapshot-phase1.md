# Arctory-Xe 运行时资源内存快照第一阶段

## 范围与判断

第一阶段建立了可离线验证的、按 backing 去重的字节账。可确认的私有镜像提交容量与独立纹理的 D3D12 布局需求分列。置入共享堆的资源、直通及 tile/alias 容量、原生最终 COM Release、opaque hold 和 GPU 真实访问仍有 Unknown。本阶段未运行生产采集、GTA VI 或 GPU 测试。 [生命周期审计](resource-lifecycle-memory-audit.md) · [字节核算](resource-memory-accounting.md) · [整体方案](runtime-memory-snapshot-design.md)

## 实际入口与挂载点

| 路径 | 生命周期和本轮观测 | 尚无可靠证据 |
| --- | --- | --- |
| **Host Texture** | `hosted_with → try_host_texture` 按实际分支创建 committed、普通池片段、reserved 或 aliased 资源。分支携带独立 committed 标志，后三种只记录 wrapper 与未解析 side。`HostTexture::new*` 使用既有 serial，普通和 twin 的 committed 容量复用既有 `host_bytes`。`detach_host` 在现有替换、淘汰和 Guest 对象 Drop 的取出位置记录 owner 解除和逻辑退役。`HostTexture::drop` 结束逻辑关系，并将原生终点标为未观测。 [选择](../../crates/victory-gpu/src/resource.rs#L2271) · [原生创建](../../crates/victory-gpu/src/resource.rs#L5179) · [接线与 Drop](../../crates/victory-gpu/src/resource.rs#L5022) · [Guest Drop](../../crates/victory-gpu/src/resource.rs#L5548) | D3D12 layout bytes 不是 residency。池的 Heap ID/offset、tile/alias 物理页、Guest 代次与 Host serial 的跨对象映射、纹理逻辑 payload 和最终 COM Release 未接入。 |
| **Loose Mirror** | `loose` 命中现有窗时复用同一 `Shadow.id`。`made_window` 选直通、BAR 或普通 side。包装发布前记录 Shadow 逻辑长度，绑定可确认的独立 BAR ID 和私有 CPU side。sweep、扩张、旧窗淘汰、late promotion 及直通解绑记录已知 owner 退役。`Shadow::drop` 仅结束包装关系。late promotion 复用旧 CPU 资源的链在本阶段标未解析。 [窗查找](../../crates/victory-gpu/src/shadow.rs#L9593) · [建窗](../../crates/victory-gpu/src/shadow.rs#L9662) · [扩张](../../crates/victory-gpu/src/shadow.rs#L9774) · [late promotion](../../crates/victory-gpu/src/shadow.rs#L1096) · [sweep](../../crates/victory-gpu/src/shadow.rs#L5620) | `shared_buffer` 可来自预建资源、共享堆片段或 committed。地址和逻辑长度不能区分这些出口。BAR 独立身份已知，容量仍未取到；直接映射也不凭地址建立新的分配。独立范围、Exact 等其他来源不在本轮覆盖。 |
| **普通注册 Buffer Mirror** | `register/unregister → Buffers::{insert,remove}` 管理注册表，`lookup_buffer` 首次命中物化并填充 `Entry.shadow`，后续命中继续使用该 Shadow。注册替换、注销及直通解绑时事件解除 owner；其他保活者仍可持有包装。私有 CPU side 的 `CardCpu::drop` 在原有 `VirtualFree(MEM_RELEASE)` 返回成功后才记已释放，失败转 Unknown。 [注册](../../crates/victory-gpu/src/shadow.rs#L8717) · [首次物化](../../crates/victory-gpu/src/shadow.rs#L9036) · [逻辑与 side 关联](../../crates/victory-gpu/src/shadow.rs#L5889) · [释放](../../crates/victory-gpu/src/shadow.rs#L233) | 未物化的 Guest 条目没有 host backing，也不发镜像创建事件。未接入 Guest 独立分配账、共享/文件 backing 与 opaque/list/descriptor 保活。 |

## 事件与离线账本

- 每条记录有递增 `sequence`、QPC ticks、进程内线程序号和事件载荷。会话读取接口补 PID、进程创建 FILETIME、session ID 和 QPC 频率。事件时间是已有操作位置的**观测时间**。背靠背的多条事件可共享一个时间戳。 [事件类型](../../crates/victory-gpu/src/memory_snapshot.rs#L57) · [读取接口](../../crates/victory-gpu/src/memory_snapshot/runtime.rs#L17)
- `BackingCreated / CapacityConfirmed` 分开记录 `BackingId`、owner、引用覆盖和容量值及来源。`LogicalCreated` 保存 `ResourceId`、wrapper serial 和可得的逻辑长度。`Related / Unrelated` 保存 primary/CPU side 到 backing 的关系。没拿到 identity 的 side 发 `Unresolved`，不分配虚构的 backing ID。 [模型与重放](../../crates/victory-gpu/src/memory_snapshot.rs#L271)
- `HoldAdded / HoldRemoved` 记录逻辑资源与 holder，当前生产入口记录 owner。模型支持 recording ID/代次与 opaque edge。CPU-only 覆盖录制引用与部分可见持有的分类。`Retired`、`EndUnobserved`、`BackingReleased` 为不同证据。`PoolReady / CheckedOut` 和 `List-held` 的状态语义已在离线账中实现，第一阶段未连接对应真实生产路径。GPU 实际访问不在事件覆盖范围。 [状态推导](../../crates/victory-gpu/src/memory_snapshot.rs#L309)
- 例如两个逻辑包装的长度各为 333 B，都关联同一个 65,536 B backing，账本占用为 **65,536 B**。解除一个包装的一侧引用后，另一侧或另一包装仍保活，不减少 backing 容量。生产私有 side 使用已成功的 `MEM_COMMIT` 请求向上对齐 **Windows 主机页大小**。取不到原生对齐的 BAR 和共享 side 不填一个估计值充作实际容量。 [双包装测试](../../crates/victory-gpu/src/memory_snapshot/tests.rs) · [容量来源](../../crates/victory-gpu/src/memory_snapshot/runtime.rs#L196)

固定记录器只接纳从本会话开头开始的连续前缀。满或争用时整组丢弃并累计记录数，无覆盖或等待。重放按序列重排，完全相同的重复事件去重，检测冲突序列、缺口及短尾。错误生命周期或丢失污染整个前缀，之前的容量保留在 `unknown_known_capacity` 作为已观测的可疑覆盖，不能当成当前存活下界。`Journal::seal` 由停采样后的调用方显式使用，未闭合的 backing 归 Unknown，已确认释放保留 Released。 [记录器](../../crates/victory-gpu/src/memory_snapshot.rs#L169) · [封口](../../crates/victory-gpu/src/memory_snapshot.rs#L151) · [聚合](../../crates/victory-gpu/src/memory_snapshot.rs#L346)

## 内存开销与行为中立性

Windows x64 测试中每条记录占 64 B，16,384 条前缀的固定记录器为 **1,048,600 B**，包括约 24 B 控制数据。diagnostics 构建中的 `Option<Observation>` 为每个 HostTexture 或 Shadow 增加一项 48 B 的字段，私有镜像另带一项 16 B 的可选 ID，实际宿主对象的额外布局受对齐影响。字段与静态存储尺寸属于 `size_of` 证据，未测 OS commit/working set。离线导出的前缀复制和重放索引随记录数增长，不驻留在生产记录热路径。

采集机制仅在 Windows diagnostics 构建可用，运行时开关 `VICTORY_RESOURCE_MEMORY_EVENTS` 默认为关。本轮未启用。事件记录无 Arc/COM clone、Weak 升级、额外 GPU API、读取 Fence、Map/Readback 或文件 I/O。私有 side 在启用时首次需要页大小执行一次 CPU `GetSystemInfo`。固定前缀用于证明正确性，预期真实游戏启动就可能填满；并发 `journal()` 读取也可能造成 `try_lock` 记录丢失。它不提供全局原子切面，没有后台导出或启动时自动采集。诊断原子操作、QPC 和锁内额外标量发布可能影响时序，CPU 只验证账本语义。

## 修改文件

| 文件 | 改动 |
| --- | --- |
| [lib.rs](../../crates/victory-gpu/src/lib.rs#L175) | 注册独立模块。 |
| [resource.rs](../../crates/victory-gpu/src/resource.rs#L5022) | 传递明确的 committed 标志，记录纹理 wrapper 与脱钩边界。 |
| [shadow.rs](../../crates/victory-gpu/src/shadow.rs#L5889) | 绑定两个镜像类别，记注册/窗持有移除和私有 CPU 释放结果。 |
| [memory_snapshot.rs](../../crates/victory-gpu/src/memory_snapshot.rs) | 事件、固定记录器、去重和状态字节账。 |
| [runtime.rs](../../crates/victory-gpu/src/memory_snapshot/runtime.rs) | 默认关闭的标量挂载和内存前缀读取。 |
| [tests.rs](../../crates/victory-gpu/src/memory_snapshot/tests.rs) | CPU-only 重放、竞争、失效和容量检查。 |
| [本报告](runtime-memory-snapshot-phase1.md) | 证据、核算口径和验证结果。 |

## 验证结果与下一阶段

在 Windows x64 workspace 根目录运行以下命令，输出保留在仓库外的独立 target 目录。

~~~powershell
$env:CARGO_TARGET_DIR='D:\Temp\arctory-memory-snapshot-phase1-target'
cargo test --offline --locked -p victory-gpu --features diagnostics --lib memory_snapshot:: -- --nocapture
cargo check --offline --locked -p victory-gpu --lib
~~~

最终过滤测试 **14 passed，0 failed**。测试检查 backing 容量与逻辑大小分离、共享 backing 多包装/多 side 去重、多线程持有增删、退役仍被引用、池复用、原生未证实终点、封口不遗留 Active、提前释放错误、重复事件、容量满和锁竞争、短缺尾、主机页大小、固定记录器布局与部分引用覆盖。无 diagnostics 的库检查通过。既有的 shader、host 等警告未更改。 [CPU-only 测试](../../crates/victory-gpu/src/memory_snapshot/tests.rs)

工作区复核为 `main` / `669ce6c6d8b12b89553e3ac62491f0521f998d35`，暂存区为空。起点为 30 个已修改 tracked 文件和 44 个未跟踪文件。开工前后 SHA-256 对比显示，只有本轮三个既有接线文件发生变化，新增三份 Rust 文件及本报告。独立重放三个接线文件中的起始 Git hunks，与开工哈希完全一致，证实现有工作内容得到保留。没有暂存或提交。

**值得进入第二阶段。** 当前已去除可证明的 backing 重复计量，但未解析 side 仍构成可预期的漏计，原生 COM 释放尾部也未闭合。第二阶段应先挑一条带实际 backing token 的 typed list hold，连接其录制代次、提交 occurrence、已存在的 Fence 完成观察和解除引用事件。同时要给常用 shared/placed 分配补真实分配器身份，并将固定前缀演进到有界后台读取，才有条件测量真实 List-held、Retired 和容量覆盖。


