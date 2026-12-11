import { reactive, ref } from 'vue'
import { on, off } from './useSSE'
import { useWSAPI } from './useWSAPI'
import { useToast } from './useToast'

/**
 * F7（devtool-upgrade 阶段 5）：Dashboard 结构化提问卡状态。
 *
 * 后端 WebQuestionBroker 在 agent 的 `question` 工具发起提问时：
 * - 广播 SSE `question-asked`（payload = AgentEvent::QuestionAsked 的 data：
 *   question_id / question / options / multi / fields / timeout_secs /
 *   chat_id / session_key；`question.pending` 列表另带 age_secs）；
 * - 阻塞等待 WSAPI `question.respond`（超时不是错误：广播
 *   `question-resolved{decision:"timeout"}`，模型按最佳判断继续）。
 *
 * B8（提问两形态）：`fields` 非空 = 表单卡（text 输入框 + select 下拉，
 * options/multi 不参与语义）；空 = 选项卡（radio/checkbox）。单选选项
 * 超过 6 项前端收纳为下拉 select（QUESTION_DROPDOWN_THRESHOLD）。
 *
 * 本组合式是全局单例（同 useToast/useApprovals）：initQuestions 订阅 SSE +
 * 拉一次 `question.pending` 补断线漏掉的事件；respond 成功或
 * `question-resolved` 广播到达（任一窗口作答/服务端超时）后本地摘卡；
 * 倒计时到期仅本地摘卡（服务端届时已超时放行，模型的选择会出现在聊天流）。
 */

/** B8：单选选项数超过该阈值渲染为下拉 select（≤6 radio 列表）。 */
export const QUESTION_DROPDOWN_THRESHOLD = 6

/**
 * 终级卡判定（2026-10-24 循环干预阶梯）：doom-loop 终极停车卡——烟雾报警器
 * 必须响。判定双闸：`timeout_secs === 0`（永不超时）**且**问题文本以
 * 「循环无法打破」开头（后端 tool_dispatch.rs 终极停车卡的固定前缀）。
 * 单看 timeout_secs=0 不构成判定：启动缺 key 主动提问卡同样永不超时，
 * 属良性表单卡——曾被误挂 doom-loop 红色头部（2026-12-11 实测）。
 * 前端语义：不倒计时、不本地摘卡（expiresAt=∞，pruneExpired 永不到期）、
 * pending 列表置顶、红色高危渲染。任何自动化开关（免打扰直批等）在服务端
 * 已 bypass。
 */
export function isTerminalQuestion(
  q: Pick<PendingQuestion, 'timeout_secs' | 'question'>,
): boolean {
  return q.timeout_secs === 0 && q.question.startsWith('循环无法打破')
}

export interface QuestionField {
  key: string
  label: string
  /** text = 单行输入；select = 从 options 单选下拉；secret = 密码输入
   *  （B4 凭据形态：值提交后直写 vault 会话作用域别名，不入对话上下文）。 */
  type: 'text' | 'select' | 'secret' | string
  required?: boolean
  options?: string[]
}

export interface PendingQuestion {
  question_id: string
  question: string
  options: string[]
  /** true = 可选多项（checkbox）；false = 单选（radio）。 */
  multi: boolean
  /** B8：非空 = 表单卡（options/multi 不参与语义）。 */
  fields: QuestionField[]
  timeout_secs: number
  chat_id?: string
  session_key?: string
  /** 本地到期时刻（ms epoch）= 接收时刻 + (timeout_secs - age_secs) * 1000 */
  expiresAt: number
}

const pendingQuestions = reactive<PendingQuestion[]>([])
/** 每秒跳动的当前时刻，驱动卡片倒计时显示。 */
const now = ref(Date.now())
let initialized = false
let ticker: ReturnType<typeof setInterval> | null = null

