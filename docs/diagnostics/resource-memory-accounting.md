# Arctory-Xe 资源所有者内存字节核算

## 1. 审计范围与工作区

审计工作树为 `D:\vixtory-repos\trustno1-coder__VICTory-NVIDIA-intel2`，分支 `main`，HEAD 为 `669ce6c6d8b12b89553e3ac62491f0521f998d35`。开工时有 30 个已修改 tracked 文件、42 个未跟踪文件，暂存区为空。完整阅读上一轮报告后，使用当前工作树核对源码、计数器和回收条件，并对既有运行日志作离线统计。本轮只新增本文，未启动 GTA VI、执行 GPU 测试或动态采集。源码行号对应审计时的工作树。交付前逐项复比 SHA-256，既有 30 个已修改和 42 个未跟踪文件内容一致，HEAD、分支和暂存区状态一致。 [上一轮生命周期审计](resource-lifecycle-memory-audit.md)

**当前各所有者的占用字节数、对象数和排名均为 Unknown。** 当前源码能确定分配、所有权和计数口径，历史日志能复算部分聚合值。两者均缺少当前时点的逐 backing 快照。历史样本中，已量到的较大资源口径是 Loose Mirror 覆盖长度和 Host Texture 分配估算。普通注册镜像、退役及驱动私有分配尚无独立字节值，现有数据无法确定高内存压力的主要来源。 [镜像聚合 `shadow::memory`](../../crates/victory-gpu/src/shadow.rs#L5655) · [纹理计数 `HostTexture::new`](../../crates/victory-gpu/src/resource.rs#L4929) · [进程统计 `procmem`](../../crates/victory-gpu/src/procmem.rs#L220)

## 2. 分类、计量单位和状态转换

主账按内存域和底层分配记录。键为 `session + domain + backing_id + allocation_epoch + byte interval`。独立 native resource 记一条分配。placed resource、别名和多重映射指向底层 heap/section 的区间，tile 记物理 tile heap/page，父块与子区间只选一层计入总量。另记 Guest 对象代次、`HostTexture.serial`、`Shadow.id`、逻辑覆盖区间、分配创建者和各条保活引用边。序号识别包装版本，池复用时新包装可以继续指向原 backing，CPU/GPU 地址和 COM 指针需要代次以防复用。 [纹理序号 `HostTexture::new`](../../crates/victory-gpu/src/resource.rs#L4929) · [镜像序号 `Shadow::new`](../../crates/victory-gpu/src/shadow.rs#L5960) · [直通 `Shadow::placed`](../../crates/victory-gpu/src/shadow.rs#L5884) · [复用 `ExactStore`](../../crates/victory-gpu/src/shadow.rs#L10096) · [块与片段 `Pool::taken`](../../crates/victory-gpu/src/pool.rs#L449)

同一字节在一个快照只具有一个状态。先按证据识别显式退役，再识别有效注册或使用，随后识别仅由列表或待提交工作持有，最后识别已可分配的池容量。共享区间合并仍有效的别名持有关系，只有原 backing 区间整体退役才能归为 Retired。状态证据不足归 Unknown。保活边可多条，汇总时用分配所有者视图或独家保留者视图，各自去重。 [通用退役 `retire`](../../crates/victory-gpu/src/host.rs#L1085) · [窗引用 `let_go_idle`](../../crates/victory-gpu/src/shadow.rs#L5601) · [隔离池 `ExactPool::graduate`](../../crates/victory-gpu/src/shadow.rs#L9837)

| 状态 | 核算条件 |
| --- | --- |
| Active | 有有效注册、仍可分发的活跃对象或明确的进行中使用。分开标记 `registered_only`、`recorded_use`、`executed_use`，只有相应证据才升级。长期未使用的有效注册仍有保留成本。 |
| List-held | 已脱离有效注册或活跃所有者，且唯一可确认的存续原因是待录制、已录制可再提交或在途工作。资源在 Active 时同时被列表引用，列表只记引用边。已经显式退役的对象另记 Retired 与剩余阻塞项。 |
| Retired | 已逻辑脱钩或退回隔离队列，等待提交完成、列表重置、最后引用、后台 drop 或池片段休整。Fence 完成后仍可能留在此状态。 |
| Pool-idle | 已可复用的空闲对象、完整空闲块或已归还片段。单列 `ready_reusable` 与 `whole_backing_releasable`，混合块中的孔洞只能在块内复用。 |
| Released | 分配器确认释放底层 backing，或解除映射且最后所有者已释放。归还子分配只终止该次租约，底层块仍在池中时继续计入。此状态不保证 OS 使用量同步下降。 |
| Unknown | 无法确认所有者、大小、实际状态或多个观测口径重叠未消解。描述符绑定、时间相近和地址相同都无法建立实际 GPU 使用。 |

账式按域和同一快照计算 `已识别 backing 容量 = Active + List-held + Retired + Pool-idle + 已知大小但状态 Unknown`。大小未知的分配另列对象数，下界和覆盖率，不能给整个域硬凑精确总量。块内对齐空隙记入相应区间或单列分配器开销。 [池休整 `Pool::give/reclaim`](../../crates/victory-gpu/src/pool.rs#L476) · [最后 COM 回调 `release`](../../crates/victory-gpu/src/pool.rs#L989)

```mermaid
flowchart LR
    A["分配或池内领取"] --> B["Active：有效注册或使用"]
    B --> C["List-held：脱离活跃所有者，仍由工作持有"]
    B --> D["Retired：逻辑退役"]
    C --> D
    C --> E["Pool-idle：已安全归池"]
    D --> E
    D --> F["Released：底层 backing 已释放"]
    E --> A
    E --> F
    B --> U["Unknown：观测不足"]
    C --> U
    D --> U
    E --> U
```

有些从未进入 GPU 命令的分配可直接成为 Pool-idle，例如落败的 exact 插入。记录时保留 `recording → submitted → completed` 的独立使用轴和 `retired → last_ref → returned → reclaimed` 的回收轴，列表仍可重提交时以其录制代次判定安全性。 [插入竞争 `ExactStore`](../../crates/victory-gpu/src/shadow.rs#L10142) · [列表复位 `HostList::reset`](../../crates/victory-gpu/src/host.rs#L11925) · [退役工作者 `bury_pool/bury`](../../crates/victory-gpu/src/host.rs#L1136)


## 3. 当前所有者账本

单位为字节。表中 **U = Unknown**，适用于数值列的每个单元格，包括无法归属的字节数。**—** 表示该容器没有对应的独立所有权项。若一个 backing 转交退役容器或池，主账只转移状态与当前保留者，创建者字段仍可用于按来源复盘。列表借用行只计引用边，列表自身分配单列。

| 所有者 / 管理容器 | 当前持有数 | Active | List-held | Retired | Pool-idle | 可确认总分配容量 | 无法归属字节 | 源码核算入口 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: | --- |
| Guest 内存 backing 与资源映射 | U | U | U | U | U | U | U | 原始 section/私有页和别名映射分开。 [`Shadow::placed`](../../crates/victory-gpu/src/shadow.rs#L5884) · [地址区间统计 `procmem`](../../crates/victory-gpu/src/procmem.rs#L220) |
| Host Texture、颜色或平面 twin | U | U | U | U | — | U | U | 按 native desc 查询。reserved、alias 另接物理 heap。 [`host_bytes`](../../crates/victory-gpu/src/resource.rs#L4912) · [`twin_texture`](../../crates/victory-gpu/src/resource.rs#L643) |
| `PLACED_TEXTURES` Guest 包装与索引 | U | U | U | U | — | U | U | 地图项计数可得，包装、树节点、元数据的字节未独立公开。Host Texture 另计。 [`placed_textures`](../../crates/victory-gpu/src/resource.rs#L5027) · [`texture_at`](../../crates/victory-gpu/src/resource.rs#L5968) |
| 纹理 heap / tile / alias 分配器 | U | U | U | U | U | U | U | 按物理块容量和片段状态，覆盖上方纹理 backing 的 pooled 部分。 [`pool::memory`](../../crates/victory-gpu/src/pool.rs#L740) · [`tiles::take`](../../crates/victory-gpu/src/tiles.rs#L164) · [`alias_rt::allocated_bytes`](../../crates/victory-gpu/src/alias_rt.rs#L53) |
| 普通注册 Buffer Mirror，`BUFFERS.Entry.shadow` | U | U | U | U | — | U | U | Guest 注册范围、镜像逻辑长度和 backing 容量分开。 [`register/unregister`](../../crates/victory-gpu/src/shadow.rs#L8655) · [`lookup_buffer`](../../crates/victory-gpu/src/shadow.rs#L8970) |
| Loose Buffer Mirror，`LOOSE` / `TAKEN_OVER` | U | U | U | U | — | U | U | Shadow 去重后，逐 side 核算并登记旧窗代次。 [`loose/made_window`](../../crates/victory-gpu/src/shadow.rs#L9527) · [`let_go_taken_over`](../../crates/victory-gpu/src/shadow.rs#L9359) |
| 独立视图镜像与回收池，`EXACT` | U | U | U | U | U | U | U | live map、quarantine、ready 各计一份。 [`ExactPool`](../../crates/victory-gpu/src/shadow.rs#L9820) · [`ExactStore::snapshot`](../../crates/victory-gpu/src/shadow.rs#L10182) |
| Upload Buffer，列表 scratch / pooled upload / send / bounce | U | U | U | U | U | U | U | backing 类别和 bucket/请求宽度分开，按父块去重。 [`give_chunks_to`](../../crates/victory-gpu/src/host.rs#L3958) · [`give_uploads`](../../crates/victory-gpu/src/host.rs#L4071) · [`send::memory`](../../crates/victory-gpu/src/host/send.rs#L541) · [`upq::give_back`](../../crates/victory-gpu/src/host/upq.rs#L181) |
| 低地址 CPU Upload，`upload::Upload` | U | U | U | U | U | U | U | VA 预留、页提交和 heap 回退分别计。 [`reserve_space`](../../crates/victory-gpu/src/upload.rs#L192) · [`Upload::new/drop`](../../crates/victory-gpu/src/upload.rs#L297) |
| 纹理 Staging map、`STAGING` 块与 detile 中间件 | U | U | U | U | U | U | U | footprint payload、分配片段、空闲块与 GPU 线性中间件分列。 [`texture::staging`](../../crates/victory-gpu/src/texture.rs#L3173) · [`StagingPiece::drop`](../../crates/victory-gpu/src/pool.rs#L852) · [`SPARE_LINEAR`](../../crates/victory-gpu/src/texture.rs#L123) |
| 镜像 CPU Snapshot，持有快照 / `SnapshotPool` | U | U | U | U | U | U | U | 已使用长度与 `Vec::capacity` 分开。 [`SnapshotPool`](../../crates/victory-gpu/src/shadow.rs#L2161) · [`shadow::memory`](../../crates/victory-gpu/src/shadow.rs#L5671) |
| 命令列表、allocator、prelude 自身 | U | U | U | U | U | U | U | 列表对象数可采，私有驱动 backing 无独立容量接口。 [`HostList`](../../crates/victory-gpu/src/host.rs#L2571) · [创建计数](../../crates/victory-gpu/src/host.rs#L8264) · [`trim_idle`](../../crates/victory-gpu/src/list.rs#L372) |
| 列表借用的纹理、镜像、描述符与提交对象 | U | — | U | U | — | — | U | 容器本身的开销与引用目标分开。独家保活容量按底层分配去重。 [`Deferred`](../../crates/victory-gpu/src/host.rs#L4845) · [`Flight`](../../crates/victory-gpu/src/host.rs#L6051) · [`HostList::hold/keep`](../../crates/victory-gpu/src/host.rs#L13350) |
| 通用退役容器，`RETIRED` / `BuryPool` / `REPLACED` | U | — | — | U | — | U | U | 队列条目可包装多个对象或重复引用，按实际 backing 计。池隔离、resting 另在各池记。 [`retire`](../../crates/victory-gpu/src/host.rs#L1085) · [`bury`](../../crates/victory-gpu/src/host.rs#L1164) · [`REPLACED`](../../crates/victory-gpu/src/resource.rs#L1616) |

## 4. 字节来源、保留链与误差

### 4.1 Host Texture、Guest backing 与包装

- **Committed／普通 HostTexture。** 用完整 native `GetDesc()` 的 `GetResourceAllocationInfo(...).SizeInBytes` 和 alignment。需要实际 format、mip、array 或 3D 深度、sample count、flags、layout 与设备决定的对齐。宽×高×Bpp 只有在限定格式与子资源时才是 texel payload。D3D12 layout 查询是资源分配要求，可覆盖对齐和布局，不能替代驱动私有元数据、heap 总量或物理驻留测量。父块容量与子纹理 SizeInBytes 交叠。 [`host_bytes/HostTexture::new`](../../crates/victory-gpu/src/resource.rs#L4912) · [实际 placed 片段 `pool::texture`](../../crates/victory-gpu/src/pool.rs#L1222)
- **Tiled、alias、twin。** Tiled 和 aliased RT wrapper 增对象数、记零字节，分别取 tile heap 容量、已分配页及 alias backing 区间。`tiles::given_total` 是已给出的 tile 字节。物理容量还要包括空闲页所在 heap。depth/color 与 plane twin 经 `HostTexture::new` 计入；历史 twin census 是重复视角。驱动 D3D12 引用可能活过 Rust 包装计数，池片段以最后 COM 回调为准。 [`new_aliased_rt/new_tiled/Drop`](../../crates/victory-gpu/src/resource.rs#L4953) · [`twin_texture`](../../crates/victory-gpu/src/resource.rs#L643) · [`given_total/take`](../../crates/victory-gpu/src/tiles.rs#L135) · [`alias_rt::allocated_bytes`](../../crates/victory-gpu/src/alias_rt.rs#L53) · [`pool::release`](../../crates/victory-gpu/src/pool.rs#L989)
- **长期包装与实际 backing。** `texture_at` 将地址和规范化描述命中的包装保留整次运行，默认去除两个 filler 字。包装下的 `host.made` 可独立淘汰并重建；mip 需求变化把旧 `Made` 放进 `REPLACED`，旧 descriptor 或列表可继续持有。被淘汰但包装仍在的条目只记包装元数据。普通真实 Guest Resource 的 Drop 清理对应所有权。历史包装数与 HostTexture 数无需一一对应。 [`PLACED_TEXTURES`](../../crates/victory-gpu/src/resource.rs#L5721) · [`texture_at`](../../crates/victory-gpu/src/resource.rs#L5968) · [`want_level`](../../crates/victory-gpu/src/resource.rs#L1629) · [`let_go_idle`](../../crates/victory-gpu/src/resource.rs#L3413) · [`Resource::drop`](../../crates/victory-gpu/src/resource.rs#L5501)
- **Guest 映射。** 账本分别记录 section reserve、提交的页、映射视图、独立私有缓冲和 backing offset。一个 section 的多段 VA view、原生 GPU 导入及 overlay/直通不能凭地址或 `Shadow.len` 新增容量。Guest 原始数据与独立 Mirror/纹理副本同时存在时，按不同 backing 分别记。 [`in_place_let_go` 说明](../../crates/victory-gpu/src/shadow.rs#L8674) · [`Shadow::placed`](../../crates/victory-gpu/src/shadow.rs#L5884) · [`procmem`](../../crates/victory-gpu/src/procmem.rs#L220)


### 4.2 普通注册、Loose 与独立 Exact Mirror

| 类型 | 计算方法 | 持有链与误差 |
| --- | --- | --- |
| 普通注册 | Guest 逻辑长度为 `entry.end - start`，宿主请求容量向上对齐 64 KiB。使用实际 buffer `GetDesc().Width`、分配信息或 placed 的 `Piece.len`；CPU 私有/映射 side 用各自实际提交或 section 容量。以 `Shadow.id` 连到每个 backing。 | `BUFFERS → Entry.shadow → Arc<Shadow> → buffer + 可选 CardCpu`。首次命中时惰性创建，可直通、单侧、BAR 映射或双侧。注册项可在无近期使用时长期持有已创建的 backing。Guest unregister 切断表边，仍可有列表或 slot 引用。注册持有有复用价值，实际冷占用、需不需要卸载均为 Unknown。 [`lookup_buffer`](../../crates/victory-gpu/src/shadow.rs#L8970) · [`buffer_sides`](../../crates/victory-gpu/src/shadow.rs#L236) · [`unregister`](../../crates/victory-gpu/src/shadow.rs#L8660) |
| Loose | 取每个唯一 `Shadow.id` 的 `len` 得窗口长度，再列每个 backing 的实际容量。Guest 地址覆盖用区间并集；复制页、逻辑窗总长和容量是三列。 | `LOOSE → Arc<Shadow>`，可能有多个键，同一 Shadow 只记一次。slot 持有 COM，列表、遍历和刷新可能持有 Arc。空闲门槛同时检查时间、帧和额外引用。旧窗被新窗接替时，`TAKEN_OVER` 还可持有旧代次。直通窗可能留在 `LOOSE` 的聚合，但从 Shadow `LIVE` 扣除；按逻辑长度直接相减会混合这两种覆盖范围。 [`let_go_idle/memory`](../../crates/victory-gpu/src/shadow.rs#L5601) · [`let_go_taken_over`](../../crates/victory-gpu/src/shadow.rs#L9359) · [`loose/made_window`](../../crates/victory-gpu/src/shadow.rs#L9588) · [`Shadow::placed`](../../crates/victory-gpu/src/shadow.rs#L5884) |
| Exact 独立视图与回收池 | 活跃对象保留请求长度，buffer 容量查实际宽度；启用池时按 `exact_bucket` 申请，关闭时用 256 B 对齐的请求。`pool.bytes` 为 quarantine 与 ready 的 bucket 之和，是分配容量代理；`snapshot()` 给活跃 map 计数、隔离计数和池总 bucket bytes，隔离与 ready 字节需要分别扫各自 bucket 元数据。 | 独立视图查表复用。map 达到扫描门槛才按空闲帧与 Arc/COM 引用条件淘汰，门槛 256 项用于触发扫描。退役时采提交进度，隔离至少 2 帧且需完成对应提交，之后才可领用。默认 pool cap 依宿主内存分 64/256/320 MiB，只用于 quarantine + ready。压力 sweep 丢 ready，有未过期隔离时继续保留；超池预算的对象进入通用退役。 [`exact_bucket/ExactPool`](../../crates/victory-gpu/src/shadow.rs#L9761) · [`ExactStore` 淘汰](../../crates/victory-gpu/src/shadow.rs#L9990) · [`ExactStore::snapshot/trim_exact_pool`](../../crates/victory-gpu/src/shadow.rs#L10169) |
| CPU 辅助副本 | `Vec::capacity() × size_of::<T>()` 是可用容量，另列已用长度；跟踪页戳、memo、hash、per-shadow 保留快照、全局快照池及两侧复制。allocator 元数据与页驻留另计。 | `CardCpu` 可为 shared、私有页或映射。Guest 数据、CPU 侧与 DEFAULT side 可同时存在；每份独立 backing 各记一次。`Shadow::new` 的 `LIVE` 只记逻辑覆盖和实例数，创建/Drop 间的副本数与底层承诺字节不同，释放后 COM 还可由 slot 等持有。空闲快照池用容量统计，并可随压力回收。 [`CardCpu/buffer_sides`](../../crates/victory-gpu/src/shadow.rs#L163) · [`Shadow::new/Drop`](../../crates/victory-gpu/src/shadow.rs#L5960) · [`Drop` 实现](../../crates/victory-gpu/src/shadow.rs#L5154) · [`SnapshotPool::sweep`](../../crates/victory-gpu/src/shadow.rs#L2193) |

### 4.3 Upload、Staging、列表与回收

- **Upload。** `Host::upload_buffer` 等入口返回映射的 D3D12 resource。按实际 Width/放置片段与父块容量核算；已录制的每次拷贝字节是流量。列表普通 scratch、shared scratch 和专用上传分别持有。`Deferred::hold_upload` 计数覆盖一条独立路径，pool upload 另经 `Deferred.pooled`。列表 Reset/drop 后转对应的 spare，`VICTORY_UPLOAD_POOL_MB` 是两个类型各自的闲置上限，默认 small host 128 MiB/类。Send scratch 和 COPY bounce 由 CardPlan 等保活，`card_done` 路径才可归还，bounce 依 DIRECT 完成且受前序 COPY fence 约束。CPU `upload::Upload` 低 VA arena 或 heap 的 reserve、commit 与实际池存量独立核算。 [`upload_buffer`](../../crates/victory-gpu/src/host.rs#L15607) · [`upload_pool_most`](../../crates/victory-gpu/src/host.rs#L4055) · [`Deferred::hold_upload/clear`](../../crates/victory-gpu/src/host.rs#L4965) · [`Host::card_done`](../../crates/victory-gpu/src/host.rs#L9191) · [`upq::send/give_back`](../../crates/victory-gpu/src/host/upq.rs#L157) · [`Upload::new/drop`](../../crates/victory-gpu/src/upload.rs#L297)
- **纹理 Staging。** `texture::staging` 用实际拷贝子资源的 `GetCopyableFootprints` 总字节，GPU detile 源改用 `raw.bytes`。`STAGED` 记上传 footprint，包含该布局的 padding；未计所有上游、池内空洞、GPU detile linear 或额外元数据。Staging map 按纹理版本持有，列表可继续保活。子片段 drop 后先入 `Pool.resting`，成熟才进 free ranges；全空块满足池 trim 条件才解除块保留。`Vec::len()` 或纹理地图项数无法给出独家 List-held 字节。 [`texture::staging`](../../crates/victory-gpu/src/texture.rs#L3173) · [`texture::memory/let_go_staging`](../../crates/victory-gpu/src/texture.rs#L869) · [`StagingPiece::drop`](../../crates/victory-gpu/src/pool.rs#L852) · [`Pool::reclaim`](../../crates/victory-gpu/src/pool.rs#L486)
- **列表、提交及持有。** `HostList` 与其 allocator、prelude、描述符堆和 Vec 容量单列。`Deferred` 保存资源、刷新、上传及通用保活，`Flight` 保存提交期间状态。已完成但可再提交的录制和等待 Reset 的列表仍能持有引用。`Deferred::clear` 释放引用并保留部分容器容量。`LISTS[2]` 累加创建调用期间的整个进程 Private Bytes 差量，与列表驱动容量无一一映射，历史甚至为负。 [`HostList/Deferred`](../../crates/victory-gpu/src/host.rs#L2571) · [`Flight`](../../crates/victory-gpu/src/host.rs#L6051) · [列表创建采样](../../crates/victory-gpu/src/host.rs#L8264) · [`reset/clear`](../../crates/victory-gpu/src/host.rs#L11925) · [`Deferred::clear`](../../crates/victory-gpu/src/host.rs#L4980)
- **通用退役。** `retire/retire_resource` 按提交水位入分片，`bury` 按 `finished - bury_lag` 扫可处理对象，默认 limited RAM 为 16、其余 64 个提交编号单位。部分批次转后台 `BuryPool`。逻辑退役、完成后达到滞后门槛、出队、最后引用和底层释放为不同时间；退役条目可为擦除类型的 Box，没有逐 backing 字节。`REPLACED`、Exact quarantine、UAV retire、块 resting 具备各自的条件与容器，作为不同保留者记录。仅凭全局 `FINISHED` 或任一计数器下降无法定位未释放字节。 [`retire/retire_resource`](../../crates/victory-gpu/src/host.rs#L1085) · [`bury_lag/bury_pool/bury`](../../crates/victory-gpu/src/host.rs#L1123) · [`uav_pool` 调用](../../crates/victory-gpu/src/host.rs#L1164) · [`want_level`](../../crates/victory-gpu/src/resource.rs#L1669)


## 5. 历史字节对照与可复算的所有者数据

历史目录为 `D:\Temp\arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3`，PID 39424，以下日志时间为原文 UTC。Python 离线复算 `memory-qpc.jsonl` 的 164 条同 PID、同进程创建 FILETIME 记录，首末 QPC bracket 相距 169.787 秒。该窗口内 Private Bytes 最大 **24,092,377,088 B（22,976.281 MiB）**，系统可用物理内存最小 **3,297,280 B（3.145 MiB）**，对应第 161 与第 95 条样本，时间相隔约 68.6 秒。外部工作集最大 4,598.125 MiB、系统提交最大 60,985.953 MiB，均独立记账。 [原始外部内存样本](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/memory-qpc.jsonl) · [原始进程退出记录](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/process-exit.json)

同一运行继续到 12:29:14.535Z。扫描完整宿主日志，90 条 `copystat: memory:` 和 89 条 `procmem: process memory:` 中，两个系列的最大已记录 Private Bytes 均为 **26,755 MiB**，分别出现在第 39,505 与 39,650 行。后者日志打印时间还包含地址扫描耗时。此前的 22,976 MiB 保留其外采窗口定义。稀疏采样无法测出整次运行的瞬时上界。 [宿主统计峰值](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39505) · [VA census](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39650) · [`procmem::log`](../../crates/victory-gpu/src/procmem.rs#L217)

下表以日志的 MiB 口径呈现，占用列的数字按日志显示精度。`copystat::log_memory` 将多数值除以 2²⁰ 后四舍五入打印，`pool::memory` 将块字节右移 20 位再打印。日志束间隔从毫秒到数十毫秒，各计数和 census 没有单一原子采样边界。本表不能跨行相加得到总量。 [`log_memory`](../../crates/victory-gpu/src/copystat.rs#L1083) · [`pool::memory`](../../crates/victory-gpu/src/pool.rs#L740)

| 所有者或计数口径 | 12:26:21.36Z 附近 | 12:28:58.80Z 附近 | 可确认的含义 |
| --- | --- | --- | --- |
| HostTexture wrapper 及估算容量 | 48,252 / 3,955 MiB | 45,926 / 3,802 MiB | 以 active + 历史保活 wrapper 的 `HOST_TEXTURES` 计数为口径，含有独立 native 分配的 twin；alias 和 tiled 的实际 backing 另外核算。 |
| 按地址创建的 Guest 纹理包装 | 59,317 项 | 61,093 项 | `PLACED_TEXTURES` 条目；其元数据容量和各条是否仍有 host backing 为 Unknown。 |
| Texture / texture staging 父块 | 2,624 / 192 MiB | 2,624 / 192 MiB | 块大小计数，包含其覆盖的子分配与空余区间。标准和小纹理块总量有覆盖，细粒度统计日志未启用，空闲区间字节和整块可回收字节均 Unknown。 |
| 全部 Shadow 拷贝 | 6,637 / 5,392 MiB | 6,089 / 4,210 MiB | 非直通 Shadow 的逻辑覆盖长度，包括还被额外引用的对象；不包括独立 idle/quarantine backing 以及每个镜像的第二 side 容量。 |
| Loose 当前窗 | 2,808 / 4,606 MiB | 2,105 / 3,424 MiB | 按 Shadow 去重的窗口逻辑长度。独立 placement 报告的 16 个采样均为零直通。以上述两个窗口无直通且采样对齐为条件，Shadow 总数扣除 Loose 约余 3,829 / 786 MiB 和 3,984 / 786 MiB；余项可包含普通注册、exact、已脱表及仍获引用对象，不能归给普通注册。 |
| Loose 当前窗使用代理 | 卡侧 2,042 / 2,688 MiB，PC 侧 766 / 1,918 MiB，均零 idle | 卡侧 1,711 / 2,291 MiB，PC 侧 394 / 1,133 MiB，均零 idle | “in use” 包含近期请求或 Arc/COM 保活；“卡侧”按 `card.is_some()` 或 `mapped`，未证明实际 DXGI 驻留；双侧也只记一份逻辑长度。 |
| Loose 的引用代理和重叠覆盖 | COM 2,551 / 3,738 MiB；Arc 2,602 / 3,800 MiB；Guest 覆盖并集 2,787 MiB | COM 2,099 / 3,418 MiB；Arc 2,097 / 3,410 MiB；Guest 覆盖并集 2,386 MiB | 双方引用重叠，`COM > 1` 与 `Arc > 1` 只是 slot、list 或遍历等保活代理。窗口逻辑长度超出 Guest 并集约 **1,819 / 1,038 MiB**，表明同一 Guest 地址区域受多个窗口覆盖。无法确定每一重叠字节是否实际复制、是否独立驻留或属于同一 backing。 |
| 当前纹理 staging | 165 / 68 MiB，map 165 项 | 120 / 55 MiB，map 118 项 | 上传 footprint。map 缺口为对象计数差，缺少身份、字节与其他引用，不能直接归给 List-held。 |
| HostList 及 scratch | 830 lists；165 chunks / 98 MiB，其中 spare 60 / 38 MiB | 1,058 lists；143 chunks / 100 MiB，其中 spare 40 / 36 MiB | scratch spare 为已采到的 Pool-idle 子集。扣去后约 60/64 MiB 为非 spare scratch，不能全归 List-held。单独 `hold_upload` 计数此两点均 0，只代表该入口。 |
| 空闲 Snapshot 和 send | Snapshot 0；send 查独立 sweep | Snapshot 0；send spare 128 MiB | Snapshot idle 90 个日志样本均为 0。send 独立 sweep 共 179 样本，140 次报 128 MiB，可见重复保留的池容量，单块年龄 Unknown。`needed_at_once` 与 `made so far` 分别为区间峰值、累计量。 |
| Exact quarantine/ready、通用退役及列表独家持有 | Unknown | Unknown | 日志无逐 backing 状态，未找到本次运行中的 exact 池容量分拆。 |

[峰值附近诊断束](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39498) · [后段诊断束](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48509) · [直通计数](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39371) · [send 末段采样](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48571) · [`windows_by_use`](../../crates/victory-gpu/src/shadow.rs#L1366) · [`window_use`](../../crates/victory-gpu/src/shadow.rs#L5564) · [`window_cover`](../../crates/victory-gpu/src/shadow.rs#L9393)

后段还有两类保留线索。纹理 census 报告 **142 MiB** 的 depth twin，为总体 HostTexture 的重复视角。按每四项取一的未映射 placed 纹理诊断报告约 **154 MiB** 的无当前引用、闲置 30 秒以上副本，是采样外推且受 sweep 条件制约。累计已有 **7 个 / 448 MiB** 空纹理块被释放，额度与当前空闲块字节不同。 [实测诊断束](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48507) · [twin 统计](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48519) · [`unmapped_holders`](../../crates/victory-gpu/src/resource.rs#L4672) · [`Pool::reclaim`](../../crates/victory-gpu/src/pool.rs#L486)

沿用上一轮基于原始 QPC 的复算。逻辑帧 `25242` 中，同线程 31 条无显式帧 ID 的 `refreshes of copies` 裁剪后并集 **599.571 ms**，最长 **512.205 ms**，另有 5 条带显式 ID 的并集 **1.102 ms**。这些是 wall time，且前一组只具同线程关联。内核 ETL 缺失，缺页、I/O、调度等待、复制 CPU 时间与上述字节增减的依赖关系均为 **Unknown**。 [原始帧和分组](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/analysis/timeline-evidence.json) · [上一轮复算](resource-lifecycle-memory-audit.md) · [`Host::refresh_front_spans`](../../crates/victory-gpu/src/host.rs#L14684)


## 6. 重复副本检查和当前覆盖缺口

| 复核项目 | 能核算的口径 | 仍为 Unknown |
| --- | --- | --- |
| Guest、Mirror、设备端与 CPU side | 独立 backing 分记。一个 Guest 区间可有多份 Mirror，也可能只有直通、没有额外 host 拷贝。逻辑覆盖差、复制页累计与真实分配要各自保存。 [`buffer_sides`](../../crates/victory-gpu/src/shadow.rs#L236) · [`Shadow::placed`](../../crates/victory-gpu/src/shadow.rs#L5884) | 各 side 的 live 容量、已触碰页、同内容字节和复制必要性。 |
| 同一 Host Texture、heap、tile 或共享 section | 对 backing/offset 区间取并集，父块与已计子分配不再叠加。reserved wrapper、alias 和 twin 均记录关系。 [`Pool::taken`](../../crates/victory-gpu/src/pool.rs#L449) · [`new_aliased_rt/new_tiled`](../../crates/victory-gpu/src/resource.rs#L4953) | heap 粒度驻留、内部分配器/驱动元数据与 alias 生命周期的实时重合。 |
| 多列表、描述符与退役引用 | 用同一 backing ID 将多个保活边折叠。只有唯一持有者解除能够促成下阶段回收时，标记其独家保留。 [`Deferred::clear`](../../crates/victory-gpu/src/host.rs#L4980) · [`window_use`](../../crates/victory-gpu/src/shadow.rs#L5564) | 各列表代次唯一保留字节，已过 fence 但仍可重提交、仍有 descriptor 或尚未 drop 的积压明细。 |
| CPU 分配器、PSO、驱动和 OS | 控制台地址与宿主地址的 VA census、Rust heap 计数与驱动占用作为并行视角。私有提交、Working Set、系统 Commit 与 DXGI local/non-local 分列。 [`copystat::log_memory`](../../crates/victory-gpu/src/copystat.rs#L1332) · [`procmem::log`](../../crates/victory-gpu/src/procmem.rs#L217) · [`residency` placement 报告](../../crates/victory-gpu/src/residency.rs#L668) | 驱动私有和匿名分配归因。`named/unnamed` 是采样启发式，不能用 Private Bytes 减去资源估算得到其他所有者的真实占用。 |
| 退役与池互转 | 逐 backing 区分队列等待、eligible、drop、池休整、已可复用与整块释放。Local cap、spare cap 和 pool defaults 都是政策条件。 [`bury`](../../crates/victory-gpu/src/host.rs#L1164) · [`ExactPool::graduate`](../../crates/victory-gpu/src/shadow.rs#L9837) · [`Pool::reclaim`](../../crates/victory-gpu/src/pool.rs#L486) | 当前 Retired、Pool-idle 总量、年龄分布、分配失败前 headroom 与可立即释放的物理量。 |

长期保留链中，普通注册镜像和地址纹理包装由正常功能需求维持，前者保证已注册内容可继续复用，后者让视图能继续用稳定包装。列表等待 reset、尚可重提交和按队列等待完成都能保护正确性。长期引用是否值得保留，需要最近使用、最后引用、释放代价和重建命中率的联合证据。历史 send 池多次为 128 MiB，足以证明当时保留了稳定规模的可复用容量，但不足以评价热度或判断它是不是机器内存压力主因。 [`lookup_buffer`](../../crates/victory-gpu/src/shadow.rs#L8970) · [`PLACED_TEXTURES`](../../crates/victory-gpu/src/resource.rs#L5721) · [`HostList::reset`](../../crates/victory-gpu/src/host.rs#L11925) · [`send::give_back`](../../crates/victory-gpu/src/host/send.rs#L578)

## 7. 后续采样的最小指标

这是账本的数据契约，采样仍需另行授权。每次快照至少需要下列字段。

1. **采样身份与覆盖。** session、PID、进程创建时间、可执行文件 SHA-256、源版本、QPC 频率与起止 bracket、序列区间、各源缺失或丢失条目。跨进程、跨队列按同一时轴和身份连接。声明各计数是累计量、快照、区间峰值或按间隔估算。 [历史实采身份字段](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/analysis/timeline-evidence.json) · [计数读取点 `log_memory`](../../crates/victory-gpu/src/copystat.rs#L1083)
2. **分配身份与容量。** backing ID、代次、domain、创建和当前所有者、heap/section 区间、已提交/已预留容量、alloc desc/请求宽度、逻辑字节、元数据、当前物理驻留的证据类型。关联 Guest resource+代次、texture serial、Shadow ID、CPU/GPU side、tile/alias 父块；未知容量时保留对象计数。 [`HostTexture::new`](../../crates/victory-gpu/src/resource.rs#L4929) · [`Shadow::new`](../../crates/victory-gpu/src/shadow.rs#L5960) · [`Pool::taken`](../../crates/victory-gpu/src/pool.rs#L449)
3. **状态转换与保留引用。** register/unregister、最后一次引用或可证实使用、retain/release 容器类型、list ID 与 recording generation、submission occurrence、queue/fence ID/value、完成水位、retire/eligible/dequeue/last COM/drop/return/reclaim 时间。已有 list ID 和 epoch 能作为关联起点。单列完成到 drop、drop 到可复用、可复用到整块释放的字节龄分布。 [`HostList::reset`](../../crates/victory-gpu/src/host.rs#L11925) · [`Flight`](../../crates/victory-gpu/src/host.rs#L6051) · [`bury`](../../crates/victory-gpu/src/host.rs#L1164) · [`Pool::release`](../../crates/victory-gpu/src/pool.rs#L989)
4. **池与压力。** 每池 busy、quarantine/resting、ready holes、whole free bytes、最旧保留时间、领取/命中/新分配/释放、容量限制与触发原因；同点捆绑 OS 可用物理、进程 Private Bytes/Working Set、系统 commit/限额、DXGI 两域 usage/budget。支持查看压力时真正可用的退让容量与缓存重建开销。 [`ExactPool`](../../crates/victory-gpu/src/shadow.rs#L9820) · [`Pool::census`](../../crates/victory-gpu/src/pool.rs#L524) · [`residency::pressured`](../../crates/victory-gpu/src/residency.rs#L347)
5. **用量和工作证据。** 每刷新批次和 owner 按 span 记录扫描区间、唯一页、dirty/reread、实际复制字节与等待拆分；按相关 QPC/fence 连接录制和执行证据。明确 `registered_only/recorded/submitted/completed/actual_read_unknown`。按同场景不同点位比较进入、稳态、切换和回收尾部。先用离线数据检验 alias 去重、池复用、快照漏记和字节守恒。 [`refresh_front_spans`](../../crates/victory-gpu/src/host.rs#L14684) · [`Shadow::refresh`](../../crates/victory-gpu/src/shadow.rs#L5899)

## 8. 判断

- **真正活跃使用。** 有效注册与近期被请求的资源在代码中可识别，真正被 GPU 使用的当前对象和字节仍为 **Unknown**。历史 Loose “in use” 是注册、近期请求与保留代理；HostTexture “alive” 是包装存续。 [`windows_by_use`](../../crates/victory-gpu/src/shadow.rs#L1366) · [`HostTexture::drop`](../../crates/victory-gpu/src/resource.rs#L5011)
- **只是被引用或等待回收。** 结构上可确定包括列表引用、待 Reset 的资源、被取代的纹理和 loose 旧窗、Exact quarantine、通用 retire 和等待成熟的块片段；当前独家 List-held/Retired 字节均为 **Unknown**。 [`Deferred`](../../crates/victory-gpu/src/host.rs#L4845) · [`REPLACED`](../../crates/victory-gpu/src/resource.rs#L1616) · [`ExactPool::graduate`](../../crates/victory-gpu/src/shadow.rs#L9837) · [`Pool::give/reclaim`](../../crates/victory-gpu/src/pool.rs#L476)
- **空闲池保留。** 历史反复测到 send spare 128 MiB，后段样本的列表 scratch spare 为 36 MiB。源码还存在 exact ready、snapshot idle、upload spare、detile linear 和块/列表池。当前各池字节、可释放整块及单块年龄为 **Unknown**。 [历史 send](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48571) · [历史 scratch](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L48518) · [`UPLOAD_SPARE`](../../crates/victory-gpu/src/host.rs#L4046) · [`SPARE_LINEAR`](../../crates/victory-gpu/src/texture.rs#L123)
- **主要来源与排名。** 目前无法判定。历史较大可见项是 Loose 和 Host Texture，但它们以逻辑长度和 native 分配需求两种口径计量，部分与块统计重叠。普通注册镜像的两侧容量、长期包装、GPU 引用与退役尾部、驱动及未分类内存缺少同点归属，现有证据不支持确定进程内存压力的主因。 [历史诊断束](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39505) · [进程 VA census](D:/Temp/arctory-init-run-54bc60e4fe6d473699b1d43f0e6df7e3/victory.log#L39650)
- **全局预算可做初步设计。** 现有证据足以定义按 CPU 私有提交、共享 backing、DXGI local/non-local 分域的预算模型。模型先区分不可抢占的有效及在途字节、符合条件的 ready 容量、不可单独退让的碎片、以及未归属保留额，再联合物理及 commit headroom。可以沿用现有分域准入与稀疏快照证据设计接口。硬阈值、各 owner 配额、淘汰排序与收益均待同点字节和重建成本验证。本轮未改变任何策略。 [现有主机压力](../../crates/victory-gpu/src/residency.rs#L347) · [分类 sweep](../../crates/victory-gpu/src/host.rs#L996) · [纹理动态 cap](../../crates/victory-gpu/src/resource.rs#L2596)

