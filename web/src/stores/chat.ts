import { defineStore } from 'pinia'
import { computed, ref } from 'vue'
import { useSessionStore } from './session'

export interface ChatMessage {
  role: 'user' | 'assistant' | 'error' | 'system'
  content: string
  timestamp: string
  /** Producing model in `provider/name` form (assistant messages only).
   *  Rendered as a "供应商·模型名" badge; undefined for user/error/system or
   *  legacy messages persisted before the badge feature. */
  model?: string
  /** 集群续行归属（2026-09-23）：实际执行任务的 worker 节点名（receive 帧
   *  source_node / 历史行 source_node 透传）。渲染「节点 X」徽章，与模型
   *  徽章并列——干活的是远端节点，写字的是主节点模型。缺省 = 非集群回复。 */
  sourceNode?: string
  /** T8 多模态：该消息附带的图片数（本地回显 + 历史映射 m.images.length）。 */
  imageCount?: number
  /** N5（2026-10-13 机会项）：本 turn 的交付物清单（present_files 工具登记，
   *  历史行 deliverables 透传）。渲染交付物卡片（「该看什么」产物指引，
   *  与 file_changes 变更映射并列不重叠）。缺省 = 无交付物/旧条目。 */
  deliverables?: DeliverableFile[]
  /** Work 时间线（2026-10-30 ChatPanel 长任务时间线改造）：本条 assistant
   *  消息对应的「中间轮叙述+工具调用」交错时间线。历史行 `"work"` 键透传
   *  （已完成任务）/ 实时摄取 flush 挂载（live 落地）。直答与旧条目缺省。 */
  work?: WorkTimeline
  /** M6（devtool-upgrade 阶段 7）：本条消息在后端 chat_log jsonl 里的行号
   *  （E3 rewind 的 message_index）。后端行经历史/重同步批次装载时编号——
   *  user/assistant 之外，后端也会落盘 system 行（busy 排队回执/compact
   *  注记，BUG-20261106-037），同样占一行。纯前端渲染的 error/system 消息
   *  无对应行，不带行号。watchdog replaceMessages 重建后不可信，置空诚实
   *  降级（菜单入口随之隐藏）。 */
  rowIndex?: number
  /** A1（2026-09-22 聊天切会话竞态）：本条消息在后端 chat_event_log 环里
   *  的会话内单调 seq。只有实时 receive 帧 / chat.sync 补拉路径产生
   *  （历史快照行不带 seq）。用于历史响应 last_seq 到达后剔除「先于
   *  快照渲染的重复 assistant 帧」。 */
  seq?: number
  /** 压缩注记徽标（2026-11-09 徽标化改造）：后端 jsonl 行 / receive 帧 /
   *  chat.sync 事件的 `note_kind` 透传。`"compaction"` = 已落盘的压缩注记
   *  （软预警/完成结果/stuck 停用），渲染为折叠小徽标；`"compaction_start"`
   *  = 进行中动画徽标（每次尝试必发、不落盘，成功/失败回执或 assistant
   *  回复到场即移除）。缺省 = 普通消息。 */
  noteKind?: string
  /** 帧占行真相（2026-11-11 行号锚漂移根修）：后端 receive 帧 / chat.sync
   *  事件的 `occupies` 透传。`true` = 本帧正文对应 jsonl 落盘行（占行号锚
   *  ——含 role="system" 的压缩完成注记/暂停恢复行）；`false` = 瞬态回执
   *  （⏳ busy 排队/⚡ 插话确认/slash 静态确认/维护 ⏳✓/⏳ 直派收据——
   *  不落盘，不占行号锚）；`undefined` = 旧规则（user/assistant 占行）。
   *  缺失该键的帧（旧网关/本地回显）按旧规则算，行为逐字节兼容。 */
  occupies?: boolean
  /** 内部注入行 kind 标记（2026-11-16 系统注入消息渲染成用户气泡 BUG；
   *  2026-11-21 msg_class A2 kind-aware）：后端 jsonl 行 / receive 帧的
   *  `system_notice` 透传——值 = system_notice_of 的 class 投影 kind slug
   *  （Notice 四族 events/loop/approval_continuation/merged + Instruction
   *  四族 goal_round/cron_tick/wal_resume/board_dispatch；旧章/旧行=永久
   *  兼容读）。role=user 的内部注入行渲染为 kind 徽标条而非用户气泡
   *  （A2 拍板 MUST：内部消息永不渲染成用户气泡）。缺省 = 真人消息/旧
   *  条目，用户气泡旧行为。 */
  systemNotice?: string
  /** 定时任务来源标记（同 BUG 同族收编）：后端 jsonl 历史行的
   *  `cron_job_id` 透传（后端早已有此键，前端此前从不消费）。cron tick
   *  行与 systemNotice 行共用同一徽标条渲染分支；新 cron 行同时带
   *  system_notice="cron_tick"（kind 徽标行形态），仅带此键的旧行保持
   *  ⏰ 定时任务兜底形态。缺省 = 非 cron 行。 */
  cronJobId?: string
  /** ②（2026-11-16 用户消息重复渲染修复）：发送链本地回显标记——此行
   *  是前端 sendValidated 先于后端落盘回执创建的乐观行，环里对应的
   *  user 行尚未认领（回声帧/补拉消费盖章 seq 后标记失活但不摘除，
   *  consumability 由 seq 缺席裁决）。历史批次行永不带此标记——sync
   *  回放消费面据此把「乐观回显」与「历史行」区分开，杜绝把历史区
   *  同文行误当消费候选。缺省 = 非乐观行。 */
  optimistic?: boolean
  /** 待送达标记（2027-01-01 半开连接吞消息修复）：sendRaw 返回 false
   *  （断线/认证窗口入队形态）时给乐观行打的诚实徽标——消息进了前端
   *  messageQueue，尚未到达服务器，重连 flush 后送达。生命周期跟行本身：
   *  认领盖章（seq 落行）或行被撤回即消失，无需独立清除。 */
  pendingDelivery?: boolean
}

/** N5：单条交付物（与后端 chat_log PresentedFile serde 字段对齐）。 */
export interface DeliverableFile {
  path: string
  title: string
  note: string
}

/** H1/H2（2026-09-05）：单条 todo（与后端 TodoItem serde snake_case 对齐）。 */
export interface TodoItem {
  content: string
  status: 'pending' | 'in_progress' | 'completed'
}

/** 2026-10-30 Work 时间线类型族：与后端 nemesis-agent work_timeline.rs 的
 *  serde 形态**逐字段镜像（snake_case 原样）**，不做 camel 转换——嵌套结构
 *  三路入口（历史行 work 键 / chat.work_current 活查询 / 实时事件摄取）
 *  统一原样透传，避免每路各写一份转换漂移。形状单一真相源 = 后端
 *  WorkToolRecord/WorkRound/WorkTimeline serde。 */
export interface WorkToolEntry {
  tool: string
  call_id: string
  /** 成败。running=true 时占位 false 不参考。 */
  ok: boolean
  duration_ms: number
  args_preview?: string
  result_preview?: string
  /** 仍在执行（Started 已收 Finished 未收）。落盘形态省略。 */
  running?: boolean
  /** 执行中输出尾窗（2026-11-08 ToolOutput 实时流；仅 running 条目携带，
   *  Finished 时清除——终态以 result_preview 为准，避免双文本打架）。 */
  live_tail?: string
  /** 节流窗累计输出字节（与 live_tail 同源）。 */
  live_total_bytes?: number
}