function upsertFromPayload(data: any) {
  if (!data || typeof data.question_id !== 'string') return
  if (!Array.isArray(data.options)) return
  const existing = pendingQuestions.findIndex(q => q.question_id === data.question_id)
  const age = typeof data.age_secs === 'number' ? data.age_secs : 0
  const timeout = typeof data.timeout_secs === 'number' ? data.timeout_secs : 0
  // 裁决窗口已过的死条目不种卡（BUG-20261205-068，审批侧同族闸的横向补齐）：
  // 种进来 expiresAt<=now、1s 内必被摘，表现即「刷新页面闪一下提问卡」。
  if (timeout > 0 && age >= timeout) return
  const entry: PendingQuestion = {
    question_id: data.question_id,
    question: String(data.question ?? ''),
    options: data.options.map((o: unknown) => String(o)),
    multi: data.multi === true,
    fields: Array.isArray(data.fields)
      ? data.fields.map((f: any) => ({
          key: String(f?.key ?? ''),
          label: String(f?.label ?? ''),
          type: String(f?.type ?? 'text'),
          required: f?.required === true,
          options: Array.isArray(f?.options) ? f.options.map((o: unknown) => String(o)) : [],
        }))
      : [],
    timeout_secs: timeout,
    chat_id: data.chat_id || undefined,
    session_key: data.session_key || undefined,
    // 终级卡（timeout_secs=0）= 永不本地到期（∞ > 任意 now，pruneExpired
    // 不摘）——只有 question-resolved 广播能摘走它。
    expiresAt: timeout === 0 ? Number.POSITIVE_INFINITY : Date.now() + Math.max(0, timeout - age) * 1000,
  }
  if (existing === -1) {
    pendingQuestions.push(entry)
  } else {
    // SSE 重复推送同一问题（重连重放等）— 保留原到期时刻，避免倒计时重置。
    entry.expiresAt = pendingQuestions[existing].expiresAt
    pendingQuestions.splice(existing, 1, entry)
  }
}

function removeLocal(questionId: string) {
  const idx = pendingQuestions.findIndex(q => q.question_id === questionId)
  if (idx !== -1) pendingQuestions.splice(idx, 1)
}

/** 本地倒计时到期：只摘卡片，服务端超时已放行（模型选择走聊天流）。 */
function pruneExpired() {
  now.value = Date.now()
  for (let i = pendingQuestions.length - 1; i >= 0; i--) {
    if (pendingQuestions[i].expiresAt <= now.value) {
      pendingQuestions.splice(i, 1)
    }
  }
}

async function seedPending() {
  const { request } = useWSAPI()
  try {
    const res = await request('question', 'pending', {}, 5000)
    const list: any[] = res?.pending ?? []
    list.forEach(upsertFromPayload)
  } catch {
    // 未装配 / WS 未就绪 — 静默（未装配实例永远不会有事件推送）。
  }
}

export function useQuestions() {
  const toast = useToast()

  /** 幂等初始化：AppLayout 挂载时调用一次。 */
  function initQuestions() {
    if (initialized) return
    initialized = true

    on('question-asked', (data: any) => {
      upsertFromPayload(data)
    })
    // 任一窗口作答成功 / 服务端超时 → 所有窗口静默摘卡（竞速败方无感关闭，
    // 也不弹错误 toast——同 approval-resolved 先例）。
    on('question-resolved', (data: any) => {
      if (data && typeof data.question_id === 'string') {
        removeLocal(data.question_id)
      }
    })
    // L2 resync 契约（BUG-20261115-028）：断线窗口滑出 1000 帧重放环后，
    // 窗口内的 question-asked 事件不可补发——重拉 pending 是卡片唯一恢复
    // 路径（终极卡 timeout_secs=0 错过 = agent 无限停车且前端无卡可裁）。
    on('resync', seedPending)
    // 断线期间错过的事件：连上后拉一次 pending 补齐。
    seedPending()
    ticker = setInterval(pruneExpired, 1000)
  }

  /** 提交作答。后端校验失败（空选择/非候选/单选多项）请求留在 pending
   * 可重试——本地卡片保留；unknown/not wired（已超时/另一窗口已答）→
   * 同步摘卡。 */
  async function respondTo(questionId: string, selected: string[]) {
    const { request } = useWSAPI()
    try {
      await request('question', 'respond', {
        question_id: questionId,
        selected,
      })
      removeLocal(questionId)
      toast.success('已提交回答')
    } catch (err: any) {
      const msg = String(err ?? '')
      if (msg.includes('unknown') || msg.includes('not wired')) {
        removeLocal(questionId)
      }
      toast.error(`回答提交失败: ${msg}`)
    }
  }

  /** B8：提交表单作答（键=字段 key，值=文本或选中项）。校验失败请求留在
   * pending 可重试；unknown/not wired 同步摘卡。 */
  async function respondForm(questionId: string, values: Record<string, string>) {
    const { request } = useWSAPI()
    try {
      await request('question', 'respond', {
        question_id: questionId,
        values,
      })
      removeLocal(questionId)
      toast.success('已提交回答')
    } catch (err: any) {
      const msg = String(err ?? '')
      if (msg.includes('unknown') || msg.includes('not wired')) {
        removeLocal(questionId)
      }
      toast.error(`回答提交失败: ${msg}`)
    }
  }

  return { pendingQuestions, now, initQuestions, respondTo, respondForm }
}

/** 测试辅助：重置模块级单例状态（生产代码勿用）。 */
export function _resetQuestionsForTest() {
  pendingQuestions.splice(0, pendingQuestions.length)
  if (ticker !== null) {
    clearInterval(ticker)
    ticker = null
  }
  initialized = false
}
