# Arctory-Xe 运行时资源内存快照方案

## 1. 可行性与范围

可行。建议在现有分配、持有与释放边界记录定长标量事件，由后台重放为逐 backing 字节账。快照用统一 QPC 截点，对每个来源记录覆盖范围和时间区间。驱动不可见的原生释放、GPU 实际访问和逐资源显存驻留须保留为 Unknown。

本轮直接读完两份前序报告，再定点核查报告引用的分配、池与持有函数。额外在已知的 diagnostics、内存指标和 FFX 导出文件内定位时钟、原始 DXGI 指标、身份可用条件与后台落盘模式，以确定能直接复用的边界。核查基线为 `main` / `669ce6c6d8b12b89553e3ac62491f0521f998d35` 的当前工作树，已有 30 个修改和 43 个未跟踪文件，暂存区为空。本文只设计，未生成运行时构建、启动游戏、采集或测试 GPU。 [资源生命周期审计](resource-lifecycle-memory-audit.md) · [资源所有者字节核算](resource-memory-accounting.md)

## 2. 现有能力与新增范围

| 已有接口或素材 | 可直接复用的部分 | 边界及待实现项 |
| --- | --- | --- |
| `diagnostics::Timestamp::now` 和 `clock::session` | 原生 QPC 时间、时钟锚、PID、进程创建时间、已有 session 信息。 | 采样 session 必须有独立的有效 ID。QPC 频率沿用时钟模块，构建 SHA、源码版本与配置摘录在后台或启动冷路径取得。 [时钟及会话](../../crates/victory-gpu/src/diagnostics/clock.rs#L27) · [时间戳](../../crates/victory-gpu/src/diagnostics/clock.rs#L89) |
| `HostTexture.serial`、`Shadow.id`、`HostList::epoch` | 纹理包装、镜像对象和列表录制代次的已有标量。 | backing ID、Guest lifetime ID、快照自身 list ID 待接线。池的 slot 编号只能在其 slot generation 内解释。DIRECT Journal 的 `ListTrace/FenceTrace` 依赖既有日志接入，快照需要独立运行。可选关联由同一现有对象生命线显式建立。 [纹理](../../crates/victory-gpu/src/resource.rs#L4929) · [镜像](../../crates/victory-gpu/src/shadow.rs#L5960) · [录制代次](../../crates/victory-gpu/src/host.rs#L12043) · [DIRECT ID 条件](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L403) |
| `host::submissions` 和既有完成路径 | STARTED/FINISHED 水位，加上现有提交和完成点能提供的 queue/fence 标量。 | 水位属于宿主提交号，与 native fence value 分开。逐资源依赖仍需要已标识的 list generation、实际提交 occurrence 和 queue/fence。缺失时只保留已知级别。 [提交水位](../../crates/victory-gpu/src/host.rs#L1079) · [现有 Fence 完成读取](../../crates/victory-gpu/src/host.rs#L26) · [plan 归还](../../crates/victory-gpu/src/host.rs#L9191) |
| `Host::video_memory_groups`、`residency::memory_status` | 后台通过 made_host() 读取已初始化宿主的 DXGI 两域原始指标，并读取系统可用物理内存。宿主未就绪时输出 null，采样不触发设备初始化。 | 保留 adapter/node、成功状态与 API 时间区间。采用现有 `PROCESS_MEMORY_COUNTERS_EX` 调用模式读 `PrivateUsage` / Working Set，失败写 null。系统 commit/limit 另采 `GetPerformanceInfo` 并乘页大小。`video_memory` 带日志与 budget cap，应留作原决策路径。 [已创建宿主](../../crates/victory-gpu/src/host.rs#L1760) · [原始 DXGI](../../crates/victory-gpu/src/host.rs#L18529) · [内存状态](../../crates/victory-gpu/src/residency.rs#L13) · [进程计数模式](../../crates/victory-gpu/src/compilemem.rs#L314) |
| `HOST_TEXTURES`、`STAGED`、`ALIVE`、send spare 等现有聚合计数 | 对同覆盖范围的逐条结果做交叉校验。 | 其 wrapper、payload、bucket、累计量口径不同。避免调用会持锁遍历或触发 census 的聚合函数做每次快照，例如 `shadow::memory` 会在特定条件下做 `same_bytes`。 [纹理计数](../../crates/victory-gpu/src/resource.rs#L4893) · [staging](../../crates/victory-gpu/src/texture.rs#L869) · [scratch](../../crates/victory-gpu/src/host.rs#L3922) · [census](../../crates/victory-gpu/src/shadow.rs#L5655) |
| FFX passive 自动导出 | 复用仓库外目录校验、后台工作线程和临时文件发布的做法。 | FFX schema、缓存上限和触发器属于另一采集器。新账本独立限额，退出协调仍需实现。 [启动和目录](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L175) · [原子发布](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L279) |

实现时将事件采集器、后台账本和快照写入器放在独立的 diagnostics 模块。首版从进程初始化开始持续收集标量，输出可选定窗口。中途开启且未覆盖存量时标记 `baseline_missing`，首版不持生产锁扫描存量。观测数据只包含标量、区间和枚举，导出在仓库外。Timeline、DIRECT Journal 和资源同步逻辑保持其现有职责。

## 3. 逐分配身份与关系

| 记录 | 字段及主键 | 约束 |
| --- | --- | --- |
| `Backing` | `(session_id, backing_id)`，创建 QPC、allocator / initial_owner / 当前覆盖、资源类型、容量和来源、reserve/commit、heap/segment 证据、释放时间及证据。 | 在确认新 heap、原生独立分配、section 或私有分配建立时创建 ID。用 producer lane generation + 单调本地序号构成，地址和原生指针复用时发新 ID，计数溢出标覆盖丢失。 |
| `Extent / Lease` | `backing_id + [offset,end) + lease_generation`，当前 owner、逻辑/容量字节、状态、入池请求/ready/再取出时间、pool_id。 | 区间用于分摊父块容量。子分配回池后递增租约代次，父块 ID 保持。全块总量与子区间分摊是同一账。alias 的重合边由后台切为不重合区间。 |
| `LogicalResource` | `guest_resource_id + lifetime_generation`、HostTexture serial、Shadow ID、side、逻辑字节及 `direct_map / texel_payload / buffer_range / staging_footprint` 等含义。 | 存在待解析关联时允许 null 和原因。按地址找到的窗口可附 `guest_backing_id + section offset`，只有真实解析点才能提供。逻辑资源数与 backing 数独立。 |
| `Relation` | `from_resource → to_backing/extent` 和 `resource → resource`，类型为 `placed_in / aliases / imported_view / mirror_of / twin_of / staging_for`，带生效和结束时点。 | `aliases/imported_view` 表示已证实共享 backing。`mirror_of/staging_for` 表示独立分配的用途关系，内容是否相同保持 Unknown。地址或范围重叠仅供候选检查。 |
| `HoldEdge / Submission` | `(holder_kind, holder_id, generation, target_lease, hold_reason)`，在点上发生的持有次数、创建/解除时间；待工作与实际提交 occurrence、queue ID、fence ID/value 和完成来源。 | 每个目标记录 `observed_list_count`（唯一 list + generation）和 `observed_hold_edge_count`；开放未覆盖路径时总引用数为 null。用角色区分录制、待提交、flight、descriptor、注册及池。多列表和多次提交对 backing 字节无乘数。 |

创建时使用现有分配点持有的 size、desc 和 pool token。置于堆中的纹理以 `Piece` 容量和父块 ID 为准，committed 纹理的 `GetResourceAllocationInfo.SizeInBytes` 标为设备报告的布局需求。可见 buffer 的请求值、实际 Width、桶大小、父块区间、section 提交容量分别保存。未取得对齐、内部 allocator/driver 字节时使用 `capacity_kind` 和 null，保留原始证据；禁止为了补值在热路径追加 GPU API、对象解析或大块扫描。 [分配信息](../../crates/victory-gpu/src/resource.rs#L4912) · [片段位置](../../crates/victory-gpu/src/pool.rs#L449) · [Mirror 宽度来源](../../crates/victory-gpu/src/shadow.rs#L5955) · [GPU/CPU staging footprint](../../crates/victory-gpu/src/texture.rs#L3216)


## 4. 最小观测点

以下均为建议挂载点。记录应贴近已有操作成功或容器变更的位置。能在既有锁内确定线性化顺序时，只在该位置复制有限标量并发布，不增加锁或改变退出路径。跨容器移动用同一 transfer ID，容量在移动中仍归原 backing。具体 put/take/失败分支都需有配对证据。

| 覆盖目标 | 建议挂载点与新增事件 | 已知缺口 |
| --- | --- | --- |
| Host Texture、tile 和 alias | `try_host_texture` 的成功分支记 native 资源与实际分配类型，`HostTexture::new*` 绑定 serial，`hosted_with / want_level / let_go_idle` 记发布、替换、脱钩。已存在的 tile 分配、映射和返还路径提供 heap/page runs。alias 用已知 section 与物理 tile 的映射。 | `HostTexture::drop` 只给 wrapper 结束，普通 committed 没有普遍可用的最终 native Release 回调。tiled/alias 未拿到物理映射时保留未解析 wrapper，禁止另报 committed 容量。 [创建分支](../../crates/victory-gpu/src/resource.rs#L5132) · [替换](../../crates/victory-gpu/src/resource.rs#L1669) · [wrapper Drop](../../crates/victory-gpu/src/resource.rs#L5011) · [tile mapping](../../crates/victory-gpu/src/tiles.rs#L508) · [alias 账](../../crates/victory-gpu/src/alias_rt.rs#L53) |
| Guest backing 和普通注册 Mirror | `Section` 现有创建、提交、映射和回收成功路径提供 section ID/offset。`register/unregister` 记 Guest lifetime，`lookup_buffer` 成功物化后关联 `Entry.shadow`。在 `buffer_sides` 和现有 side 分配/直通路径绑定 CPU、GPU backing。 | 注册成立但尚未创建 Shadow 时为零个已知 host mirror，并保留 Guest 对象条目。Guest 映射关系无法从已有 token 传递的分支标 Unknown。 [section](../../crates/victory-hle/src/modules/xmem.rs#L967) · [unmap](../../crates/victory-hle/src/modules/xmem.rs#L3276) · [注册](../../crates/victory-gpu/src/shadow.rs#L8655) · [绑定](../../crates/victory-gpu/src/shadow.rs#L9108) · [side](../../crates/victory-gpu/src/shadow.rs#L236) |
| Loose Mirror 与 Exact | `LOOSE` 成功插入、实际别名键、替换 `TAKEN_OVER` 与删除记录 owner 边。Exact 在新 backing、领取 ready、入 quarantine、毕业、丢弃与 overflow retire 记录分开的事件，保留 frame/submission 水位。 | Exact 回池可保有同一原生 buffer，经新 `Shadow.id` 重新绑定。`ExactStore::snapshot` 跨读锁与池锁输出聚合，不能给逐分配切面。 [Loose 插入](../../crates/victory-gpu/src/shadow.rs#L9588) · [旧窗](../../crates/victory-gpu/src/shadow.rs#L9359) · [Exact 取出](../../crates/victory-gpu/src/shadow.rs#L10089) · [Exact 池](../../crates/victory-gpu/src/shadow.rs#L9837) |
| Upload、staging 与 heap 子分配器 | `upload_buffer / cpu_buffer` 成功创建、`texture::staging` 成功绑定后记录 footprint、原生容量及 GPU detile linear 的独立 ID。`Pool::add/taken/give/reclaim` 记父块出生、区间领取、resting、ready、移除；已有 `Reclaim::release` 回调记 native 子片段最后引用。 | `give` 只是 resting 开始，`reclaim` 才使片段可复用。空块移出池只证明 allocator 不再持有；若有未覆盖的外部 COM 所有者，backing 释放时间仍为 Unknown。 [上传](../../crates/victory-gpu/src/host.rs#L15607) · [pool buffer](../../crates/victory-gpu/src/pool.rs#L1382) · [staging](../../crates/victory-gpu/src/texture.rs#L3173) · [区间](../../crates/victory-gpu/src/pool.rs#L449) · [归还回调](../../crates/victory-gpu/src/pool.rs#L989) |
| send / list scratch idle pool | `send::memory/give_back` 与现有实际丢弃分支，scratch 的取出/`give_chunks_to`/trim，以及 `give_uploads`，按原有分支记 checkout/return/drop。`card_done` 关联已完成 plan。 | spare 只在成功入池时归 Pool-idle，超尺寸直接丢弃、ready 与 release 分开。copy bounce 依现有 COPY→DIRECT 链，禁止加轮询或等待。 [send](../../crates/victory-gpu/src/host/send.rs#L541) · [scratch](../../crates/victory-gpu/src/host.rs#L3898) · [归还](../../crates/victory-gpu/src/host.rs#L3958) · [plan 完成](../../crates/victory-gpu/src/host.rs#L9191) |
| list、descriptor 与待提交工作 | 首版记录能携带目标 ID 的 `defer_refresh/defer_texture/hold_upload` 和已有 typed hold 入口。descriptor 仅在已明确的 owner slot 更新时发边。记录 Reset/Drop 的旧录制代次关闭；后台按 generation 一次删除边。提交与完成沿用现有 Execute/Signal/完成观察后的标量。 | `Box<dyn Send>` 与普通 COM `keep` 没有通用可靠的目标 ID。只扩展已知的 typed 调用点，未覆盖则输出 `hold_coverage=partial`。提交完成释放 occurrence 相关边，录制代次仍可能重提交；实际 GPU 采样不在首版。 [刷新持有](../../crates/victory-gpu/src/host.rs#L12889) · [纹理持有](../../crates/victory-gpu/src/host.rs#L13437) · [擦除与 COM](../../crates/victory-gpu/src/host.rs#L13350) · [Reset](../../crates/victory-gpu/src/host.rs#L11925) |
| 通用退役队列、异步回收 | 在能取得 backing token 的调用点发 retire 请求和 ID，进入 `RETIRED` 后关联真实 submission watermark。`bury` 区分进入待析构批次、实际 drop 和后台完成。只在已有终点证据处发 `BackingReleased`。 | 擦除类型队列条目只能报匿名退役及覆盖缺口。设备移除或无法解码的完成值标明异常。释放前已发生请求、已符合条件或已被取出队列，都不直接减少 backing 字节。 [入队](../../crates/victory-gpu/src/host.rs#L1085) · [后台析构](../../crates/victory-gpu/src/host.rs#L1136) · [出队](../../crates/victory-gpu/src/host.rs#L1164) |

建议先闭合 committed/placed 纹理、注册/Loose/Exact 镜像、Upload/Staging、send 和 list scratch 的 allocation/return 链，再补齐 typed list、descriptor、Flight 和 retired 边。贯穿两步验证切面与容量守恒；未覆盖的列表绑定、私有驱动分配、tile/共享 backing 分支单独在 coverage 中声明。历史 `retire` 计数、COM/Arc 引用总数和最近使用时间只能用于校验或定位，不作为逐条归属依据。

## 5. 生命周期与归属判定

~~~mermaid
flowchart LR
    A["新分配 / ready 领用"] --> B["Active"]
    B -->|"脱离注册，且工作唯一保活"| C["List-held"]
    B -->|"最后有效 owner 逻辑退役"| D["Retired"]
    C -->|"工作终结，进入退役或休整"| D
    C -->|"已有安全回池证据"| E["Pool-idle"]
    D -->|"隔离结束，允许复用"| E
    B -->|"无其他 owner，终点已证实"| F["Released"]
    D -->|"底层释放证据"| F
    E -->|"allocator 确认释放底层分配"| F
    E -->|"新 lease"| B
~~~

- **Active** 包含有效注册或仍由有效缓存分发的对象，另标 `registered_only`、已有录制引用、已提交和完成等证据。空闲时间或 GPU 完成不会自行改变注册状态。缓存脱钩只结束该 owner 边。
- **List-held** 要求当前有效 owner 已脱钩、唯一明确保活的是某录制代次或待提交/在途工作，并且其他可能保活路径的覆盖足够。若还有 descriptor、未结束的注册或来源丢失，不能把它归到列表名下。Reset/Drop 移除对应 generation，完成一次提交仅移除其 occurrence。 
- **Retired** 需要明确退役、隔离或 resting 证据。Fence 完成、撤出 retire 队列、等待后台析构和最后引用结束各记时点。已证明所有有效别名均脱钩时，才把共享区间整体计入 Retired。
- **Pool-idle** 要求 allocator 已允许领取。按 `reusable_bytes`、`whole_backing_releasable_bytes` 分列。后一项仅用于全块、无隔离且已有完整所有权证据的对象，表示符合分配器释放条件，未表示 OS 回收了驻留页。未用过的 OS heap 空区间可计 idle，`returned_qpc` 留 null。
- **Released** 在观测到实际分配终点后记墓碑，包括 `released_qpc` 与证据。确认子租约结束时记 `lease_ended_qpc`，父块继续记账。只知道持有者交出 COM 引用时记 `owner_dropped_qpc`，状态或终点按剩余证据标 Unknown。墓碑按固定空间保留，汇总保留已确认释放流量。
- **重叠处理。** 先按 backing/区间解析有效所有权。仍有有效可分发 owner 的共享区间算 Active，已退役 owner 单独留边。其余区间有明确退役证据则算 Retired，其次看是否符合 List-held，再看 ready。状态依赖缺失时算 Unknown。Exclusive owner 由唯一可证持有容器取得，多方同等保活以 `shared_hold` 单列。离线另按 `initial_owner` 重聚合时使用相同区间，两个所有者视图分别使用。


## 6. 同一采样截点和并发一致性

1. **发布边界。** 每个 producer lane 为固定容量 SPSC 环。已注册线程用 TLS lane token，发布者记录递增的 attempt 序号和 in-flight 标志，写入事件后用 Release 发布连续尾号，消费者以 Acquire 读取。若一组状态变更需要多个槽，按一次 attempt 预留并整体发布。一次范围很大的操作只发可重放的结束标记，例如关闭整个录制代次。生产已有锁决定同一 owner 的操作顺序；跨锁、跨线程移交时记录源版本和显式 transfer ID，收齐前只报告 pending/Unknown。事件需有足以夹住真实变化的 QPC 边界。若只能在事后记录，标记时序证据不完整。
2. **截点。** 单个后台 reducer 连续消化事件。采样时先读 lane 注册版本和各 lane 的 attempt/published/in-flight 向量 `H0`，再取 `T = QPC`，随后读 `H1`。使用在 `T` 前线性化的完整事件重放，`T` 后事件留给下一切面。向量稳定、无 pending、无缺失且关系完整时，可确认涉及范围在 `T` 的账本状态。变化时只将有完整 QPC 顺序和依赖证明的事件纳入 `T`。横跨 `T`、同 tick 无明确顺序、版本不符、未决 in-flight 或 lane 注册竞争的区间标为 `Unknown/transition_at_cut`，不让生产线程停下来等切面。事件时序与对象所属域均未知时降级整条受影响来源。重放产物保留 cut QPC、两次向量、来源版本与扫描 bracket。后台可有限次重试，下次周期仍能继续。
3. **宿主指标。** 同一采样任务以 `T` 为时间锚，分别记录进程、系统、DXGI 查询的 QPC 前后及失败状态。DXGI 两域本身顺序查询，现有组接口至少记录整次调用区间。跨源时差超过采样目标时标记 `metrics_alignment=stale/late`，仍可保留同次诊断文件中的独立观测。账本与 OS 指标来自同一采样窗口，只有输入证据允许的部分具有同一截点语义。逻辑帧/Present ID 可作为显式来源标注，不能从采样周期推导。
4. **缺失修复。** 满环时不等待，不覆盖未读数据，增加按 lane 与事件类的 drop 计数和序号缺口。跨过缺口的 owner/domain 带 `tainted_since_seq`，以后的快照即使空闲也持续显示受影响。若可识别特定 backing，只将受影响范围降级。零事件丢失不代表代码挂载完整。只有后续完整的总状态重声明或下一次从初始化全程无缺口的采样可清除相应污染。首版不为修复去锁生产容器。轮转时保留本会话起点、已应用范围、丢失和 taint；截点后才发生的缺失单独标在后续覆盖区间。

日志次序只定义同一 producer 的发布顺序。reducer 检查同一所有权的前置版本和显式跨 lane 依赖，处理出序、迟到和重复。不得用 QPC 或事件到达次序补出本不存在的依赖。透明性依赖 producer 从不获取采集器锁、从不等待 drain，且 diagnostics 没有分配或回收决策入口。

## 7. 分域账本和快照格式

四域以同一 `backing_id` 关联，保留容量和观测来源。物理/驻留与供应者归属分别标注。

| 域 | 记账方法 | 与其他口径的关系 |
| --- | --- | --- |
| CPU 私有提交 | 记录可定位的私有分配及实际 commit/decommit 页或 allocator 容量。`reserved_bytes`、逻辑长度和已确认提交分别列。 | `Private Bytes` 为整个进程私有提交读数，含未归属内存。`Working Set` 是驻留的进程页面，可含共享页。分配请求、可用容量和提交各自有来源标记。 |
| 共享 backing | section/共享 heap 的唯一已确认区间或页。区分 pagefile/file-backed、预留/提交、不同视图及导入来源。 | CPU 映射和 GPU 导入如果指向同一分配只建立关系。若同一 backing 同时有 Non-local 可访问证据，两个域可看见同一份，无全域可加总列。 |
| DXGI Local Memory | 按 adapter LUID/node 和 heap 分配证据记录已知 local 归属的容量，物理映射按唯一 tile/区间。若只有 heap 属性则标 `placement_intent`。原始 `CurrentUsage/Budget` 分栏。 | DEFAULT、BAR 映射和容量不保证当前物理驻留在 local。保留未知归属和证据强度。 |
| DXGI Non-local Memory | 同样保留已知 segment 归属、分配容量等证据，附原始 Non-local `CurrentUsage/Budget`。 | CPU-visible 或共享属性不能单独证明当前在 Non-local。独立副本有独立 backing，已知共享 overlap 只记跨域关系。 |

系统 Commit/Commit Limit 单列，供观察系统压力。每个 owner 在各域分别输出 `logical_resource_count`、`unique_backing_count`、分配容量及 Active/List-held/Retired/Pool-idle/Unknown 字节。跨 owner 分摊同一父块时，先切成不重叠的 extent，再按 coverage/owner 汇总。backing 数在多个区间的所有者视图中可以重叠，总计从 ID 集合重新求。每行均附 `capacity_kind` 或按来源分桶。对已识别、已定大小的账，确认容量等于四个现存状态加 Unknown-state 字节。另列 `unknown_capacity_count` 和 `unattributed_bytes`，无法量化时为 null。Released 不进入当前字节和资源数。进程 Private Bytes、Working Set、系统 Commit、DXGI Usage 以及已归属容量均分列输出，无相加、相减归因。

首版用版本化 JSON，后台流式落盘。ID、QPC、fence value 与字节用十进制字符串或受 schema 明确约束的整数，下面统一用字符串表示这些 64 位字段。示例只展示一个 8 MiB 纹理堆的分区，两个列表引用其中同一片段。系统数字是示意，未进行本轮采集。

~~~json
{
  "schema": "arctory.runtime_memory_snapshot.v1",
  "session": {"id": "example", "pid": 1234, "qpc_hz": "10000000"},
  "cut": {"qpc": "2000000", "producer_bracket_qpc": ["1999980", "2000030"]},
  "coverage": {
    "baseline": "from_start",
    "event_loss": "0",
    "state_complete": false,
    "missing": ["untyped_com_hold", "native_committed_final_release"],
    "metrics_alignment": "bracketed"
  },
  "backings": [{
    "id": "3.1.88",
    "allocator": "texture_heap",
    "created_qpc": "1200000",
    "capacity_bytes": "8388608",
    "capacity_kind": "heap_desc_size",
    "domain_evidence": "dxgi_local_placement_intent",
    "released_qpc": null,
    "extents": [
      {"offset_bytes": "0", "capacity_bytes": "2097152", "lease_generation": "2",
       "logical_bytes": "1700000", "owner": "host_texture", "state": "Active",
       "guest": {"id": "g5", "generation": "1"}, "host_serial": "71",
       "observed_list_count": 2, "list_count_complete": false,
       "list_holds": [{"id": "l7", "generation": "9"}, {"id": "l8", "generation": "3"}]},
      {"offset_bytes": "2097152", "capacity_bytes": "1048576", "lease_generation": "4",
       "owner": "texture_retire", "state": "Retired", "retired_qpc": "1890000",
       "fence": {"queue_id": "q1", "id": "f4", "target": "82", "observed": "81"}},
      {"offset_bytes": "3145728", "capacity_bytes": "5242880",
       "owner": "texture_pool", "state": "Pool-idle", "pool_id": "tex0",
       "ready_qpc": "1960000", "whole_backing_releasable": false}
    ]
  }],
  "owner_summary": [
    {"owner": "host_texture", "resources": 1, "capacity_bytes": "2097152", "active_bytes": "2097152"},
    {"owner": "texture_retire", "resources": 1, "capacity_bytes": "1048576", "retired_bytes": "1048576"},
    {"owner": "texture_pool", "resources": 0, "capacity_bytes": "5242880", "pool_idle_bytes": "5242880"}
  ],
  "relations": [{"type": "placed_in", "from": "host:71", "backing": "3.1.88", "offset_bytes": "0"}],
  "unknown": [{"scope": "native_committed_final_release", "bytes": null}],
  "os": {
    "process": {"qpc": ["2000031", "2000080"], "private_bytes": "536870912", "working_set_bytes": "268435456"},
    "system": {"qpc": ["2000081", "2000130"], "commit_bytes": "2147483648", "commit_limit_bytes": "4294967296"},
    "dxgi": {"qpc": ["2000131", "2000230"], "node": 0,
      "local": {"usage_bytes": "33554432", "budget_bytes": "2147483648"},
      "non_local": {"usage_bytes": "16777216", "budget_bytes": "1073741824"}}
  }
}
~~~

正式输出还需各状态的零值或 null、伴随的 coverage、released 墓碑和 pool/reserved 明细。已知 Mirror 与 Guest 的副本关系用 `mirror_of`，Host 与 imported view 共享区间用 `aliases`。前者可分别增加各自分配容量，后者只有一个 backing。


## 8. 后台导出、容量与性能

- **启停。** 建议 diagnostics 编译门控，加默认关闭、启动时读取一次的独立开关。关闭的构建编译消除观测。已编译但关闭时只在现有边界作一次快检，不发 ID、不读时钟、不分配 TLS lane、不启动线程。开机先初始化固定容量区，再允许资源事件，线程启动失败时保持关闭。停采集时当前切面的已发布前缀仍可导出，退出等待仅在宿主正常收尾路径作有限时尝试，不加在析构资源、Fence 或渲染路径上。
- **缓冲区。** 首版候选为 64 lanes × 1024 slots × 64 B = 4 MiB 数据载荷，外加少量控制头和对齐。每线程在固定表中有限次尝试领取 lane，失败记覆盖缺口。线程结束仅标关，后台读完尾号后才允许新 lane generation 使用原槽。大事件最多占预先上限内的连续片段，整体接纳或整体丢弃，无热路径堆分配。lane 注册、事件序号和 in-flight 需定义 Rust 原子与内存顺序，开始标记必须先于待观测变更，最终发布必须晚于该变更和事件写完。推进不依赖后台进度。
- **预分配与上限。** 建议观测器计划上限 **48 MiB**，包括 4 MiB 环数据、32 MiB reducer 表与索引、8 MiB 分块 writer 队列及 4 MiB 控制头、线程栈和序列化工作区。它是观测器自身的设计上限，需用实际类型大小和线程栈测量验证。分配记录、区间、引用边和墓碑共享显式限额，存活行到上限时保留超限计数及来源，禁止静默逐出存活行后报告完整。紧缩历史墓碑不影响未来 ID 唯一性。观测内存也报告预留、实际提交和高水位。
- **采样。** reducer 周期 drain，只扫描自身的标量数据。建议启用时每秒形成一组小型汇总，逐分配快照在指定窗口稀疏导出，默认完整间隔可从 10 秒开始，另支持一次请求与正常结束。低开销优先记录容器成员变化和实际成功转移，重复 GPU draw/dispatch 与已持有相同资源不增加分配事件。现有重复引用若需记录 multiplicity，后台按已有追加点折叠，压力过大时声明该关系覆盖不全。`QPC`、锁内标量发布和 Reset 批量动作的实际成本都要测。
- **写出。** 一个 reducer 和一个 writer。reducer 冻结自身截点并按固定块向有界队列非阻塞发送，期间渲染继续写各自的环。writer 在仓库外独立 session 目录写临时文件，完整尾标校验、按保存要求 flush 后以同目录唯一文件名发布。写端落后时跳过下一全量快照，分块中途溢出时丢弃未提交临时产物并累计 `skipped_snapshot / export_backpressure`。永久 I/O 错误时记录失败并退避。每个文件有 schema、序号、大小/记录数、覆盖向量和完整尾标，文件配额与窗口可配，未成功完成不发布最终名。急退或进程终止只能依赖已发布快照。初版禁用持久化全量事件日志，以免磁盘写入干扰内存压力测量。 [既有发布参考](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L279)

关键风险是观察事件扩大生产锁临界区、异步写端阻塞导致覆盖丢失、opaque COM 终点不可见，以及跨队列完成误关联。producer 只读取调用点已有的标量和诊断 token。禁止复制 Arc/COM、把 Weak 升级作扫描、注入原生私有数据回调、额外 Map/Readback、调用资源准备入口、重查 Fence 或触发 submit/flush。后台不得通过强引用延长被测对象寿命。取不到可靠 ID、终点或原始大小时保留 Unknown，不能以观测方便为由改动原保活、Barrier、HostList 调度和资源回收规则。

## 9. 验收与未来验证

### CPU-only 设计验证

| 用例 | 应满足的结果 |
| --- | --- |
| 分配与释放平衡 | 合成 committed 分配、placed block 拆分、池复用和整块释放。逐 backing 满足区间无越界、无重叠双计。测试前后按已确认的物理事件检查 `起始容量 + 新增 commit - confirmed decommit/release = 结束容量`。移交 owner、Fence 完成、子租约归池和 ready 重领均保持总容量。 |
| 重复记账 | 同地址重建、旧列表引用原代、父块与子区间、tile alias、多次 section view、相同 Guest 区间的独立 CPU/GPU Mirror。按 backing 去重后，多 list 仅增加关系数。尝试重复事件、反序事件及非法端点并验证 reducer 暴露异常。 |
| 状态及退役 | 两列表、一列表多次提交、多队列依赖、复制→绘制完成、descriptor 脱钩、Exact quarantine、resting、后台 Bury 延迟以及设备移除。只结束已完成 occurrence。仍可重提交的代次持续保活。最后 COM 不可见时保留 Unknown，模拟合法的长期注册与 cache idle 不应自动被判泄漏。 |
| 竞争和丢失 | 阻塞一个 producer 在发布前，切面跨同 tick，lane 退出后复用，漏掉 alloc、转移或 release，跨线程事件乱序，ring/表/写队列饱和。快照必须一致或明确损失来源，生产进度不依赖 reader。再取一个无新丢失的快照也不可自动清除旧污染。 |
| 行为中立 | 模拟分配器、列表、引用与 Fence，分别以关闭、开启、满载和失败输出运行。比较调用次数、顺序、返回值、相对列表或 Fence 边界的最后 Drop、池转换与回收顺序。断言 observer 不持资源、不执行额外操作。用并发压测测诊断 CPU、分配次数和内存高水位，验证固定限额。 |
| 输出完整性 | 验证 schema、64 位无损、零值/null、已知总量与状态之和、重复关系、路径失败、部分写、优雅结束和中断。消费者只读有完整尾标的发布文件。对落盘延迟和 skipped snapshot 可独立计数。 |

### 未来运行时验证

1. 取得授权后，在相同构建、配置和场景下做观测开关对照。对齐启动、进入场景、稳态、场景切换和最后一段活跃工作，使用 QPC、PID/创建时间和明确来源的场景标签。量测生产分配/释放计数、list reset 与批次完成数、帧时间和刷新区间的 P50/P95/P99、诊断 CPU/私有提交、ring 高水位、覆盖与落盘时延。CPU-only 得出的性能上界在真实场景重新确认。
2. 在各域的同点账上分开核对逻辑尺寸、具有真实容量证据的 backing、可归因状态、空闲池和 OS/DXGI 独立指标。以现有 `HOST_TEXTURES/STAGED/ALIVE` 等相符口径作校验。缺失或 Unknown 纳入覆盖率，不能借 OS 总量填未知 owner。逐池核对可复用区间与整块可释放量。
3. 分辨正常缓存、长期保留与泄漏候选。以同一 backing ID 跟踪跨场景年龄、最后一次已知使用、最后保活者以及退役到完成、完成到交还、交还到释放的时延。检查存活容量是否随等价周期持续净增长，以及退役/池回收条件已满足后仍无终点证据的条目。先排除缺失事件、正常注册和明确限制内的池，才列泄漏候选。
4. 进入预算设计的条件是关键 owner 的创建和回收链可复算、各状态字节无重复、时间和丢失可见、诊断开销对现有路径的影响可量化。若最热点缺少 typed hold 或 native 终点，先补相应证据或明确保留 Unknown。CPU-only 与游戏运行验证均是后续工作，本轮未执行。