export interface WorkRoundEntry {
  /** 模型该轮过程叙述。空串 = 纯工具轮 / thinking-only 轮（叙述空）/
   *  插话注入注记轮（steer_note 有值，text/tools 皆空）。 */
  text: string
  /** 该轮思考链（后端 reasoning_content 归一形态；空/旧数据省略）。 */
  reasoning?: string
  tools: WorkToolEntry[]
  /** 插话注入注记（2026-11-21 用户反馈改版：注记进时间线过程流）——
   *  claim 时刻的注记轮（后端 WorkRecorder::record_steer_note 同形镜像），
   *  渲染在思考卡/工具行之前（注入发生在上一轮工具之后、下一轮输出
   *  之前）。旧数据/普通轮省略。 */
  steer_note?: string
  /** 插话专轮回应（2026-11-21 插话专轮批，后端 WorkRound.steer_response
   *  同形镜像）——插话阶段收口时模型给出的中间回应文本，记在注记轮上，
   *  渲染在注记行下方。瞬态 receive 帧与落盘 work 键两路同形。旧数据/
   *  普通轮省略。 */
  steer_response?: string
  /** message 工具中途回复（2026-12-07 接线批，后端 WorkRound.mid_reply
   *  同形镜像）——模型中途调 message 工具投递给用户的即时消息，独立
   *  回复轮（text/tools 皆空、本字段有值），时序锚 = 工具执行成功时刻。
   *  渲染绿色系段。旧数据/普通轮省略。 */
  mid_reply?: string
}

export interface WorkTimeline {
  started_at_ms: number
  ended_at_ms: number
  rounds: WorkRoundEntry[]
  /** 轮数超 MAX_WORK_ROUNDS 被截断。false 时字段省略。 */
  truncated?: boolean
}

