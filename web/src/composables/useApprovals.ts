import { reactive, ref } from 'vue'
import { on, off } from './useSSE'
import { useWSAPI } from './useWSAPI'
import { useToast } from './useToast'

/**
 * M7（devtool-upgrade 阶段 5）：Dashboard 审批卡状态。
 *
 * 后端 WebApprovalManager 在 auditor "ask" 规则命中时：
 * - 广播 SSE `approval-requested`（payload = AgentEvent::ApprovalRequested
 *   的 data：request_id / operation / target / risk_level / reason /
 *   timeout_secs / chat_id / session_key / age_secs）；
 * - 阻塞等待 WSAPI `approval.respond`（超时自动拒绝）。
 *
 * 本组合式是全局单例（同 useToast）：initApprovals 订阅 SSE + 拉一次
 * `approval.pending` 补断线漏掉的事件；respond 后本地移除；倒计时到期仅
 * 本地移除卡片（服务端届时已自动拒绝，拒绝理由会出现在聊天流）。
 */

export interface ApprovalRequest {
  request_id: string
  operation: string
  target: string
  risk_level: string
  reason: string
  timeout_secs: number
  chat_id?: string
  session_key?: string
  /** F3:「总是允许」将记住的 pattern（B5 归约前缀，如 `cargo publish *`）。
   * 空/缺省 = 不适用（CRITICAL 非 exec、run_script 等无 target 场景）。 */
  pattern?: string
  /** 授权卡自解释三字段（感知层 §5 合同项；后端 `approval_card_fields`
   * 单一真相源派生，SSE approval-requested 与 approval.pending 两路载荷
   * 都携带）。非空才渲染；缺省 = 旧条目兼容（BUG-20261031-254 此前全链
   * 丢弃这三字段，IM 通道审批卡同源三行已渲染而 Web 卡漏接）。 */
  why?: string
  impact?: string
  reject_note?: string
  /** L07（2026-11-01）：操作预览快照（unified diff / 命令现场）。缺省 =
   * 该操作不产预览（无 args 或非白名单形态），卡片无预览区。 */
  preview?: string
  /** preview 的格式：`diff` = unified diff（按行首字符染色）；
   * `text` = 等宽纯文本。 */
  preview_format?: 'diff' | 'text'
  /** 并行批审批聚合（BUG-A 第三层，2026-11-05）：本卡所属并行批的批号
   * （`batch-{uuid}`）。在场 = 同批号的全部卡在前端聚成一张卡（N 项 +
   * 全部允许/全部拒绝，一次裁决）；缺省 = 串行路径单卡（按单卡渲染）。
   * 后端只在并行批路径下发（skip_serializing_if），旧载荷零影响。 */
  batch_id?: string
  /** 本地到期时刻（ms epoch）= 接收时刻 + (timeout_secs - age_secs) * 1000 */
  expiresAt: number
}

/** M5（2026-10-10 集群无人值守硬化）：远程审批卡（worker 节点的 ask 经
 * master 注册表代理）。裁决经 WSAPI `approval.remote_respond` RPC 下发
 * worker 本地 pending（always 恒不可用——后端钉死 false）。 */
export interface RemoteApprovalRequest {
  request_id: string
  /** 展示/回传短号（master 注册表键，8 位起冲突加长）。 */
  short_id: string
  worker: string
  operation: string
  target: string
  risk_level: string
  reason: string
  issue_number?: number
  timeout_secs: number
  expiresAt: number
}

const pendingApprovals = reactive<ApprovalRequest[]>([])
const pendingRemoteApprovals = reactive<RemoteApprovalRequest[]>([])
/** 每秒跳动的当前时刻，驱动卡片倒计时显示。 */
const now = ref(Date.now())
let initialized = false
let ticker: ReturnType<typeof setInterval> | null = null

