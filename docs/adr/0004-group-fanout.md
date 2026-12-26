# ADR 0004:群聊扩散模型

- 状态:已采纳。以 `docs/group-fanout.md` 为准,本文只记录决策与证据。
- 日期:2026-12

## 背景

群消息要送达所有成员。核心矛盾是写放大:架构文档 NFR 要求单机 ≥ 2 万条/s 持久化写入,500 人群下若每条消息给每个成员写一份,有效写入需求达 1000 万行/s(`docs/group-fanout.md` §2)。同时要保持会话内 seq 严格连续,供客户端检测缺口。

## 考虑的选项

**A. 写扩散存储(每成员一个收件箱)**
- 优点:离线拉取只读自己的收件箱,一次查询;未读数直接 count。
- 缺点:单条消息写放大为 N;每成员一个 seq,要维护 N 个计数器,"会话内严格连续 seq"难保持;撤回、编辑要改 N 份。

**B. 读扩散存储(群时间线只写一份)**
- 优点:写放大为 1,与群大小无关;每群一个 seq,正是协议定义的唯一顺序依据;撤回改 1 份;未读数 = `max_seq - read_seq`,O(1)。
- 缺点:用户上线时要对每个有更新的会话做一次范围查询;热点群的读集中在同一分区。

**C. 混合(采纳):存储读扩散 + 在线推送写扩散 + 大群降级为通知**
- 在线推送不落库,只是内存队列写入,成本低,且省去"通知→再拉取"一次往返。
- 成员数超过 `big_group_threshold`(默认 1000)时,只给其他成员发约 30 字节的 `SeqNotify{conv_id, max_seq}`,由客户端自行 `SyncReq`;发送者的其他端仍收完整消息。

## 决策

采用 C。代码:`im-server/src/core/service.rs` 的 `fanout`(`big_group_threshold` 默认 1000)、`im-server/src/core/store.rs`、`im-server/src/core/pg.rs`。

- 存储:每条群消息一份,键为 `(conv_id="g:{group_id}", seq)`。
- seq:`MessageStore::append` 原子完成"去重 + 分配 seq + 落库";PG 实现对 `im.conversation` 行 `SELECT ... FOR UPDATE` 串行化同会话写入,seq = `max_seq + 1`,事务回滚时 seq 一并回滚,所以无空洞。
- 去重:`(sender_uid, client_msg_id)` 唯一,数据库唯一约束兜底。
- 先落库后推送,推送失败不影响持久化结果;客户端靠 seq 缺口检测并 sync。

## 后果

正面:写放大恒为 1,红包事件消息也能用同一路径落库(`post_system`,`sender_uid=0`)。

负面与已知风险(均见 `docs/group-fanout.md` §2、§4、§5、§6):
- 同一会话的写入在 `FOR UPDATE` 处串行,热点群的单会话写吞吐受此限制;没有测过上限。
- 大群在线用户多一次往返,延迟上升;阈值 1000 是首版默认值,**未经压测回填**。
- 扇出目前是串行 `await` 每个成员的 `push_msg`;500~1000 人群扇出耗时没有实测,可能需要并行或专用扇出任务。
- 新成员默认可见历史(`local_seq=0` 的同步返回最近 N 条);限制可见性需要 `join_seq`,**未实现**。
- 在线判断以本节点连接表为准,跨网关节点路由(presence + NATS)未做;因此多实例 im-server 的群推送未验证。
- 消息表未做月度分区。
- 群主撤回他人消息未实现,只有发送者能撤回(`docs/e2e-report.md` §7.4)。

## 证据

- `docs/e2e-report.md` §7.1 场景 6(32 项全部通过):群聊 seq/推送、多端同步、非群成员发消息返回 2003 且 sync 为空、重复 `client_msg_id` 不重复推送、两端并发同 id 只落一条、离线后上线 `SeqNotify` 与 `SyncReq` 拿到连续 seq。
- `docs/real-env-verification.md` §3(`im-server/tests/pg_store.rs`):8 线程 × 4 会话 × 800 条并发写,每会话 seq 连续无空洞,`conversation.max_seq` 与实际条数一致;同一 `client_msg_id` 并发打到 16 个会话,恰好 1 条落库;`msg_id` 冲突时事务整体回滚、seq 不被消耗。
- `docs/e2e-report.md` §7.1 场景 1:群红包事件在群会话里 5 条 CLAIMED + 1 条 FINISHED,无重复。
- **缺口**:大群降级为 `SeqNotify`、多实例、500 人群混合压测在容器环境均未验证(`docs/e2e-report.md` §7.4);没有任何扇出延迟或吞吐的实测数字。

## 若重做会怎么改

- 把 `join_seq` 放进成员表,一开始就支持历史可见性策略。
- 先做压测再定阈值与扇出并行度,而不是先写默认值。
- 把在线路由(presence)与扇出放在同一设计里考虑,避免后补跨节点推送。
- 对超大群考虑按分片并行扇出,或把扇出交给独立任务,不占用消息写入路径。