export const useChatStore = defineStore('chat', () => {
  const messages = ref<ChatMessage[]>([])
  const input = ref('')
  // 皮肤结构引擎 fill-input 动作的聚焦信号（v2）：场景 chip 预填后
  // ChatPanel watch 此 nonce 聚焦输入框（皮肤包无 JS，聚焦只能宿主驱动）。
  const focusInputNonce = ref(0)
  // D-3（2026-09-23 多会话并行清账）：发送占用态**按会话隔离**的 busy 表。
  // 旧实现是全局布尔 `streaming`——工作流「对话生成」等嵌入面板与主聊天页
  // 共用一个布尔，异会话 turn 的 busy 泄漏进本视图（发送被静默吞掉、
  // 占位误渲染）；「保存工作流后对话仍绑【新建工作流】」的跨会话串扰把
  // 这条放大成日常路径（BUG 2026-09-23_workflow-agentgen-session-crosstalk）。
  // 真相源 = busyBySid[sid]；`streaming` 是「当前选中会话」的投影（writable
  // computed，读写都落到表里），存量调用方/测试零改动。
  const busyBySid = ref<Record<string, boolean>>({})

  function isBusy(sessionId: string | null): boolean {
    return !!sessionId && busyBySid.value[sessionId] === true
  }

  function setBusy(sessionId: string | null, v: boolean) {
    if (!sessionId) return
    busyBySid.value = { ...busyBySid.value, [sessionId]: v }
  }

  const streaming = computed({
    get() {
      return isBusy(useSessionStore().currentId)
    },
    set(v: boolean) {
      setBusy(useSessionStore().currentId, v)
    },
  })
  // （2026-12-10 会话列表实时状态显示）服务端忙/闲表——**显示层专用**，
  // 与发送闸 `busyBySid` 语义分离：busyBySid 是本端本地知识（本窗口发出的
  // turn 的发送闸），serverBusyBySid 是全局面（`session_busy` SSE 增量 +
  // `sessions.status` 快照重播种），覆盖其他窗口/刷新后存续 turn/后台入口
  // 触发的 web 会话 turn。按值合并幂等（重复 busy=false 无害——后端
  // release_session 防御性重复释放也会发 false）。会话删除随
  // dropSessionState 清表项。
  const serverBusyBySid = ref<Record<string, boolean>>({})
  // （BUG-20261211-015）事件到达序号：每次事件到达自增并按 sid 记最后
  // 到达序号；快照重播种携带「请求发送时刻」序号，最后到达序号更大的
  // 条目跳过覆盖——陈旧快照回包不得压过快照求值之后才到达的事件值
  // （否则「快照求值后 turn 收尾的 busy=false 事件先到、回包后到」会让
  // 空闲会话徽标永久卡忙，无下次翻转自愈）。残界（诚实声明）：SSE 帧
  // 比回包晚到但事件本身更早（传输乱序）时保留事件值，下轮翻转自愈
  // ——窗口远小于无守卫时的「整个回包 RTT」。
  const serverBusyEventAt = ref<Record<string, number>>({})
  const serverBusyEventSeq = ref<number>(0)

  function isServerBusy(sessionId: string | null): boolean {
    return !!sessionId && serverBusyBySid.value[sessionId] === true
  }

  function setServerBusy(sessionId: string | null, v: boolean) {
    if (!sessionId) return
    // 重复值也记到达（幂等事件仍是更新到达，序号只服务 seed 守卫）。
    serverBusyEventSeq.value += 1
    serverBusyEventAt.value = {
      ...serverBusyEventAt.value,
      [sessionId]: serverBusyEventSeq.value,
    }
    if (serverBusyBySid.value[sessionId] === v) return
    serverBusyBySid.value = { ...serverBusyBySid.value, [sessionId]: v }
  }

  /** 批量重播种（sessions.status 快照回包）：基线覆盖（resync 后断线
   *  窗口漏掉的翻转由快照纠正），但 `sentSeq` 之后才到达过事件的条目
   *  跳过——陈旧回包不得压过更新的事件值（BUG-20261211-015）。known
   *  sids 之外的陈旧表项不在此清理（会话删除走 dropSessionState）。 */
  function seedServerBusy(statuses: Record<string, boolean>, sentSeq?: number) {
    const next = { ...serverBusyBySid.value }
    for (const [sid, busy] of Object.entries(statuses)) {
      if (sentSeq !== undefined && (serverBusyEventAt.value[sid] ?? 0) > sentSeq) continue
      next[sid] = busy
    }
    serverBusyBySid.value = next
  }
  // H2：当前会话的 todo 清单（TodoPanel 渲染；会话切换时 reset 清空）。
  const todos = ref<TodoItem[]>([])
  // 2026-10-30 Work 时间线（ChatPanel 长任务时间线改造）：进行中 turn 的
  // 活时间线单一缓冲——取代旧 pendingToolEvents + pendingRoundTexts 两个
  // 平行缓冲。「叙述+工具按轮交错」的组织责任从渲染层移进摄取层（与后端
  // WorkRecorder 同一组分组规则），实时 push / chat.sync 补拉 /
  // chat.work_current 活查询三路共用同一摄取与同一 flush。会话过滤在
  // ChatPanel 帧入口完成（异会话帧不入缓冲，同旧纪律）；reset 清空。
  const pendingWork = ref<WorkTimeline | null>(null)
  // R575（BUG-20261106-005）：RoundText 幂等集。环回放（primeSeqBaseline /
  // watchdog 重灌的 replayToolsFromRing）与实时 WS 帧在 sync 在飞窗口内会
  // 双通道投递同一事件，RoundText 无 call_id 类天然幂等键（Started/Finished
  // 有），重复摄取 = 时间线轮重复渲染。seq 会话内全局单调、三路投递一致 →
  // 以 seq 去重（无 seq 的旧网关帧不去重，保持旧行为）。生命周期与
  // pendingWork 缓冲严格同步——四处整缓冲清空点（flush / adopt /
  // replaceMessages / reset）同步 clear：换会话必须清（seq 按会话单调，
  // 不清会拿旧会话的大 seq 误抑新会话的轮），adopt 必须清（快照轮来自
  // 后端活累加器、与环 seq 无映射，接管后重新放行）。
  const roundTextSeqs = new Set<number>()
  // B3（2026-11-09）流式思考增量：进行中 LLM 调用的思考实时缓冲（provider
  // 流 think_start/think_delta/think_end 相位帧——ephemeral，不参与断线补拉
  // 环，断线窗口内的思考只能靠轮发布后的 rounds 回看）。live 时间线内渲染为
  // 增长中的思考卡（边想边长出来）；轮发布（RoundText 落地，含终答轮
  // `("", reasoning)` 形态）即清——同一思考已随轮进入时间线（轮内折叠卡），
  // live 卡让位，不双份展示。上限 8000 字符保留尾部（防超长思考撑爆响应式
  // 缓冲；完整全文随轮落地后可见，live 卡只是增长中的过程视图）。清空点与
  // pendingWork 同族：ingestWorkRoundText / flushPendingWork /
  // adoptWorkSnapshot / replaceMessages / reset。
  const liveThinking = ref('')
  const LIVE_THINKING_CAP = 8000
  function ingestLiveThinkingDelta(text: string) {
    if (!text) return
    // 首个思考片段顺带建 live 时间线槽（思考-only 轮此前无任何块可挂）——
    // 空轮 flush 时按 rounds.length 判空不挂载，语义与工具事件建槽同构。
    ensurePendingWork()
    let s = liveThinking.value + text
    if (s.length > LIVE_THINKING_CAP) s = s.slice(s.length - LIVE_THINKING_CAP)
    liveThinking.value = s
  }
  function clearLiveThinking() {
    if (liveThinking.value) liveThinking.value = ''
  }
  // 插话窗正文流预览（2026-11-25 插话中间过程补全）：⚡ 注记到插话回应
  // 之间 = 插话专轮处理窗，此前整窗零输出（非流式模型连思考增量都没有）
  // ——用户看到的是「⚡ 之后大段空白然后回应突然落出」。补两面：
  // - steerWindowActive：窗口旗标。ingestSteerNote（⚡ 注记 live 帧到场）
  //   置位 / ingestSteerResponse（回应收口）复位——ChatPanel 只在窗口内
  //   摄取 provider 流正文相位（主终答正文不消费的「receive 帧权威」
  //   拍板不碰，B3 2026-11-09）。
  // - steerLiveText：当前流的正文增长预览（边生成边长出来；流 start =
  //   换流重开清旧尾巴——插话专轮内叙述流/回应流多次换流时预览恒对准
  //   当前流；回应落地后由注记轮 steer_response 段接棒，预览让位）。
  //   上限同 liveThinking（8000 尾窗）。清空点与 liveThinking 同族：
  //   ingestWorkRoundText / flushPendingWork / adoptWorkSnapshot /
  //   replaceMessages / reset。
  const steerWindowActive = ref(false)
  const steerLiveText = ref('')
  function ingestSteerBodyDelta(text: string) {
    if (!text) return
    let s = steerLiveText.value + text
    if (s.length > LIVE_THINKING_CAP) s = s.slice(s.length - LIVE_THINKING_CAP)
    steerLiveText.value = s
  }
  function clearSteerLive() {
    if (steerLiveText.value) steerLiveText.value = ''
  }
  function closeSteerWindow() {
    steerWindowActive.value = false
    clearSteerLive()
  }
  // N5（2026-10-13 机会项）：进行中轮次的交付物缓冲（present_files 登记
  // 事件先于 assistant 回复帧到达——落盘后发布、回复帧最后发布，顺序由
  // 后端单 turn 串行保证；回复落地时 flush 挂载；reset 清空——语义同
  // pendingToolEvents）。ChatPanel 侧按 session_id 过滤后入列（异会话
  // 的交付物不入缓冲，历史映射兜底）。
  const pendingDeliverables = ref<DeliverableFile[]>([])
  // F1（devtool-upgrade 阶段 4）：plan/build 工作模式徽标。'build' 是保守
  // 初值——真实值进会话时经 chat.get_mode 对齐；ModeChanged push（/plan
  // /build slash 或 chat.set_mode）实时刷新。注意后端模式是 loop 级全局态
  // （非 per-session），徽标只做呈现。
  const agentMode = ref<'build' | 'plan'>('build')
  // 发送三态（2026-11-24 发送方式三键迁移资源窗）：'now'=立即（默认）/
  // 'steer'=插队（发送补 `⚡ ` 标记）/'queue'=排队（剥插队标记，本轮结束后
  // 执行）。状态真值从 ChatPanel 本地 ref 迁入 store——资源窗「发送方式」
  // 卡与输入框旁小徽标共享同一份（任一侧切换即时互见）。跨会话粘滞用户
  // 偏好，**不被 reset() 清**（会话切换保持，与迁移前本地 ref 存活期一致）。
  const sendMode = ref<'now' | 'steer' | 'queue'>('now')

  // B2（2026-09-22 聊天切会话竞态）：在飞 turn 登记——**不被 reset() 清掉**
  // （跨会话切换存活）。发送时 set，assistant/error 帧 / sync 拉到回复 /
  // 死轮 / cancel 时 clear。切回会话后即便 chat_log 尚无本轮 user 行（B1
  // 未覆盖的极早切回）或尾部不是悬空 user，detectPendingTurn 也能凭此
  // 启动占位 + 轮询，消除「纯空视图无任何反馈」的空窗。
  const inflightTurns = ref<Record<string, { sentAt: number; content: string }>>({})

  // B2（2026-11-19 切换恢复整改）：切回会话恢复在途轮的「过程视图恢复中」
  // 旗标——detectPendingTurn 起轮分支置位（占位行立即可见，不等首个中间
  // 事件），refreshWorkCurrent 快照采纳后复位；null 盲区（回包无快照）不
  // 复位——骨架继续显示，等下一拍（轮询会再拉）；死轮清算 / 尾部 assistant
  // 臂（回复已到场）复位。与 pendingWork 分离：骨架只在 `workRestoring &&
  // !pendingWork` 时渲染（快照一旦采纳即让位给真时间线）。
  const workRestoring = ref(false)

  function markInflightTurn(sessionId: string | null, content: string) {
    if (!sessionId) return
    inflightTurns.value = {
      ...inflightTurns.value,
      [sessionId]: { sentAt: Date.now(), content },
    }
  }

  function clearInflightTurn(sessionId: string | null) {
    if (!sessionId || !inflightTurns.value[sessionId]) return
    const next = { ...inflightTurns.value }
    delete next[sessionId]
    inflightTurns.value = next
  }

  function inflightTurnOf(sessionId: string | null) {
    return sessionId ? inflightTurns.value[sessionId] : undefined
  }

  // W3（2026-10-14 审计）：按会话清账。busy 与在飞 turn 登记都刻意不被
  // reset() 清、靠各会话自己的收尾帧（assistant/error/sync/stop/cancel）
  // 清除——会话被删除/清空或登出后永无收尾帧，条目就成了永久泄漏
  // （inflightTurns 还会让会话 id 复用时出幽灵占位）。调用点：session
  // remove/clear、auth logout（dropAllSessionState）、ChatPanel watchdog
  // 放弃分支。
  // 会话级输入草稿表（2026-11-07 充分测试战役 webkit 全量竞速根修）。
  // reset() 是后台恢复路径（SSE resync / gap 全量重载 / 路由重挂载补偿）与
  // 切会话共用的状态重建入口——后台路径不该抹用户正在输入的草稿（多标签页
  // 另一端同会话写入 → chat.activity 防抖全刷 → 草稿被清，实录 webkit 全量
  // 4 例「fill 后发送钮恒 disabled」）。因此 reset() 不再碰 input；input 的
  // 生命周期改为显式管理：切会话走 carryInput（旧会话草稿入表、新会话草稿
  // 出表），发送链走 clearInput（既有），模块边界（workflow_chat 装配）显式
  // clearInput，会话删除随 dropSessionState 清表项。
  const draftBySid = new Map<string, string>()

  function carryInput(oldSid: string | null | undefined, newSid: string | null | undefined) {
    if (oldSid) {
      draftBySid.set(oldSid, input.value)
      input.value = (newSid && draftBySid.get(newSid)) || ''
    } else if (newSid && draftBySid.has(newSid)) {
      // oldSid=null（bootstrap 初始选定）：用户在无会话态已打的草稿不属于
      // 任何会话，保留现值；仅当目标会话恰有历史存稿时恢复之。旧语义
      // （无条件空白起步）在 ChatView 初始 switchTo 晚于用户输入的竞速窗
      // 口里把草稿洗掉 → 发送钮恒 disabled（2026-11-07 充分测试战役
      // webkit 全量实录，chat.spec fill→click 10s 超时 + 截图输入框空）。
      input.value = draftBySid.get(newSid) ?? ''
    }
  }

  function dropSessionState(sessionId: string | null) {
    if (!sessionId) return
    draftBySid.delete(sessionId)
    if (busyBySid.value[sessionId] !== undefined) {
      const next = { ...busyBySid.value }
      delete next[sessionId]
      busyBySid.value = next
    }
    if (serverBusyBySid.value[sessionId] !== undefined) {
      const next = { ...serverBusyBySid.value }
      delete next[sessionId]
      serverBusyBySid.value = next
    }
    if (serverBusyEventAt.value[sessionId] !== undefined) {
      const next = { ...serverBusyEventAt.value }
      delete next[sessionId]
      serverBusyEventAt.value = next
    }
    clearInflightTurn(sessionId)
  }

  /** 新建会话落地前的在建草稿归属（2026-11-07 FF chat e2e 全量实录）：
   *  sessions.create 往返窗口内用户输入的文本意图发进新会话——session
   *  store 在 create 落地 switchTo 前登记进草稿表，carryInput 原样恢复
   *  （不登记则被当旧会话草稿洗掉 → 发送钮恒 disabled）。 */
  function stageDraft(sid: string, text: string) {
    draftBySid.set(sid, text)
  }

  /** W3：登出等「一次清掉所有会话」场景的全量版。 */
  function dropAllSessionState() {
    busyBySid.value = {}
    serverBusyBySid.value = {}
    serverBusyEventAt.value = {}
    inflightTurns.value = {}
    draftBySid.clear()
  }

  // M6（devtool-upgrade 阶段 7）：下一行 live 消息的后端 chat_log 行号锚。
  // null = 尚无锚（历史未加载），此时 live 消息不编号（诚实降级）。派生式
  // 见 recomputeNextRowIndex——占行判定按「是否对应后端 jsonl 行」：
  // user/assistant 恒占行，后端落盘的 system 行（排队回执/compact 注记）
  // 也占行，纯前端渲染的 error/system 不占行（BUG-20261106-037）。
  let nextRowIndex: number | null = null
  // M6：Ctrl+K 命令面板选中命令后经此投递给 ChatPanel 输入框（跨组件；
  // ChatPanel watch 消费后清空）。命令面板「插入不发送」，参数型命令由
  // 用户补参后回车，K3 后端改写链照常生效。
  const commandDraft = ref('')

  // History state
  const historyLoading = ref(false)
  const hasMoreHistory = ref(true)
  const oldestIndex = ref<number | null>(null)
  const historyLoaded = ref(false)

  function addMessage(msg: ChatMessage) {
    // M6：live user/assistant 行按 nextRowIndex 顺序编号（客户端 error/
    // system 是纯前端渲染不占行——后端落盘的 system 行只随历史/重同步批
    // 次进视图，锚重推时已在 recomputeNextRowIndex 计入）。无锚（历史未
    // 加载）不编号，诚实降级。
    if (msg.rowIndex === undefined && nextRowIndex !== null && frameOccupiesRow(msg)) {
      msg.rowIndex = nextRowIndex++
    }
    messages.value.push(msg)
  }

  function prependHistory(history: ChatMessage[], oldestIdx?: number | null) {
    // M6：历史批次与后端 jsonl 行连续——批内第 j 条的行号 = oldestIdx + j。
    const numbered = history.map((m, j) =>
      typeof oldestIdx === 'number' ? { ...m, rowIndex: oldestIdx + j } : m,
    )
    messages.value = [...numbered, ...messages.value]
    recomputeNextRowIndex()
  }

  /** 帧占行判定（2026-11-11 行号锚漂移根修）：三态单一真相源。
   *  `occupies === true` 占行（落盘注记——含 role="system" 的压缩完成注记
   *  /暂停恢复行）；`occupies === false` 不占行（瞬态回执——⏳ busy 排队
   *  /⚡ 插话确认/slash 静态确认/维护 ⏳✓/⏳ 直派收据，前端不再误计）；
   *  `undefined` = 旧规则：user/assistant 占行；**带 rowIndex 的任何 role
   *  也占行**（历史批次里后端 jsonl 的 system 行天然带行号、天然占行——
   *  无键时行号即铁证）。无键的 error/system 纯前端渲染不占行。 */
  function frameOccupiesRow(m: Pick<ChatMessage, 'role' | 'occupies' | 'rowIndex'>): boolean {
    if (m.occupies !== undefined) return m.occupies
    if (m.rowIndex !== undefined) return true
    return m.role === 'user' || m.role === 'assistant'
  }

  /** M6：重推 nextRowIndex 锚 = 首条带行号消息的行号 + 其后**占行**消息
   *  总数。占行判定（BUG-20261106-037 + 2026-11-11 三态化）：带 rowIndex
   *  的行 = 后端 jsonl 行（含 system——排队回执/compact 注记是后端落盘的
   *  合法 system 行，各占一行）；不带 rowIndex 的 user/assistant = watchdog
   *  重灌的 fresh 对象/本地回显（占行但行号未知）；瞬态回执（occupies=
   *  false）与不带 rowIndex 的 error/system = 不占行。无任何行号锚 →
   *  null。 */
  function recomputeNextRowIndex() {
    nextRowIndex = null
    let rows = 0
    let anchor: number | null = null
    for (const m of messages.value) {
      if (!frameOccupiesRow(m)) continue
      if (anchor === null && m.rowIndex !== undefined) anchor = m.rowIndex
      rows++
    }
    if (anchor !== null) nextRowIndex = anchor + rows
  }

  /** M6-fix（2026-10-21）：发送链刚 create 的全新会话建立行号锚。watcher 的
   *  justCreatedSid 分支有意跳过 reset+loadHistory（服务端 jsonl 在首条消息
   *  落盘前必为空，且 reset 会毁掉尚未落盘的本地回显）——代价是锚永远停在
   *  null，本地回显与后续 live 行全部不编号，回退/重新生成按钮组
   *  （rewindActions 要求 rowIndex）在该会话首轮恒不渲染。此函数由该分支
   *  调用：新会话服务端历史为空是事实，视图内 user/assistant 行就是 jsonl
   *  的第 0..n-1 行——按序回填编号并把锚推到行尾。占行判定与
   *  frameOccupiesRow 同源（瞬态回执不编号、落盘 system 注记编号），语义
   *  与 addMessage/prependHistory 一致。 */
  function anchorFreshSession() {
    let n = 0
    for (const m of messages.value) {
      if (!frameOccupiesRow(m)) continue
      m.rowIndex = n++
    }
    nextRowIndex = n
  }

  /** Replace the whole message list — used by the chat watchdog to resync
   *  from session_log when a live response frame is suspected lost. Replacing
   *  (not merging) avoids any dedup / stable-id requirement.
   *
   *  M6：watchdog 路径的调用方映射 fresh 对象（不带 rowIndex）→ 行号天然
   *  缺失诚实降级；M6 resync 路径（rewind/redo 后刷新）的调用方带
   *  oldest_index 推导的 rowIndex，原样保留。
   *
   *  缺陷 D 修复（2026-11-23 插队时间线消失家族审计）：`keepLiveState` ——
   *  busy 中 resync（fire-and-forget 委派的 subagent_reply 落在下一轮中途
   *  等）以磁盘 replace 重建视图时，活 turn 时间线/live 思考/待挂交付物
   *  不是「不可信的残留」而是进行中真相：默认清空 = 瞬间消失且零恢复通道
   *  （该路径无环回放无 work_current 补拉）。busy 调用方传 keepLiveState
   *  保留三者；同步原子替换（JS 单任务内 capture→replace→无中间帧），
   *  无闪烁窗口、无 adopt 竞态。行号锚重推两种形态都要跑。 */
  function replaceMessages(msgs: ChatMessage[], opts?: { keepLiveState?: boolean }) {
    messages.value = [...msgs]
    if (!opts?.keepLiveState) {
      // 2026-10-30：重同步后进行中时间线不可信，清空防止误挂到下一轮
      //（进行中内容由 work_current 活查询 + 环回放重建）。
      pendingWork.value = null
      roundTextSeqs.clear()
      // B3：重同步后 live 思考不可信（同 pendingWork——进行中内容由
      // work_current 活查询 + 环回放重建）。
      clearLiveThinking()
      // 插话窗同族（2026-11-25）：重同步整缓冲清空点窗口必关。
      closeSteerWindow()
      pendingDeliverables.value = []
    }
    // M6：行号锚随消息列表重推——watchdog 路径（fresh 对象无行号）归 null
    // 诚实降级；resync 路径（带 oldest_index 行号）重推出正确锚。
    recomputeNextRowIndex()
  }

  // --- A1/A2（2026-09-22 聊天切会话竞态）：历史快照与实时帧的合并语义 ---
  // 切会话 reset() 清空视图制造了无防护窗口：窗口内到达的实时帧先入列
  // （无尾部可比），随后历史响应 prependHistory 无条件前置拼接 → 同一条
  // 回复渲染两次。以下两个方法在 prepend 前清洗「实时帧先到的尾巴」。

  /** A1：剔除「先于历史快照渲染的 assistant 实时帧」——seq ≤ maxSeq 的
   *  assistant 行必已含于快照（assistant 入环点在 chat_log 落盘**之后**，
   *  历史读取又晚于落盘）。返回剔除条数。user 行入环早于落盘，「seq ≤
   *  last_seq ⟹ 已落盘」不成立，不在此剔除（由 mergeHistoryTail 尾段
   *  对齐合并 + consumeReplayRow 乐观行认领覆盖）。
   *
   *  ⚠ 调用序：必须在 mergeHistoryTail **之后**跑——先 A1 会把视图里
   *  与批次重复的 assistant 行删掉，合并行走撞到缺口提前停，夹在中间的
   *  user 乐观行就不再被认领段覆盖（重复残留）；先合并则 assistant 行
   *  参与对齐、由批次副本替换，A1 随后只清真正多渲染的残行。 */
  function dropAssistantBelowSeq(maxSeq: number): number {
    if (maxSeq <= 0) return 0
    const before = messages.value.length
    messages.value = messages.value.filter(
      m => !(m.role === 'assistant' && m.seq !== undefined && m.seq <= maxSeq),
    )
    if (messages.value.length !== before) recomputeNextRowIndex()
    return before - messages.value.length
  }

  /** A2→②（2026-11-16 用户消息重复渲染修复）：历史批次前置前的**尾段
   *  对齐合并**——旧 A2 只比对一行，历史批量 ≥2 行与视图尾巴重复时必然
   *  漏（路径 β：historyLoaded=false 会话重连全量重拉 + 无 reset 全量
   *  前置 → 已渲染的乐观/live 行整段重复）。
   *
   *  算法：两列表从尾部同步向头走，role+content 逐行比对——连续一致的
   *  段 = 同一批 jsonl 行的两份渲染（乐观回显/live 帧 vs 历史快照）。
   *  视图侧被认领的尾段由**批次副本替换**（时间戳/work 时间线/交付物
   *  取服务端真相），批次里视图没有的更旧前缀照常插入（与 prependHistory
   *  同语义），批次整体被认领（全量重载形态）= 视图由批次副本重建。
   *  **首个失配即停**（保守取舍：失配说明两列表在此分叉——典型是快照
   *  读取晚于视图尾部新行落盘，剩余部分各自保留，宁可不删、不错删，
   *  不产生新重复也不丢行）。
   *
   *  比对侧规则（三个，全部可逆验证、失配即停）：
   *  - 视图侧跳过：瞬态回执（occupies=false）/纯前端 error 行不在历史
   *    批次里——不消费批次行，重建时原样保留（不被副本替换冲掉）。
   *  - 批次侧跳过（断线窗口形态）：失配时向批次更下方找**校验行**——
   *    存在与当前视图行同文的批次行 = 视图尾是批次尾的前缀，中间的
   *    批次行是断线窗口里视图没渲染过的真行，跳过入重建缓冲（照常
   *    渲染，落位按批次原序），由紧随的重合回溯验证。校验找不到 =
   *    真分叉，保守停。扫描深度限 64 行防失控。
   *  - 比对只用 role+content（时间戳跨客户端/服务端时钟不可比，与
   *    isDuplicateRecovery 同取舍——两连发同文由段内 assistant 夹层与
   *    「首个失配即停」共同化解，比旧 A2 更准）。行号编号沿用
   *    prependHistory 规则（oldestIdx 为批首行号，批内第 k 条 =
   *    oldestIdx + k，前缀段与认领段各自续接）。
   *
   *  返回认领跨度（匹配+批次侧跳过行数，诊断用）。翻页批次不调用
   * （ChatPanel inflight.paginated 钉子——翻页批次严格更旧，与视图尾部
   *  零交集，W1 同纪律）。 */
  function mergeHistoryTail(
    history: ChatMessage[],
    oldestIdx: number | null,
  ): number {
    const view = messages.value
    const num = (m: ChatMessage, row: number): ChatMessage =>
      typeof oldestIdx === 'number' ? { ...m, rowIndex: oldestIdx + row } : m
    const sameText = (a: ChatMessage, b: ChatMessage) =>
      a.role === b.role && String(a.content ?? '') === String(b.content ?? '')
    // BUG-20261210-037 批次后行种子：视图尾可比批次尾更新（历史拉取在飞窗
    // 内落地的 live 帧 / 未落盘乐观行）——首对比失配且批次内无校验行（该行
    // 不在快照里），零认领前置会把「批次=视图严格前缀」形态整批重复渲染 +
    // 行号锚错位。先从视图尾向深处扫**批次尾行**（深度 64，跳过瞬态回执/
    // 纯前端 error 行）：命中 = 视图尾部存在批次后行，行走改从命中点起，
    // 命中点之后的行（批次后行）原样保留在重建结果尾部；未命中 = 不相交
    // 形态（批次行都不在视图里），维持零认领保守前置旧行为。
    let postBatch: ChatMessage[] = []
    let i = history.length - 1
    let j = view.length - 1
    if (history.length > 0 && view.length > 0) {
      const tail = history[history.length - 1]
      const seedLimit = Math.max(-1, view.length - 1 - 64)
      let s = view.length - 1
      while (s > seedLimit) {
        const v = view[s]
        if (v.occupies !== false && v.role !== 'error' && sameText(tail, v)) break
        s--
      }
      if (s > seedLimit) {
        postBatch = view.slice(s + 1)
        j = s
      }
    }
    // 认领段重建缓冲：行走时从尾向前收集（unshift 头插恢复原序）——
    // 匹配行换批次副本，批次侧跳过行照常渲染（断线窗口真行），视图侧
    // 跳过的瞬态行原样保留。
    const rebuilt: ChatMessage[] = []
    while (i >= 0 && j >= 0) {
      const v = view[j]
      // 视图侧跳过：瞬态回执/纯前端 error 行不在历史批次里。
      if (v.occupies === false || v.role === 'error') {
        rebuilt.unshift(v)
        j--
        continue
      }
      const h = history[i]
      if (sameText(h, v)) {
        // W6（审计收尾）：服务端落盘的 work/deliverables 优先；若批次行未带
        // work（如集群续行旧路径/历史旧行）而视图 live 行已渲染出过程卡，
        // 保留视图侧 work/deliverables，避免历史副本替换把过程卡冲掉。
        const merged = num(h, i)
        if (!merged.work && v.work) merged.work = v.work
        if (!merged.deliverables?.length && v.deliverables?.length) {
          merged.deliverables = v.deliverables
        }
        rebuilt.unshift(merged)
        i--
        j--
        continue
      }
      // 批次侧跳过：向前找校验行（与当前视图行同文的批次行）——找到
      // = 视图缺的是中间这些批次行（断线窗口形态），跳过并渲染；找不到
      // = 真分叉，保守停（跳过面由紧随的重合回溯验证，无重合不跳）。
      const limit = Math.max(0, i - 64)
      let k = i - 1
      while (k >= limit && !sameText(history[k], v)) k--
      if (k < limit) break
      while (i > k) {
        rebuilt.unshift(num(history[i], i))
        i--
      }
      // 不拨 j：下一轮 history[k] ↔ view[j] 必然命中（回溯验证）。
    }
    const claimedCount = history.length - 1 - i
    if (claimedCount <= 0) {
      // 零认领（第一对可比利比较即失配且无校验行）：批次整体比视图尾
      // 更旧（快照读取早于视图尾部行落盘的赛窗形态）——按 prependHistory
      // 语义前置（旧行为排序），不做副本替换、不重排视图（行走中跳过
      // 的瞬态行仍在视图里，无需重建）。
      messages.value = [...history.map((m, k) => num(m, k)), ...view]
      recomputeNextRowIndex()
      return 0
    }
    // 批次里视图没有的更旧前缀按 prependHistory 语义插入认领段之前
    //（即视图自身那些行的原位——视图尾与批次尾对齐后，两前缀同源）；
    // 种子锚定命中时批次后行（视图比批次多出的更新尾部）保留在最尾。
    const prefix = history.slice(0, i + 1).map((m, k) => num(m, k))
    messages.value = [...view.slice(0, j + 1), ...prefix, ...rebuilt, ...postBatch]
    recomputeNextRowIndex()
    return claimedCount
  }

  /** ③（2026-11-16 用户消息重复渲染修复）：sync 补拉的环事件在视图里
   *  认领「同一行的本地未确认形态」——认领成功 = 该行已由环事件盖章
   *  （seq 落行），调用方跳过渲染（不重复成轮）。
   *
   *  候选规则（从尾向前扫，首个命中即认领）：
   *  - user 事件：只认领发送链乐观行（optimistic 标记 + seq 缺席）——
   *    历史区同文行不带标记、已盖章行已确认，都不是候选。**不设确认
   *    边界截停**：补拉批次里夹着视图没有的行（断线窗口真丢的回复）
   *    会隔在尾巴与乐观行之间，截停会漏认领（路径 α 级联重复的根因
   *    形态）；乐观标记本身已把误吞面钉死在发送链回显上。
   *  - assistant 事件：认领 seq 缺席的 assistant 行（现行网关 assistant
   *    帧恒带 seq，缺席 = legacy 帧）；**撞到首个已盖章行即截停**——
   *    无乐观标记兜底，越界扫描会误吞历史区同文行（历史行不带 seq，
    *    误认领会把 A1 的淘汰面错误扩大到已落盘行）。 */
  function consumeReplayRow(
    role: 'user' | 'assistant',
    content: string,
    seq: number | undefined,
  ): boolean {
    const view = messages.value
    for (let j = view.length - 1; j >= 0; j--) {
      const v = view[j]
      if (v.role !== role) continue
      // BUG-20261217-026：assistant 确认边界先于同文比对——「撞到首个已
      // 盖章行即截停」是按位置的契约；此前边界检查排在 content continue
      // 之后，异文已盖章行被跳过，扫描越界进历史区误吞同文旧行。
      if (role === 'assistant' && v.seq !== undefined) return false
      if (String(v.content ?? '') !== content) continue
      if (role === 'user') {
        if (!v.optimistic || v.seq !== undefined) continue
        if (typeof seq === 'number') v.seq = seq
        return true
      }
      // assistant：已过上方边界闸，此处必为未盖章行——认领盖章。
      if (typeof seq === 'number') v.seq = seq
      return true
    }
    return false
  }

  /** 压缩注记徽标（2026-11-09 徽标化）：移除进行中动画徽标
   *  （noteKind="compaction_start"，不落盘的临时态）。完成回执
   *  （noteKind="compaction"）或 assistant 回复到场时调用——回执可能被
   *  后端限频闸抑制（同档 10min 窗口），assistant 到场兜底扫除，不留
   *  悬挂动画。不占 jsonl 行（纯前端渲染），行号锚不受影响，无需重推。 */
  function removeCompactRunningNotes() {
    if (!messages.value.some(m => m.noteKind === 'compaction_start')) return
    messages.value = messages.value.filter(m => m.noteKind !== 'compaction_start')
  }

  /** 限流进度徽标移除（2026-11-20）：noteKind="rate_limit"（后端瞬态帧，
   *  不落盘）。新进度帧到达（单例重置）/ 终局回复到场时调用——不占 jsonl
   *  行（纯前端渲染），行号锚不受影响，无需重推。 */
  function removeRateLimitNotes() {
    if (!messages.value.some(m => m.noteKind === 'rate_limit')) return
    messages.value = messages.value.filter(m => m.noteKind !== 'rate_limit')
  }

  /** 忙碌回执徽标移除（2026-11-20 插话打断感修复）：noteKind="busy_receipt"
   *  （⚡ 插话/⏳ 排队等忙碌期瞬态回执，role=system 投影，不落盘）。终局
   *  回复/错误帧到场时调用——回执是过程反馈不是发言，答案到场即让位。
   *  排队态多条回执合法共存（非单例），统一在此扫除。 */
  function removeBusyReceiptNotes() {
    if (!messages.value.some(m => m.noteKind === 'busy_receipt')) return
    messages.value = messages.value.filter(m => m.noteKind !== 'busy_receipt')
  }

  // --- 2026-10-30 Work 时间线摄取（三路共用：实时 push / chat.sync 补拉 /
  // chat.work_current 活查询）---

  /** 确保缓冲存在（惰性初始化——直答零开销，首个中间事件才建槽）。
   *  B1（2026-11-19 切换恢复整改）：started_at_ms 锚定本会话**最后一条
   *  消息时间戳**（turn 最早在那之后开始），杜绝真空窗（切回恢复期早到
   *  事件先于 work_current 回包建槽）用 Date.now() 从零造桶——执行用时
   *  撒谎。锚缺席（空视图/时间戳不可解析）回落 Date.now()（新 turn 首个
   *  事件本就没有更早锚）。 */
  function ensurePendingWork(): WorkTimeline {
    if (!pendingWork.value) {
      let anchor = Date.now()
      for (let i = messages.value.length - 1; i >= 0; i--) {
        const t = Date.parse(messages.value[i].timestamp)
        if (!Number.isNaN(t)) {
          anchor = t
          break
        }
      }
      pendingWork.value = { started_at_ms: anchor, ended_at_ms: Date.now(), rounds: [] }
    }
    return pendingWork.value
  }

  /** 摄取中间轮输出（RoundText：叙述 + 思考链，2026-10-31 批次二）。
   *  一条输出开一轮——其后的工具批次落该轮（与后端 emit_round_output
   *  发布序同构：叙述/思考 → Started/Finished×k）。皆空不建轮。
   *  R575（BUG-20261106-005）：带 seq 时按幂等集去重——环回放与实时帧
   *  双通道投递同一事件只成一轮；无 seq（旧网关）不去重。 */
  function ingestWorkRoundText(content: string, reasoning?: string, seq?: number) {
    // B3：轮发布即思考卡的让位信号——流式思考已随轮进入时间线（无论本帧
    // 是否被 seq 去重抑制，live 缓冲都该清；重复帧到来时 live 早已清空）。
    clearLiveThinking()
    // 插话窗正文预览同族（2026-11-25）：插话专轮内的叙述/思考轮发布即清
    // 预览（同一内容已随轮进时间线；预览随后由下一流重开重建——回应流）。
    clearSteerLive()
    if (!content && !reasoning) return
    if (typeof seq === 'number') {
      if (roundTextSeqs.has(seq)) return
      roundTextSeqs.add(seq)
    }
    const w = ensurePendingWork()
    w.rounds.push({ text: content, reasoning: reasoning || undefined, tools: [] })
    w.ended_at_ms = Date.now()
  }

  /** 摄取插话注入注记（2026-11-21 用户反馈改版：注记进「LLM 返回的
   *  过程」）。claim 时刻的注记轮（text/tools 皆空、steer_note 有值），
   *  与后端 record_steer_note 同构：恒开新轮（末轮分组规则要求叙述或
   *  思考非空，注记轮不会被后续工具批次复用；输出照常开新轮）。时序锚
   *  = 注入发生在上一轮工具之后、下一轮输出之前，落时间线末尾即注入
   *  时刻。live 载体 = steer_inject receive 帧（ChatPanel 会话过滤后
   *  调用）；sync 重放不调用（pendingWork 已有 live 注记，重放再摄取
   *  会双份；断线窗口丢失由 assistant 行 work 键兜底）。 */
  function ingestSteerNote(note: string) {
    if (!note) return
    const w = ensurePendingWork()
    w.rounds.push({ text: '', tools: [], steer_note: note })
    w.ended_at_ms = Date.now()
    // 插话处理窗开闸（2026-11-25）：窗口内 provider 流正文相位被摄取为
    // 注记行下 live 预览（插话中间过程补全）。
    steerWindowActive.value = true
  }

  /** 摄取插话专轮收口回应（2026-11-21 插话专轮批）。与后端
   *  record_steer_response 同构：反查最近的「有注记且未记回应」的轮落
   *  steer_response 段（注记轮后的中间轮不偏移——两段专轮各归各轮）；
   *  无注记轮可落（live 注记帧丢失等）追加独立回应轮兜底。live 载体 =
   *  steer_response receive 帧（瞬态，不落盘行——落盘载体是 assistant 行
   *  work 键的同名段，历史回看经 work 键渲染）。回应到场 = 插话处理窗
   *  关闸（2026-11-25）：正文流预览让位给落地的回应段。 */
  function ingestSteerResponse(response: string) {
    if (!response) return
    const w = ensurePendingWork()
    for (let i = w.rounds.length - 1; i >= 0; i--) {
      const r = w.rounds[i]
      if (r.steer_note && !r.steer_response) {
        r.steer_response = response
        w.ended_at_ms = Date.now()
        closeSteerWindow()
        return
      }
    }
    w.rounds.push({ text: '', tools: [], steer_response: response })
    w.ended_at_ms = Date.now()
    closeSteerWindow()
  }

  /** 摄取 message 工具中途回复（2026-12-07 接线批）。与后端
   *  record_mid_reply 同构：独立回复轮（text/tools 皆空、mid_reply 有
   *  值）——恒开新轮（不被后续工具批次复用/输出并入，时序锚 = 工具
   *  执行成功时刻）。live 载体 = mid_reply receive 帧（ChatPanel 会话
   *  过滤后调用）；sync 重放不调用（live 帧已在缓冲，重放再摄取成双份；
   *  断线窗口丢失由 assistant 行 work 键兜底——后端 finish 落盘同源）。 */
  function ingestMidReply(content: string) {
    if (!content) return
    const w = ensurePendingWork()
    w.rounds.push({ text: '', tools: [], mid_reply: content })
    w.ended_at_ms = Date.now()
  }

  /** 摄取工具开始。分组规则与后端 ensure_tool_round 同构：末轮有叙述或
   *  思考且尚无工具 = 本批次的输出轮；否则开纯工具轮（皆空轮不发输出，
   *  其批次不得误挂上一轮）。同 call_id 幂等（重复 Started 只刷新 args）。 */
  function ingestWorkToolStart(callId: string, tool: string, argsPreview?: string) {
    const w = ensurePendingWork()
    for (const r of w.rounds) {
      const t = r.tools.find(t => t.call_id === callId)
      if (t) {
        t.args_preview = argsPreview || undefined
        return
      }
    }
    const last = w.rounds[w.rounds.length - 1]
    let round =
      last && (last.text || last.reasoning) && last.tools.length === 0 ? last : null
    if (!round) {
      round = { text: '', tools: [] }
      w.rounds.push(round)
    }
    round.tools.push({
      tool,
      call_id: callId,
      ok: false,
      duration_ms: 0,
      args_preview: argsPreview || undefined,
      running: true,
    })
    w.ended_at_ms = Date.now()
  }

  /** 摄取工具结束。倒序找 call_id 原地更新终态（与后端 tool_finished 同
   *  构）；无匹配 Started（截断/异常）诚实忽略。 */
  function ingestWorkToolFinish(callId: string, ok: boolean, durationMs: number, resultPreview?: string) {
    const w = pendingWork.value
    if (!w) return
    for (let i = w.rounds.length - 1; i >= 0; i--) {
      const t = w.rounds[i].tools.find(t => t.call_id === callId)
      if (t) {
        t.ok = ok
        t.duration_ms = durationMs
        t.result_preview = resultPreview || undefined
        delete t.running
        delete t.live_tail
        delete t.live_total_bytes
        w.ended_at_ms = Date.now()
        return
      }
    }
  }

  /** 摄取执行中输出尾窗（2026-11-08 ToolOutput：exec 流式尾窗实时推送，
   *  替代「sleep+background_output 轮询」旧玩法）。call_id 置空（工具层
   *  不可见 dispatch id）→ 倒序找**最后一个 running 条目**挂载（并行 exec
   *  归属最新启动行，与旧 read-后台-输出语义一致）。无 running 条目诚实
   *  忽略（事件早于 Started/晚于 Finished 的窗口缝隙）。 */
  function ingestWorkToolOutput(tail: string, totalBytes: number) {
    const w = pendingWork.value
    if (!w) return
    for (let i = w.rounds.length - 1; i >= 0; i--) {
      const tools = w.rounds[i].tools
      for (let j = tools.length - 1; j >= 0; j--) {
        const t = tools[j]
        if (t.running) {
          t.live_tail = tail
          t.live_total_bytes = totalBytes
          w.ended_at_ms = Date.now()
          return
        }
      }
    }
  }

  /** 取走 pending 时间线（assistant 回复落地时挂载到该消息）。无中间轮
   *  （直答 / 已取走）= undefined，消息不带 work 字段。 */
  function flushPendingWork(): WorkTimeline | undefined {
    const w = pendingWork.value
    pendingWork.value = null
    roundTextSeqs.clear()
    // B3：回复落地 = 本 turn 流式面收尾（异常路径 error 后无 RoundText 时
    // live 思考卡在此兜底清空，正常路径已被轮发布清过——幂等）。
    clearLiveThinking()
    // 插话窗同族收口（2026-11-25）：turn 收尾窗必关——插话窗旗标漏关会
    // 把下一 turn 的主终答正文流误摄进已不存在的插话预览。
    closeSteerWindow()
    return w && w.rounds.length ? w : undefined
  }

  /** chat.work_current 活查询回包：整体接管 pending 时间线（切走再切回的
   *  全量恢复——后端活累加器无环滑窗限制）。work 为 null / 无轮 = 清空
   *  现值（无进行中 turn 是事实）；调用方负责迟到快照的作废闸。
   *  preserveLiveStreams（2026-11-25 观看端闪屏修复）：思考流/插话流进行中
   *  时跳过 liveThinking 清空、插话窗按快照事实复位——占位轮询周期拍的
   *  adopt 若无条件清空，思考卡/插话预览每拍被抹、下一个 delta 才重建
   *  = 4s 周期闪。缺省（恢复/死轮清算场景）保持旧行为全清。 */
  function adoptWorkSnapshot(
    work: WorkTimeline | null | undefined,
    opts?: { preserveLiveStreams?: boolean },
  ) {
    pendingWork.value = work && work.rounds.length ? work : null
    // R575：快照轮来自后端活累加器，与环 seq 无映射——接管后幂等集必须
    // 重新放行（不清会拿旧集合误抑后续合法轮）。
    roundTextSeqs.clear()
    if (opts?.preserveLiveStreams) {
      // live 思考缓冲是进行中真相（增量通道活着）——清了要等下一个 delta
      // 才重建，正是观看端闪屏根源；轮发布时 ingestWorkRoundText 会清。
      // 插话窗按快照事实复位：注记轮已收口（带回应段）= 窗口事实上结束
      // → 关；未收口 = 窗口事实上开着 → 不动（开关由 ingestSteerNote /
      // ingestSteerResponse 精确管理，保守关会每拍抹掉预览）。
      if (!pendingWork.value?.rounds.some((r) => r.steer_note && !r.steer_response)) {
        closeSteerWindow()
      }
      return
    }
    // B3：快照不含 live 思考（sink 缓冲在 WorkRecorder 之外）——切走再切回
    // 后旧 live 卡不可信，清空；流仍在跑则下一 think_delta 重建。
    clearLiveThinking()
    // 插话窗同族（2026-11-25）：快照轮的注记轮若已带回应段，窗口按快照
    // 事实复位；未带的（处理中）由 ChatPanel 在下一 delta 到场时重新摄取
    // ——窗口旗标按快照重建是保守关（漏窗口只损失预览，误开窗会串流）。
    closeSteerWindow()
  }

  /** N5：收集交付物（`deliverables` push 帧，ChatPanel 按 session 过滤后
   *  入列；登记事件单 turn 至多一次、无幂等键，重复推送不存在）。 */
  function appendPendingDeliverables(files: DeliverableFile[]) {
    pendingDeliverables.value.push(...files)
  }

  /** N5：取走 pending 交付物（assistant 消息落地时挂载到该消息）。 */
  function flushPendingDeliverables(): DeliverableFile[] {
    const out = pendingDeliverables.value
    pendingDeliverables.value = []
    return out
  }

  function clearInput() {
    input.value = ''
  }

  /**
   * Reset all conversation state. Used when ChatPanel mounts under a
   * non-default module (e.g., workflow_chat) so messages from a previous
   * chat session don't bleed into the new context.
   *
   * B2：**刻意不清 inflightTurns**——那是跨会话的在飞 turn 登记（发送后
   * 切走再切回要靠它恢复占位/轮询），清了等于白登记。生命周期归
   * markInflightTurn/clearInflightTurn 显式管理。
   */
  function reset() {
    messages.value = []
    // input 不在此清（见 draftBySid 注释）：后台全量重建路径不得抹用户草稿，
    // 清空职责归 carryInput（切会话）/clearInput（发送链、模块边界）。
    // D-3：reset **不清 busy 表**——调用点都在 currentId 已切换之后，此时
    // 清 `streaming` 投影会误清新会话的占用态；busy 的生命周期归各会话自己
    // 的 assistant/error/断连帧收尾（setBusy(sid,false)），与 inflightTurns
    // 同一条纪律。
    todos.value = []
    pendingWork.value = null
    roundTextSeqs.clear()
    // B3：会话切换丢掉上一会话的 live 思考（与 pendingWork 同生命周期）。
    clearLiveThinking()
    // 插话窗同族（2026-11-25）：换会话窗口必关——旗标与预览不得跨会话
    // 泄漏（旧会话的插话窗吃到新会话的正文流 = 串流）。
    closeSteerWindow()
    pendingDeliverables.value = []
    // B2：切会话丢掉上一会话的恢复中旗标（骨架不得跨会话泄漏）。
    workRestoring.value = false
    agentMode.value = 'build'
    historyLoading.value = false
    hasMoreHistory.value = true
    oldestIndex.value = null
    historyLoaded.value = false
    commandDraft.value = ''
    // M6：会话切换丢掉旧行号锚——新会话历史未加载前 live 消息不编号，
    // 防止上一会话的锚串场（历史加载后 prependHistory 重推）。
    nextRowIndex = null
  }

  return {
    messages,
    input,
    focusInputNonce,
    streaming,
    historyLoading,
    hasMoreHistory,
    oldestIndex,
    historyLoaded,
    todos,
    pendingWork,
    pendingDeliverables,
    liveThinking,
    steerWindowActive,
    steerLiveText,
    workRestoring,
    agentMode,
    sendMode,
    commandDraft,
    inflightTurns,
    addMessage,
    prependHistory,
    anchorFreshSession,
    stageDraft,
    replaceMessages,
    dropAssistantBelowSeq,
    mergeHistoryTail,
    consumeReplayRow,
    removeCompactRunningNotes,
    removeRateLimitNotes,
    removeBusyReceiptNotes,
    markInflightTurn,
    clearInflightTurn,
    inflightTurnOf,
    dropSessionState,
    dropAllSessionState,
    isBusy,
    setBusy,
    serverBusyBySid,
    serverBusyEventSeq,
    isServerBusy,
    setServerBusy,
    seedServerBusy,
    ingestWorkRoundText,
    ingestSteerNote,
    ingestSteerResponse,
    ingestMidReply,
    ingestWorkToolStart,
    ingestWorkToolFinish,
    /** B3：流式思考增量摄取 + 清空（ChatPanel think_* 相位帧入口）。 */
    ingestLiveThinkingDelta,
    clearLiveThinking,
    /** 插话窗正文流预览（2026-11-25）：ChatPanel provider 流正文相位
     *  入口（仅 steerWindowActive 窗口内调用）+ 换流重开清空。 */
    ingestSteerBodyDelta,
    clearSteerLive,
    ingestWorkToolOutput,
    flushPendingWork,
    adoptWorkSnapshot,
    appendPendingDeliverables,
    flushPendingDeliverables,
    clearInput,
    carryInput,
    /** F1：ModeChanged push / chat.set_mode 回包 / get_mode 对齐共用。 */
    setAgentMode(m: 'build' | 'plan') {
      agentMode.value = m
    },
    setTodos(newTodos: TodoItem[]) {
      todos.value = [...newTodos]
    },
    reset,
  }
})