function upsertFromPayload(data: any) {
  if (!data || typeof data.request_id !== 'string') return
  const existing = pendingApprovals.findIndex(a => a.request_id === data.request_id)
  const age = typeof data.age_secs === 'number' ? data.age_secs : 0
  const timeout = typeof data.timeout_secs === 'number' ? data.timeout_secs : 0
  // 裁决窗口已过的死条目不种卡：服务端列表在 sweep 窗口内仍可能吐出
  // age>=timeout 的行，种进来 expiresAt<=now、1s 内必被摘——表现即
  // 「刷新页面闪一下审批卡」（2026-10-15 真机实证）。
  if (timeout > 0 && age >= timeout) return
  const entry: ApprovalRequest = {
    request_id: data.request_id,
    operation: String(data.operation ?? ''),
    target: String(data.target ?? ''),
    risk_level: String(data.risk_level ?? 'MEDIUM'),
    reason: String(data.reason ?? ''),
    timeout_secs: timeout,
    chat_id: data.chat_id || undefined,
    session_key: data.session_key || undefined,
    pattern: data.pattern ? String(data.pattern) : undefined,
    why: data.why ? String(data.why) : undefined,
    impact: data.impact ? String(data.impact) : undefined,
    reject_note: data.reject_note ? String(data.reject_note) : undefined,
    // L07：预览透传（后端在场才下发——skip_serializing_if）。
    preview: typeof data.preview === 'string' ? data.preview : undefined,
    preview_format:
      data.preview_format === 'diff' || data.preview_format === 'text'
        ? data.preview_format
        : undefined,
    // 并行批审批聚合：批号透传（后端并行批路径才下发——skip_serializing_if）。
    batch_id: typeof data.batch_id === 'string' && data.batch_id ? data.batch_id : undefined,
    expiresAt: Date.now() + Math.max(0, timeout - age) * 1000,
  }
  if (existing === -1) {
    pendingApprovals.push(entry)
  } else {
    // SSE 重复推送同一请求（重连重放等）— 保留原到期时刻，避免倒计时重置。
    entry.expiresAt = pendingApprovals[existing].expiresAt
    pendingApprovals.splice(existing, 1, entry)
  }
}

function removeLocal(requestId: string) {
  const idx = pendingApprovals.findIndex(a => a.request_id === requestId)
  if (idx !== -1) pendingApprovals.splice(idx, 1)
}

/** 并行批审批聚合：按批号摘除本地全部同批卡（respond_batch 成功后调用；
 * 裁决漏斗在服务端已逐卡广播 approval-resolved，这里按批整组同步摘除，
 * 不等 N 个 resolved 事件逐个到达）。 */
function removeLocalByBatch(batchId: string) {
  for (let i = pendingApprovals.length - 1; i >= 0; i--) {
    if (pendingApprovals[i].batch_id === batchId) {
      pendingApprovals.splice(i, 1)
    }
  }
}

/** 本地倒计时到期：只摘卡片，服务端超时自动拒绝（理由走聊天流）。 */
function pruneExpired() {
  now.value = Date.now()
  for (let i = pendingApprovals.length - 1; i >= 0; i--) {
    if (pendingApprovals[i].expiresAt <= now.value) {
      pendingApprovals.splice(i, 1)
    }
  }
  for (let i = pendingRemoteApprovals.length - 1; i >= 0; i--) {
    if (pendingRemoteApprovals[i].expiresAt <= now.value) {
      pendingRemoteApprovals.splice(i, 1)
    }
  }
}

async function seedPending() {
  const { request } = useWSAPI()
  try {
    const res = await request('approval', 'pending', {}, 5000)
    const list: any[] = res?.pending ?? []
    list.forEach(upsertFromPayload)
  } catch {
    // 未装配 / WS 未就绪 — 静默（未装配实例永远不会有事件推送）。
  }
}

