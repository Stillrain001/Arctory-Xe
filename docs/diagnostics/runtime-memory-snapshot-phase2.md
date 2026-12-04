# Arctory-Xe 运行时资源内存快照第二阶段

## 一条已接线的持有链

选择已有 `Step::Refresh` 的普通注册 Buffer Mirror，限定其 `Shadow` 已关联第一阶段可确认的 **私有 CPU backing**。追踪的是命令列表保活这个 backing 的证据。CPU 镜像供提交前刷新及上传准备，列表持有和 native 提交只能证明本链的可用期，GPU 实际采样或访问此 CPU backing 仍为 Unknown。 [第一阶段实现](runtime-memory-snapshot-phase1.md) · [生命周期审计](resource-lifecycle-memory-audit.md) · [所有者字节核算](resource-memory-accounting.md) · [backing 选择条件](../../crates/victory-gpu/src/shadow.rs#L5913)

| 阶段 | 已接线的证据 |
| --- | --- |
| 分配和关联 | 沿用 `lookup_buffer → Shadow::observe_memory` 及第一阶段 `LogicalResource → CpuMirror → BackingId`。只选到有私有 side ID 的注册镜像。 [Mirror](../../crates/victory-gpu/src/shadow.rs#L5889) |
| 录制持有 | `HostList::defer_refresh` 成功追加既有 `Step::Refresh(shadow.clone(), ...)` 后发 `HoldAdded`。观测 ID 在 native HostList 的生命周期内稳定，每次被追踪的录制分配一个新 generation。复用的 `HostList::epoch` 会在录制期间频繁变化，因此未将它当作 generation。 [录制入口](../../crates/victory-gpu/src/host.rs#L12981) · [录制键](../../crates/victory-gpu/src/host.rs#L11865) |
| Close | `HostList::close` 在已有的原生 Close 成功后发 `Closed`，保留记录持有。 [关闭边界](../../crates/victory-gpu/src/host.rs#L11859) |
| Submission | 仅支持一个 `runs` 成员、单组同步 DIRECT，且 `publish`、提前提交、双队列和逐列表计时路径都未使用。以已有成功的 `ID3D12CommandList` cast 取得标量身份，验证它就在实际传给 `execute_direct` 的 game 批次，并核对录制代次仍相同。成功 Signal 后记录 `this_submission → RecordingId → (主 DIRECT Fence, target)`。每个 submission 单独建立逻辑 flight 持有。 [同步入口](../../crates/victory-gpu/src/host.rs#L10110) · [覆盖门](../../crates/victory-gpu/src/host.rs#L10779) · [实际批次关联](../../crates/victory-gpu/src/host.rs#L11186) |
| Fence 与宿主完成 | 现有 `wait_host_fence` 使用既有 `GetCompletedValue` 并检查达到目标且设备未移除。成功返回后记录该 target 被达到的下界证据，只撤下对应 submission 的 flight 持有。宿主提交的 copy-back、readback 和收尾完成后另发 `SubmissionFinished`，其时间和录制 Close 各自独立。 [Fence 边界](../../crates/victory-gpu/src/host.rs#L11211) · [宿主收尾](../../crates/victory-gpu/src/host.rs#L11330) |
| 录制持有解除 | `Deferred::clear` 在既有 `copies.clear()` 前后记录 `ReleaseStarted / Released`。析构路径同样在 `Deferred::drop` 后，利用观测字段位于 `copies` 之后的 Rust 析构顺序记录解除。最后一个 Arc 可能在清理途中触发 `Shadow::drop`，重放允许它结束已进入清理的录制所持关系，同时检查没有其他已知持有者。列表仍可复提时，已经完成的 Fence 不解除录制持有。 [清理边界](../../crates/victory-gpu/src/host.rs#L5001) · [析构开始](../../crates/victory-gpu/src/host.rs#L5040) · [重放](../../crates/victory-gpu/src/memory_snapshot/recording.rs#L101) |
| 分配终点 | 私有 CPU backing 仍以第一阶段 `VirtualFree(MEM_RELEASE)` 成功为证据。Owner、其他 List 或其他持有者继续保活时不减少容量。原生 COM 释放、未覆盖的 opaque/descriptor 保活保持 Unknown。 [已有释放证据](../../crates/victory-gpu/src/shadow.rs#L233) |

关联只借用既有标量，无新增 Arc/COM 保活、Weak 升级、Fence 查询、GPU 操作、Map 或 Readback。仍使用默认关闭的 `VICTORY_RESOURCE_MEMORY_EVENTS`。不支持的提交分支或无法核实批次成员时记录 `UnsupportedSubmission`，不建立 flight 关联，账本沿用整份前缀 taint 的保守策略。没有新增后台导出或启动时实际采集。

## 重放和已知覆盖边界

用既有 `Holder::Recording { list, generation }` 区分复用前后的录制，新增 `Holder::Submission` 表示每次有确切关联的 flight。一个 backing 即使被两个列表或多个逻辑资源保活，容量也只按 backing ID 记一次。重放检查 Close 在提交之前、Fence 与 submission 的点完全匹配、提前结束录制无效、宿主完成有对应 Fence，且只在实际清理边界撤下录制边。送达次序不同但记录序列完整的流可以还原。相同事件的精确重传去重，冲突重复、缺失及生命周期因果乱序会 taint。 [账本入口](../../crates/victory-gpu/src/memory_snapshot.rs#L283) · [生命周期检查](../../crates/victory-gpu/src/memory_snapshot/recording.rs#L120)

离线模型中，完整持有证据可得到 List-held。当前真机接线只覆盖 typed refresh、注册 owner 和已知退役。生产 backing 的 `all_holds_observed` 保持 false，因此这条链可验证已知 List/Submission 边，不能把真实机器上的全部剩余持有或 `List-held` 字节排他性地归给该列表。异步 `take_coming` 添加的 refresh、其它 List/Descriptor 路径和额外的 Fence 未纳入。短记录容量、无全局原子切面和记录争用均沿用第一阶段限制。


## 共享堆身份与容量核查

本项只核查源码，未接入账本。常见 shared buffer 的入口是 `Host::shared_buffer`，随后是 ahead 命中，或 `shared_buffer_now → pool::cpu_buffer(CpuBuffer::Shared) → committed fallback`。ahead 也由 `shared_buffer_now` 造资源，不能因为它来自预建池就把它认成独占堆。小 RAM 主机有默认关闭 CPU-visible buffer 池的条件，真实运行使用哪个分支仍 Unknown。 [分配入口](../../crates/victory-gpu/src/host.rs#L18676) · [ahead 同一分配入口](../../crates/victory-gpu/src/ahead.rs#L277) · [池门控](../../crates/victory-gpu/src/pool.rs#L1337)

| 问题 | 源码结论与后续身份模型 |
| --- | --- |
| 父块在哪里创建 | `cpu_buffer` 通过 `CreateHeap` 建 CUSTOM / WRITE_BACK / L0 的共享池块，当前 `BLOCK` 为 64 MiB。`take_from_with_growth → Pool::add` 入池，可以在成功入池时为块签发一次 `BackingId`。Vec slot 可复用，不能当全局 ID。未入池的失败 heap 不发同一分配身份。 [CreateHeap](../../crates/victory-gpu/src/pool.rs#L1382) · [父块入池](../../crates/victory-gpu/src/pool.rs#L463) |
| 子分配和容量 | `Pool::taken` 拿到 `Piece { block, start, len }` 并携带父堆。普通池化 buffer 到 4 MiB，片段长度按既有 64 KiB 粒度，实际 `CreatePlacedResource` 使用 `piece.start`，逻辑宽度为 `desc.Width`。建议在已有锁边界携带 `(parent_id, offset, span, lease_generation)`，每次取出需新租约。父块字节计一次，其子区间用来分摊 Active、Retired 与空闲，不额外加容量。Guest 逻辑长度是另一字段。 [取片段](../../crates/victory-gpu/src/pool.rs#L449) · [buffer 对齐](../../crates/victory-gpu/src/pool.rs#L1349) · [逻辑宽度与实际 offset](../../crates/victory-gpu/src/pool.rs#L1430) |
| 多个逻辑资源能否共享 | 池 free ranges 保证同时出租的新片段不重叠。一个已切片的原生资源仍可被多个逻辑使用者引用，late promotion 将旧窗 buffer Clone 为新窗 CPU side 就是复用该 native resource 的实例。须传原租约 ID，不能从新包装、映射地址或 COM 数值再签发一个 backing。另有直通 `OpenExistingHeap*` 入口，重叠 imported view 应关联源 Guest section/区间及代次。 [片段出租](../../crates/victory-gpu/src/pool.rs#L449) · [late promotion](../../crates/victory-gpu/src/shadow.rs#L1137) · [已有页导入](../../crates/victory-gpu/src/inplace.rs#L557) |
| 释放与复用 | 成功关联的既有 `Reclaim` 回调在其最后引用时调用 `Pool::give`，然后进入 resting，`Pool::reclaim` 才使该片段可复用。失败的 placed/Map 创建有独立归还。`SetPrivateDataInterface` 失败分支故意保留片段，不能猜成已归池。整块从池移出可观测，最后 native heap Release 与 OS 实际驻留下降依然需要独立证据。 [关联失败](../../crates/victory-gpu/src/pool.rs#L1203) · [归还回调](../../crates/victory-gpu/src/pool.rs#L989) · [复用与整块移出](../../crates/victory-gpu/src/pool.rs#L486) |

这条 allocator-owned pooled 路径具备后续接线条件。当前函数返回的 `(ID3D12Resource, *mut u8)` 未携带 lease 或父块代次，无法可靠对接第一阶段，故 shared/placed 字节维持 Unknown。committed fallback 要在其成功边界分发独立分配 ID，导入路径须来源可追溯后才能去重。本轮未修改池、ahead 或直通代码。


## CPU-only 验证和工作区

~~~powershell
$env:CARGO_TARGET_DIR=Join-Path ([IO.Path]::GetTempPath()) 'arctory-memory-snapshot-phase2-target'
$env:CARGO_INCREMENTAL='0'
$env:CARGO_PROFILE_DEV_DEBUG='0'
$env:CARGO_PROFILE_TEST_DEBUG='0'
cargo test --offline --locked -p victory-gpu --features diagnostics --lib memory_snapshot:: -- --nocapture
cargo check --offline --locked -p victory-gpu --lib
~~~

最终 **22 passed，0 failed**，包括 8 个新重放场景。以 65,536 B 的单 backing 为例，两个记录关系和两次提交存在时只计 65,536 B。一条 Fence 达到只解除对应 flight，该 List 仍可重提交。该 List 清理后仍有第二个 holder 时，仍计 65,536 B。没有释放证据的末尾归 Unknown，实际释放证据才归 Released。错误 Fence、缺失、冲突重复、Release/Finish 提前以及未支持路径均有反例。普通库检查也通过。记录器仍固定 16,384 槽，每槽由 64 B 增至 72 B，测试测得静态记录器 1,179,672 B。首次编译因 D 盘满停止，已将该次失败生成的 scratch dep-graph 移至系统临时目录并在 C 盘完成重跑。 [新重放测试](../../crates/victory-gpu/src/memory_snapshot/recording_tests.rs)

本轮文件为 [host.rs](../../crates/victory-gpu/src/host.rs#L11186)、[shadow.rs](../../crates/victory-gpu/src/shadow.rs#L5913)、[memory_snapshot.rs](../../crates/victory-gpu/src/memory_snapshot.rs)、[runtime.rs](../../crates/victory-gpu/src/memory_snapshot/runtime.rs#L215)、新增 [recording.rs](../../crates/victory-gpu/src/memory_snapshot/recording.rs)、新增 [recording_tests.rs](../../crates/victory-gpu/src/memory_snapshot/recording_tests.rs) 和本报告。核对起始与结束工作树哈希，范围外的既有修改和未跟踪文件一致。两个既有 tracked 接线文件中的起始 diff 行都保留。工作分支、HEAD 和空暂存区一致，未暂存或提交。未启动 GTA VI、执行 GPU 测试或运行时采集。

**具备进入下一阶段的离线基础。** 可继续为共享堆接入父块/租约身份，并逐条扩展有明确成员和完成证据的持有链。需要未来另行授权的运行来验证真实覆盖、字节分布和时序开销。当前数据不足以判定游戏内独家 List-held 字节或设置预算。


