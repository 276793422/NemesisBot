/**
 * Session store — Dashboard multi-session state.
 *
 * Single source of truth for the conversation list + the currently active
 * conversation id. ChatPanel watches `currentId` and does `chatStore.reset()`
 * + `loadHistory()` on change — this store only flips the id (keeps the data
 * flow unidirectional). Modeled on `stores/workflow.ts`.
 */

import { defineStore } from 'pinia'
import { ref } from 'vue'
import { useChatApi, type SessionEntry, type ProjectInfo } from '../composables/useChatApi'
import { useToast } from '../composables/useToast'
import { useChatStore } from './chat'

export const useSessionStore = defineStore('session', () => {
  const api = useChatApi()

  const sessions = ref<SessionEntry[]>([])
  // B（2026-09-23 会话绑定注册表）：sessions.list 回带的服务端绑定表快照
  // （binding_key → session_id）。wf_edit 会话的「主侧栏隐藏」以它为服务端
  // 真相源（2026-10-19 修复：此前 fetchList 丢弃 bindings，隐藏标记只剩
  // 浏览器 localStorage 登记表——换端口/换浏览器/清站点数据即失忆，
  // 工作流编辑会话假性出现在聊天侧栏）。
  const bindings = ref<Record<string, string>>({})
  const currentId = ref<string | null>(null)
  const listLoading = ref(false)
  const listError = ref<string | null>(null)
  const lastListFetch = ref(0)

  // L6++（2026-09-08）：项目分组单一数据源（侧栏组头 + ChatPanel chip 共用）。
  // 拉取失败静默——项目区退化为仅「＋新建项目」入口，操作错误由后端权威
  // 回显，不与 sessions 列表的错误横幅互相污染。
  const projects = ref<ProjectInfo[]>([])
  const lastProjectsFetch = ref(0)

  // 刚由 create() 建立的会话 id（消费即清）。ChatPanel 的会话切换 watch
  // 据此跳过 reset+loadHistory——launcher/未选中态发送时先建会话再发，
  // 本地已回显首条用户消息，重拉空会话历史既多余还会毁掉回显
  // （2026-09-26「发送后右侧无反应」BUG 的修复件）。
  const justCreatedSid = ref<string | null>(null)

  async function fetchProjects(force = false) {
    if (!force && Date.now() - lastProjectsFetch.value < 5000 && projects.value.length > 0) {
      return
    }
    try {
      const resp = await api.listProjects()
      projects.value = resp.projects ?? []
      lastProjectsFetch.value = Date.now()
    } catch {
      // 保持既有 projects（可能为空）；操作时后端错误原文会 toast。
    }
  }

  /** 新建项目。失败抛出（调用方 toast 错误原文，modal 不关）。 */
  async function createProject(name: string, path: string): Promise<ProjectInfo> {
    const resp = await api.createProject(name, path)
    projects.value = [...projects.value, resp.project]
    lastProjectsFetch.value = Date.now()
    return resp.project
  }

  /** 移除项目。默认仅解除分组（后端不删任何文件）；其会话由侧栏派生为
   *  「已移除」灰组。显式 deleteSessions=true（新④）= 名下会话逐个级联
   *  软删进回收站（可恢复）；返回删除失败数（非 0 = 有会话留盘待复查）。 */
  async function removeProject(projectId: string, deleteSessions = false): Promise<{ failedCount: number }> {
    const resp = await api.removeProject(projectId, deleteSessions)
    projects.value = projects.value.filter(p => p.id !== projectId)
    return { failedCount: resp.failed_sessions.length }
  }

  async function renameProject(projectId: string, name: string): Promise<void> {
    const resp = await api.renameProject(projectId, name)
    const p = projects.value.find(x => x.id === projectId)
    if (p) p.name = resp.project.name
  }

  /** 添加附加放行目录（围栏多根，2026-11-19 D 批）：本地以响应条目原位
   *  替换（extra_dirs 更新）。失败抛出（调用方 toast 错误原文）。 */
  async function addProjectDir(projectId: string, dir: string): Promise<ProjectInfo> {
    const resp = await api.addProjectDir(projectId, dir)
    const idx = projects.value.findIndex(x => x.id === projectId)
    if (idx >= 0) projects.value.splice(idx, 1, resp.project)
    return resp.project
  }

  /** 移除附加放行目录（摘列表不动磁盘；生效时机同 add——重启网关或
   *  重建项目后生效）。失败抛出。 */
  async function removeProjectDir(projectId: string, dir: string): Promise<ProjectInfo> {
    const resp = await api.removeProjectDir(projectId, dir)
    const idx = projects.value.findIndex(x => x.id === projectId)
    if (idx >= 0) projects.value.splice(idx, 1, resp.project)
    return resp.project
  }

  /** projectId → 显示名（注册表已无此 pid = 已移除 → null，不误导）。 */
  function projectNameOf(projectId: string): string | null {
    return projects.value.find(p => p.id === projectId)?.name ?? null
  }

  // B（2026-09-23 会话绑定注册表）：在飞拉取共享 Promise——并发调用方
  // await 同一次拉取而非直接 return。旧「listLoading 时直接 return」让
  // 后到的强制刷新被静默吞掉（agent-gen 建会话后的刷新撞上前一轮在飞），
  // 乐观行随在飞响应落盘被整表替换冲掉，下轮判「不在列表」→ 重复新建。
  let listInflight: Promise<void> | null = null

  async function fetchList(force = false) {
    // Cache for 5s unless forced — saves a round-trip on re-entry.
    if (!force && Date.now() - lastListFetch.value < 5000 && sessions.value.length > 0) {
      return
    }
    if (listInflight) return listInflight
    listLoading.value = true
    listError.value = null
    listInflight = (async () => {
      try {
        const resp = await api.list()
        const incoming: SessionEntry[] = resp.sessions ?? []
        // 乐观行保活（2026-11-07 充分测试战役 firefox 全量竞态根修）：
        // sessions.create 是懒物化（首条消息才落 session_logs jsonl，服务端
        // list 枚举 jsonl 不含零消息会话）——create() 的乐观行 + switchTo
        // 之后，任何一次整表刷新（session.created SSE / receive 帧兜底）
        // 都会把未物化的 currentId 洗成孤儿：active 高亮灭、新会话从侧栏
        // 蒸发（首条消息发出物化后才恢复）。整表替换前把 currentId 指向的
        // 旧行带上（服务端缺席 = 未物化，非已删除——删除走 remove() 本地
        // 即清 currentId）。
        if (currentId.value && !incoming.some((s) => s.id === currentId.value)) {
          const prev = sessions.value.find((s) => s.id === currentId.value)
          if (prev) incoming.unshift(prev)
        }
        sessions.value = incoming
        bindings.value = resp.bindings ?? {}
        lastListFetch.value = Date.now()
      } catch (e) {
        listError.value = typeof e === 'string' ? e : '加载会话列表失败'
      } finally {
        listLoading.value = false
        listInflight = null
      }
    })()
    return listInflight
  }

  // 在飞 create 登记（2026-11-07 侧栏新建→秒发竞速修复，FF chat e2e 实录）：
  // sessions.create 是一次网络往返，往返期间 currentId 仍指旧会话——此窗口
  // 内的发送会绑到旧会话（消息+回复全落旧会话，视图随后切到新空会话，两者
  // 皆不可见；快速真实用户同样可触发，非测试专属问题）。ChatPanel 发送链
  // 先 await settlePendingCreates() 再回显读锚，把「新建后立即发送」归约成
  // ChatPanel 自建链（markJustCreated 路径）同款语义。
  let pendingCreates: Promise<string | null>[] = []

  /** 等全部在飞 create 落定。返回本次等到的 create 结果（sid；null=建失败）。
   *  循环兜并发：等待期间新起的 create 下一轮继续等。无在飞时立即返回空表。 */
  async function settlePendingCreates(): Promise<(string | null)[]> {
    const settled: (string | null)[] = []
    while (pendingCreates.length > 0) {
      const batch = await Promise.all([...pendingCreates])
      settled.push(...batch)
    }
    return settled
  }

  /**
   * 新建会话。`opts.markJustCreated` 仅限「建完立即原地发送」的调用方
   * （ChatPanel 发送链）：置 justCreatedSid 让 ChatPanel 的会话切换 watch
   * 跳过 reset+loadHistory——视图已回显首条用户消息且服务端历史必为空。
   * 新建对话按钮等其它调用方不置标记，维持「清空视图进新会话」的既有行为
   * （2026-09-26「发送后右侧无反应」BUG 的修复件）；这类 create 在途窗口内
   * 到达的发送由 settlePendingCreates() 归约成发送链同款语义（见上）。
   */
  async function create(
    title?: string,
    projectId?: string,
    opts?: { markJustCreated?: boolean },
  ): Promise<string | null> {
    const exec = (async (): Promise<string | null> => {
      try {
        const resp = await api.create(title, projectId)
        const sid = resp.session_id
        // Optimistically insert at top — the server-side file materializes on
        // the first message, so this row is editable immediately. L6++：带
        // projectId 的乐观行直接落对应项目组（等 list 刷新前即可见）。
        sessions.value.unshift({
          id: sid,
          channel: 'web',
          startTime: new Date().toISOString(),
          lastTime: new Date().toISOString(),
          messageCount: 0,
          firstMessage: resp.title || '新对话',
          model: '',
          ...(projectId ? { projectId } : {}),
        })
        // 新建在飞窗口内的草稿归属（2026-11-07 FF chat e2e 全量实录）：用户点
        // 「新建对话」后、sessions.create 往返期间输入的文本意图发进新会话——
        // 落地时登记进草稿表，switchTo→carryInput 原样恢复。不登记则 carryInput
        // 把它当旧会话草稿洗掉 → 发送钮恒 disabled（fill 后 click 10s 超时实录；
        // 真实用户慢网点新建后立即打字同样命中）。发送链路径 input 已被发送链
        // 读走清空，快照 '' 无副作用。
        const chat = useChatStore()
        chat.stageDraft(sid, chat.input)
        switchTo(sid)
        if (opts?.markJustCreated) justCreatedSid.value = sid
        return sid
      } catch {
        return null
      }
    })()
    pendingCreates.push(exec)
    void exec.then(() => {
      pendingCreates = pendingCreates.filter((p) => p !== exec)
    })
    return exec
  }

  /** 成败布尔（BUG-20261106-029 横向）：与 remove 同契约——调用方（侧栏）
   *  依据返回值出失败 toast，不再静默吞。 */
  async function rename(session_id: string, title: string): Promise<boolean> {
    try {
      await api.rename(session_id, title)
      const s = sessions.value.find(x => x.id === session_id)
      if (s) s.title = title
      return true
    } catch {
      return false
    }
  }

  async function clear(session_id: string): Promise<boolean> {
    try {
      await api.clear(session_id)
      const chatStore = useChatStore()
      // W3（2026-10-14 审计）：会话内容被清空——该会话的 busy/在飞 turn
      // 登记随之作废（收尾帧永不再来，不清即幽灵条目）。
      chatStore.dropSessionState(session_id)
      // Clear the visible chat too if it's the active conversation.
      if (currentId.value === session_id) {
        chatStore.reset()
      }
      return true
    } catch {
      return false
    }
  }

  async function exportSession(session_id: string) {
    return await api.export(session_id)
  }

  /** P2（2026-09-11）：本地清零未送达徽标 + 通知后端清 sidecar 计数。
   *  ChatPanel 拉取历史后调用（读到内容即视为已送达）。 */
  async function markDelivered(session_id: string) {
    const s = sessions.value.find(x => x.id === session_id)
    const had = (s?.undelivered ?? 0) > 0
    if (s) s.undelivered = 0
    if (had) {
      try {
        await api.markDelivered(session_id)
      } catch {
        // 后端清零失败只影响下次 list 的徽标精度，不阻塞阅读。
      }
    }
  }

  /** 删除会话（2026-10-30 起默认移入回收站）。返回成败——批量管理逐条
   *  汇总需要；单条调用方忽略返回值不受影响。 */
  async function remove(session_id: string, source?: 'single' | 'batch'): Promise<boolean> {
    try {
      const res = await api.delete(session_id, undefined, source)
      // 2026-08-25: the backend disables cron jobs bound to the deleted
      // session (they would otherwise fire on — and resurrect — it).
      // Surface that visibly, or the user just wonders why the job stopped.
      const paused = res.paused_cron_jobs ?? []
      if (paused.length > 0) {
        const names = paused.map(j => j.name).join('、')
        useToast().warn(`已停用绑定该会话的定时任务：${names}（可在任务页重新启用）`, 8000)
      }
      sessions.value = sessions.value.filter(s => s.id !== session_id)
      // W3（2026-10-14 审计）：会话已删除——busy/在飞 turn 登记一并清账
      // （会话没了，永无收尾帧来清 → 不清即永久泄漏/幽灵占位）。
      useChatStore().dropSessionState(session_id)
      // If we deleted the active one, fall back to the first remaining (or null).
      if (currentId.value === session_id) {
        currentId.value = sessions.value[0]?.id ?? null
      }
      return true
    } catch {
      // caller may surface a toast
      return false
    }
  }

  function switchTo(session_id: string) {
    if (currentId.value === session_id) return
    currentId.value = session_id
    // ChatPanel watches currentId → chatStore.reset() + loadHistory().
  }

  // Multi-session sidebar visibility — toggled from a button in ChatPanel's
  // input area (like the toolbar-toggle). Default hidden so the chat column
  // isn't permanently narrowed.
  const showSidebar = ref(false)
  function toggleSidebar() {
    showSidebar.value = !showSidebar.value
  }

  return { sessions, bindings, currentId, listLoading, listError, showSidebar, projects, justCreatedSid, fetchList, fetchProjects, create, settlePendingCreates, createProject, removeProject, renameProject, addProjectDir, removeProjectDir, projectNameOf, rename, clear, exportSession, markDelivered, remove, switchTo, toggleSidebar }
})