function upsertRemoteFromPayload(data: any) {
  if (!data || typeof data.request_id !== 'string' || typeof data.short_id !== 'string') return
  const existing = pendingRemoteApprovals.findIndex(a => a.request_id === data.request_id)
  const age = typeof data.age_secs === 'number' ? data.age_secs : 0
  const timeout = typeof data.timeout_secs === 'number' ? data.timeout_secs : 300
  // 同 upsertFromPayload：裁决窗口已过的死条目不种卡（刷新闪卡根修的
  // 前端兜底臂——服务端 snapshot 过滤为主闸）。
  if (timeout > 0 && age >= timeout) return
  const entry: RemoteApprovalRequest = {
    request_id: data.request_id,
    short_id: data.short_id,
    worker: String(data.worker ?? ''),
    operation: String(data.operation ?? ''),
    target: String(data.target ?? ''),
    risk_level: String(data.risk_level ?? 'MEDIUM'),
    reason: String(data.reason ?? ''),
    issue_number: typeof data.issue_number === 'number' ? data.issue_number : undefined,
    timeout_secs: timeout,
    expiresAt: Date.now() + Math.max(0, timeout - age) * 1000,
  }
  if (existing === -1) {
    pendingRemoteApprovals.push(entry)
  } else {
    // SSE 重复推送同一请求（重连重放等）— 保留原到期时刻，避免倒计时重置。
    entry.expiresAt = pendingRemoteApprovals[existing].expiresAt
    pendingRemoteApprovals.splice(existing, 1, entry)
  }
}

function removeRemoteLocal(requestId: string) {
  const idx = pendingRemoteApprovals.findIndex(a => a.request_id === requestId)
  if (idx !== -1) pendingRemoteApprovals.splice(idx, 1)
}

/** 远程审批兜底补拉（断线期间错过 ask_register 事件）。 */
async function seedRemotePending() {
  const { request } = useWSAPI()
  try {
    const res = await request('approval', 'remote_list', {}, 5000)
    const list: any[] = res?.pending ?? []
    list.forEach(upsertRemoteFromPayload)
  } catch {
    // 无集群 / WS 未就绪 — 静默。
  }
}

export function useApprovals() {
  const toast = useToast()

  /** 幂等初始化：AppLayout 挂载时调用一次。 */
  function initApprovals() {
    if (initialized) return
    initialized = true

    on('approval-requested', (data: any) => {
      upsertFromPayload(data)
    })
    // F6：裁决广播（任一窗口 respond 成功 / 服务端超时）——所有窗口静默
    // 摘除本地卡：竞速败方不再挂到倒计时结束，也不弹错误 toast。
    on('approval-resolved', (data: any) => {
      if (data && typeof data.request_id === 'string') {
        removeLocal(data.request_id)
      }
    })
    // M5：远程审批（worker ask 经 master 注册表代理）——SSE 事件 + 断线
    // 补拉。resolved 载荷带 request_id，摘卡语义与本地一致。
    on('approval-remote-requested', (data: any) => {
      upsertRemoteFromPayload(data)
    })
    on('approval-remote-resolved', (data: any) => {
      if (data && typeof data.request_id === 'string') {
        removeRemoteLocal(data.request_id)
      }
    })
    // L2 resync 契约（BUG-20261115-028）：断线窗口滑出 1000 帧重放环后，
    // 窗口内的 approval-requested 事件不可补发——重拉 pending 是卡片唯一
    // 恢复路径（错过审批卡 = 用户全程无感知，服务端到点自动拒绝）。
    on('resync', () => {
      seedPending()
      seedRemotePending()
    })
    // 断线期间错过的事件：连上后拉一次 pending 补齐。
    seedPending()
    seedRemotePending()
    ticker = setInterval(pruneExpired, 1000)
  }

  /** F3：`always=true` = 批准并记住（后端按层级安全门决定是否落规则：
   * CRITICAL 非 exec 忽略 always，只执行本次批准）。F6：`note` = 拒绝备注
   * （仅 approved=false 时随裁决送达，auditor 拼进拒绝消息回灌给模型）。
   * #40 任务粒度授权：`taskScope=true`（须与 always 同用）= 规则只记在
   * 本任务会话内——作用域由后端从审批条目的 session_key 派生，客户端只
   * 送旗标；会话删除 / 集群任务终态自动摘除，不进全局规则表语义。 */
  async function respondTo(
    requestId: string,
    approved: boolean,
    always = false,
    note?: string,
    taskScope = false,
  ) {
    const { request } = useWSAPI()
    const inTask = always && taskScope
    try {
      await request('approval', 'respond', {
        request_id: requestId,
        approved,
        always,
        ...(inTask ? { task_scope: true } : {}),
        ...(note ? { note } : {}),
      })
      removeLocal(requestId)
      if (approved && always) {
        toast.success(inTask ? '已批准并记住该规则（仅本任务内）' : '已批准并记住该规则')
      } else {
        toast.success(approved ? '已批准' : '已拒绝')
      }
    } catch (err: any) {
      const msg = String(err ?? '')
      if (msg.includes('unknown') || msg.includes('not wired')) {
        // 已被超时/另一端裁决，或实例未装配 — 卡片同步摘除。
        removeLocal(requestId)
      }
      toast.error(`审批提交失败: ${msg}`)
    }
  }

  /** 并行批审批聚合（BUG-A 第三层，2026-11-05）：一次裁决同批全部未决卡
   * （WSAPI `approval.respond_batch` → 后端漏斗逐卡落审计 + resolved 广播；
   * `always` 仅批内全部卡均可记规则才落，失败 warn 不 fail——批裁决已送达
   * 优先，`always_failed` 目标在结果体）。成功后本地按批号整组摘卡。
   * #40：`taskScope`（须与 always 同用）= 整批规则按各卡自身会话键记成
   * 任务内规则（逐卡派生作用域，同 respondTo）。 */
  async function respondBatch(
    batchId: string,
    approved: boolean,
    always = false,
    note?: string,
    taskScope = false,
  ) {
    const { request } = useWSAPI()
    const inTask = always && taskScope
    try {
      const res = await request('approval', 'respond_batch', {
        batch_id: batchId,
        approved,
        always,
        ...(inTask ? { task_scope: true } : {}),
        ...(note ? { note } : {}),
      })
      removeLocalByBatch(batchId)
      const responded = typeof res?.responded === 'number' ? res.responded : 0
      const scopeNote = inTask ? '，规则仅在本任务内记住' : ''
      toast.success(
        approved ? `已批准整批（${responded} 项）${scopeNote}` : `已拒绝整批（${responded} 项）`,
      )
    } catch (err: any) {
      const msg = String(err ?? '')
      if (msg.includes('no pending approvals in batch') || msg.includes('not wired')) {
        // 整批已被超时/其他窗口裁决，或实例未装配 — 卡片同步摘除。
        removeLocalByBatch(batchId)
      }
      toast.error(`整批审批提交失败: ${msg}`)
    }
  }

  /** M5：远程批复（WSAPI `approval.remote_respond` → RPC 下发 worker）。
   * 无「总是允许」（后端 always 钉死 false）；`note` = 拒绝备注（随裁决
   * 送达 worker 回灌模型，与本地卡 F6 同语义）。裁决送达失败 = 卡保留可
   * 重发（unknown = 已超时/已裁决，摘卡同步）。 */
  async function respondRemoteTo(requestId: string, approved: boolean, note?: string) {
    const { request } = useWSAPI()
    try {
      await request('approval', 'remote_respond', {
        request_id: requestId,
        approved,
        ...(note ? { note } : {}),
      })
      removeRemoteLocal(requestId)
      toast.success(approved ? '已转发批准至节点' : '已转发拒绝至节点')
    } catch (err: any) {
      const msg = String(err ?? '')
      if (msg.includes('unknown') || msg.includes('not registered')) {
        // worker 已超时/已裁决，或注册表条目已过期 — 卡片同步摘除。
        removeRemoteLocal(requestId)
      }
      toast.error(`远程批复失败: ${msg}`)
    }
  }

  return {
    pendingApprovals,
    pendingRemoteApprovals,
    now,
    initApprovals,
    respondTo,
    respondBatch,
    respondRemoteTo,
  }
}

/** 测试辅助：重置模块级单例状态（生产代码勿用）。 */
export function _resetApprovalsForTest() {
  pendingApprovals.splice(0, pendingApprovals.length)
  pendingRemoteApprovals.splice(0, pendingRemoteApprovals.length)
  if (ticker !== null) {
    clearInterval(ticker)
    ticker = null
  }
  initialized = false
}
