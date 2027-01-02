<template>
  <Teleport to="body">
    <div class="hp-backdrop" @mousedown.self="close">
      <div
        ref="panelEl"
        class="hp-panel"
        role="dialog"
        aria-label="历史重发"
        tabindex="-1"
        @keydown="onPanelKeydown"
      >
        <div class="hp-head">
          <span class="hp-title">历史重发</span>
          <span v-if="total > 0" class="hp-meta">
            {{ total }} 条<template v-if="systemCount > 0"> · 系统注记 {{ systemCount }} 条未显示</template>
          </span>
          <button class="hp-close" title="关闭（Esc）" @click="close">×</button>
        </div>

        <div class="hp-search-row">
          <input
            ref="queryEl"
            v-model="query"
            class="hp-search"
            type="text"
            placeholder="全文检索本会话历史（回车搜索；Esc 返回列表）"
            @keydown.enter="onSearchEnter"
            @keydown.down.prevent="moveActive(1)"
            @keydown.up.prevent="moveActive(-1)"
          />
        </div>

        <!-- 浏览态：已加载页新到旧；滚动到底自动翻更早一页（独立游标，
             绝不写 chat store 的 oldestIndex——聊天区加载态不受影响）。 -->
        <div v-show="mode === 'browse'" ref="listEl" class="hp-list" @scroll="onListScroll">
          <div
            v-for="(row, i) in visibleRows"
            :key="rowKey(row, i)"
            class="hp-row"
            :class="{ active: i === activeIdx }"
            :data-hp-active="i === activeIdx ? '1' : undefined"
            @mouseenter="activeIdx = i"
            @dblclick="fillRow(row)"
          >
            <div class="hp-row-head">
              <span class="hp-badge" :class="row.role === 'user' ? 'hp-badge-user' : 'hp-badge-assistant'">
                {{ row.role === 'user' ? '用户' : 'AI' }}
              </span>
              <span v-if="row.steer" class="hp-badge hp-badge-steer" title="插队注入（steer）">⚡插队</span>
              <span v-if="row.channel && row.channel !== 'web'" class="hp-badge hp-badge-src" :title="`来源通道：${row.channel}`">{{ row.channel }}</span>
              <span v-if="row.cronJobName" class="hp-badge hp-badge-src" :title="`定时任务：${row.cronJobName}`">⏰ {{ row.cronJobName }}</span>
              <span v-if="row.sourceNode" class="hp-badge hp-badge-src" :title="`来源节点：${row.sourceNode}`">🖧 {{ row.sourceNode }}</span>
              <span v-if="row.model" class="hp-badge hp-badge-src" :title="`模型：${row.model}`">{{ row.model }}</span>
              <span class="hp-spacer"></span>
              <span class="hp-ts">{{ shortTs(row.ts) }}</span>
            </div>
            <div class="hp-row-body">{{ preview(row.content) }}</div>
            <div v-if="row.images && row.images.length" class="hp-row-imgs">
              <span class="hp-badge hp-badge-img" :title="row.images.join('\n')">🖼 ×{{ row.images.length }} {{ baseName(row.images[0]) }}</span>
            </div>
            <!-- 只有 user 行有动作面：浏览列表后端已滤 AI 行；上下文窗口
                 （FTS 命中续翻）里的 AI 行只读展示。 -->
            <div v-if="row.role === 'user'" class="hp-row-actions">
              <button class="hp-act" title="填入输入框（可修改后发送）" @click="fillRow(row)">填入</button>
              <button class="hp-act hp-act-send" title="按原文直接发送" @click="sendRow(row)">重发</button>
            </div>
          </div>
          <div v-if="!loading && visibleRows.length === 0" class="hp-empty">
            {{ rows.length > 0 ? '本页没有可重发的用户消息' : '本会话还没有用户消息' }}
          </div>
          <div v-if="loading" class="hp-loading">加载中…</div>
          <div v-else-if="hasMore" class="hp-more-hint">下拉加载更早消息</div>
        </div>

        <!-- 搜索态：FTS 命中列表（seq 坐标 → 点开拉上下文窗口进入浏览态）；
             system 行命中只读展示（无填入/直发面）。 -->
        <div v-show="mode === 'search'" class="hp-list hp-search-list">
          <div v-if="searching" class="hp-loading">检索中…</div>
          <template v-else>
            <div v-for="(h, i) in hits" :key="`hit-${h.seq}-${i}`" class="hp-row" :class="{ active: i === activeIdx }">
              <div class="hp-row-head">
                <span class="hp-badge" :class="h.role === 'user' ? 'hp-badge-user' : 'hp-badge-assistant'">
                  {{ h.role === 'user' ? '用户' : h.role === 'system' ? '系统' : 'AI' }}
                </span>
                <span class="hp-spacer"></span>
                <span class="hp-ts">{{ shortTs(h.ts) }}</span>
              </div>
              <div class="hp-row-body hp-snippet">{{ h.snippet }}</div>
              <div v-if="h.role !== 'system'" class="hp-row-actions">
                <button class="hp-act" title="打开命中处上下文" @click="openHit(h)">查看上下文</button>
              </div>
            </div>
            <div v-if="hits.length === 0" class="hp-empty">无命中</div>
          </template>
        </div>

        <div class="hp-foot">↑↓ 选择 · Enter 填入 · Ctrl+Enter 直接发送 · Esc {{ mode === 'search' ? '返回列表' : '关闭' }} · 双击行填入</div>
      </div>
    </div>
  </Teleport>
</template>

<script setup lang="ts">
/**
 * 历史重发浮层（2027-01-02，P2；2027-01-02 晚改版：更名「历史重发」+
 * 浏览列表只显示用户消息——列表只服务「检查用户历史消息并编辑/重发」，
 * 不是给用户看历史的展示面；AI 回复无重发语义，后端 role='user' 过滤）。
 *
 * 数据通道：WSAPI `sessions.messages`（分页浏览，独立游标）+ `sessions.history_search`
 * （全文检索命中 → 按命中行号拉上下文窗口）。会话锚由 props.sessionId 给定
 * （ChatPanel effectiveSid），本组件不 import chat store——游标天然隔离。
 * FTS 上下文窗口保留全量（AI 行只读在场——语境检查需要），续翻同形态。
 *
 * 两动作均上抛 ChatPanel（事件）：填入=覆盖输入框；直接发送=复用
 * sendValidated（P4 三态路由同源，不在此重写发送逻辑）。带图行 images
 * 是后端 chat_log 落盘的本地绝对路径，上抛后由 ChatPanel 走 chat.send
 * 的 {path} 点名语义（后端 attach_turn_images 验真，文件已删诚实降级）。
 */
import { nextTick, onMounted, ref } from 'vue'
import { useWSAPI } from '../../composables/useWSAPI'
import { useToast } from '../../composables/useToast'

const props = defineProps<{ sessionId: string }>()
const emit = defineEmits<{
  (e: 'close'): void
  (e: 'fill', payload: { content: string; images: string[] }): void
  (e: 'send', payload: { content: string; images: string[] }): void
}>()

const { request } = useWSAPI()
const toast = useToast()

const PAGE = 50

/** sessions.messages 投影行（project_message_row 白名单键 camelCase 投影）。 */
interface PickerRow {
  role: string
  content: string
  ts?: string
  images?: string[]
  model?: string
  cronJobName?: string
  sourceNode?: string
  channel?: string
  systemNotice?: string
  steer?: boolean
}
interface SearchHit {
  seq: number
  role: string
  ts?: string
  snippet: string
}

const mode = ref<'browse' | 'search'>('browse')
const rows = ref<PickerRow[]>([])
const oldestIndex = ref(0)
const total = ref(0)
const hasMore = ref(false)
const loading = ref(false)
const activeIdx = ref(-1)

const query = ref('')
const hits = ref<SearchHit[]>([])
const searching = ref(false)

const panelEl = ref<HTMLElement | null>(null)
const listEl = ref<HTMLElement | null>(null)
const queryEl = ref<HTMLInputElement | null>(null)

/** 系统注记行（role=system 的 compaction/steer_inject/… + role=user 的
 *  systemNotice 注入行）——对「选旧消息重发」无意义，过滤 + 计数。 */
function isSystemish(row: PickerRow): boolean {
  return row.role === 'system' || !!row.systemNotice
}

const visibleRows = ref<PickerRow[]>([])
const systemCount = ref(0)

/** 重算过滤视图（rows 每次变更后调用；不引入 computed 依赖收集开销）。 */
function recomputeVisible() {
  visibleRows.value = rows.value.filter((r) => !isSystemish(r))
  systemCount.value = rows.value.length - visibleRows.value.length
  if (activeIdx.value >= visibleRows.value.length) activeIdx.value = visibleRows.value.length - 1
}

function close() {
  emit('close')
}

function rowKey(row: PickerRow, i: number): string {
  return `${rows.value.length - i}-${row.ts ?? ''}-${i}`
}

function shortTs(ts?: string): string {
  if (!ts) return ''
  const d = new Date(ts)
  if (Number.isNaN(d.getTime())) return ts
  const p = (n: number) => String(n).padStart(2, '0')
  return `${p(d.getMonth() + 1)}-${p(d.getDate())} ${p(d.getHours())}:${p(d.getMinutes())}`
}

function preview(content: string): string {
  const one = content.replace(/\s*\n\s*/g, ' ⏎ ').trim()
  return one.length > 220 ? `${one.slice(0, 220)}…` : one
}

function baseName(p: string): string {
  const i = Math.max(p.lastIndexOf('/'), p.lastIndexOf('\\'))
  return i >= 0 ? p.slice(i + 1) : p
}

/** 续翻形态标记：openHit 进入的上下文窗口不带 role 过滤（raw 坐标）——
 *  后续滚动上翻必须走同形态调用（raw 游标喂过滤形态会错位漏行）；
 *  浏览态（初载）恒 role:'user'（过滤序游标）。 */
let ctxMode = false

function fetchPage(before?: number): Promise<void> {
  loading.value = true
  // role:'user'（后端过滤，2027-01-02 拍板）：列表只服务重发，AI 行无
  // 重发语义；过滤后 total/oldestIndex 是过滤后序，仅作浮层内分页游标。
  // 上下文续翻（ctxMode）不带 role——与 openHit 的 raw 坐标同源。
  const dataPayload: Record<string, unknown> = { session_id: props.sessionId, limit: PAGE }
  if (!ctxMode) dataPayload.role = 'user'
  if (before !== undefined) dataPayload.before_index = before
  return request('sessions', 'messages', dataPayload, 15000)
    .then((data: any) => {
      // 后端 page 是文件序（旧到新，read_chat_log 窗口语义）；显示层倒序
      // 渲染=新到旧（计划 4.2 拍板），滚到底追加的更早页同样倒序后无缝接尾。
      rows.value.push(...(data?.messages ?? []).slice().reverse())
      total.value = data?.total ?? 0
      hasMore.value = !!data?.hasMore
      oldestIndex.value = data?.oldestIndex ?? 0
      recomputeVisible()
    })
    .catch((e) => toast.error(`读取历史消息失败：${(e as Error)?.message ?? e}`))
    .finally(() => {
      loading.value = false
    })
}

onMounted(() => {
  void fetchPage().then(() => {
    nextTick(() => queryEl.value?.focus())
  })
})

function onListScroll() {
  const el = listEl.value
  if (!el || loading.value || !hasMore.value) return
  if (el.scrollTop + el.clientHeight >= el.scrollHeight - 40) {
    void fetchPage(oldestIndex.value)
  }
}

function runSearch() {
  const q = query.value.trim()
  if (!q) return
  searching.value = true
  activeIdx.value = -1
  request('sessions', 'history_search', { session_id: props.sessionId, query: q }, 15000)
    .then((data: any) => {
      hits.value = data?.hits ?? []
      mode.value = 'search'
    })
    .catch((e) => toast.error(`检索失败：${(e as Error)?.message ?? e}`))
    .finally(() => {
      searching.value = false
    })
}

function onSearchEnter(e: KeyboardEvent) {
  if (e.ctrlKey && activeIdx.value >= 0 && mode.value !== 'search') {
    sendActive()
    return
  }
  if (!query.value.trim() && mode.value === 'search') {
    backToBrowse()
    return
  }
  runSearch()
}

/** 点命中：以命中行为窗口末行拉上下文（seq 是 raw 行号，before_index =
 *  seq+1；wire 窗口末行=命中行），进入浏览态——显示层倒序后命中行置顶
 *  高亮；游标从窗口最老行继续上翻。⚠️ 上下文窗口不带 role 过滤（raw
 *  坐标）：语境检查需要 AI 回复在场——窗口内 AI 行只读展示（无填入/直发
 *  动作面，见模板 hp-row-actions 的 role 守卫），只有 user 行可操作；
 *  后续上翻若滚出窗口范围会经 fetchPage 带 role:'user' 重新过滤。 */
function openHit(h: SearchHit) {
  ctxMode = true
  loading.value = true
  request(
    'sessions',
    'messages',
    { session_id: props.sessionId, limit: PAGE, before_index: h.seq + 1 },
    15000,
  )
    .then((data: any) => {
      // 同 fetchPage：wire 窗口旧到新，显示层倒序（命中行置顶）。
      rows.value = (data?.messages ?? []).slice().reverse()
      total.value = data?.total ?? 0
      hasMore.value = !!data?.hasMore
      oldestIndex.value = data?.oldestIndex ?? 0
      query.value = ''
      hits.value = []
      mode.value = 'browse'
      recomputeVisible()
      // wire 窗口末行=命中行（旧到新）；显示层倒序后命中行在顶部。
      activeIdx.value = visibleRows.value.length > 0 ? 0 : -1
    })
    .catch((e) => toast.error(`读取命中上下文失败：${(e as Error)?.message ?? e}`))
    .finally(() => {
      loading.value = false
    })
}

function backToBrowse() {
  mode.value = 'browse'
  query.value = ''
  hits.value = []
  activeIdx.value = visibleRows.value.length > 0 ? 0 : -1
}

function moveActive(delta: number) {
  if (mode.value === 'search') {
    if (hits.value.length === 0) return
    activeIdx.value = Math.min(hits.value.length - 1, Math.max(0, activeIdx.value + delta))
    return
  }
  if (visibleRows.value.length === 0) return
  activeIdx.value = Math.min(visibleRows.value.length - 1, Math.max(0, activeIdx.value + delta))
  nextTick(() => {
    // jsdom 无 scrollIntoView（vitest 环境），真浏览器才有——非关键路径。
    const el = listEl.value?.querySelector('[data-hp-active]')
    if (el && typeof el.scrollIntoView === 'function') el.scrollIntoView({ block: 'nearest' })
  })
}

function fillRow(row: PickerRow) {
  // 只放行 user 行（2027-01-02 拍板：AI 回复无「发给 AI 再来一遍」语义；
  // 上下文窗口里的 AI 行只读）。systemNotice 注入行同族拦截。
  if (isSystemish(row) || row.role !== 'user') return
  emit('fill', { content: row.content, images: row.images ?? [] })
}

function sendRow(row: PickerRow) {
  if (isSystemish(row) || row.role !== 'user') return
  emit('send', { content: row.content, images: row.images ?? [] })
}

function sendActive() {
  const row = visibleRows.value[activeIdx.value]
  if (row) sendRow(row)
}

function onPanelKeydown(e: KeyboardEvent) {
  if (e.key === 'Escape') {
    e.preventDefault()
    if (mode.value === 'search') backToBrowse()
    else close()
    return
  }
  if (mode.value !== 'browse') return
  if (e.key === 'ArrowDown') {
    e.preventDefault()
    moveActive(1)
  } else if (e.key === 'ArrowUp') {
    e.preventDefault()
    moveActive(-1)
  } else if (e.key === 'Enter') {
    e.preventDefault()
    if (e.ctrlKey) sendActive()
    else {
      const row = visibleRows.value[activeIdx.value]
      if (row) fillRow(row)
    }
  }
}
</script>

<style scoped>
.hp-backdrop {
  position: fixed;
  inset: 0;
  z-index: 3000;
  background: rgba(0, 0, 0, 0.45);
  display: flex;
  align-items: center;
  justify-content: center;
}
.hp-panel {
  width: min(680px, 92vw);
  max-height: min(70vh, 640px);
  display: flex;
  flex-direction: column;
  background: var(--bg-panel, #1e1e2e);
  border: 1px solid var(--border-color, rgba(255, 255, 255, 0.12));
  border-radius: 10px;
  box-shadow: 0 12px 48px rgba(0, 0, 0, 0.5);
  overflow: hidden;
}
.hp-head {
  display: flex;
  align-items: center;
  gap: 10px;
  padding: 10px 14px;
  border-bottom: 1px solid var(--border-color, rgba(255, 255, 255, 0.08));
}
.hp-title {
  font-weight: 600;
  color: var(--text-primary, #eaeaf0);
}
.hp-meta {
  color: var(--text-secondary, #8b8b9e);
  font-size: 12px;
}
.hp-close {
  margin-left: auto;
  background: none;
  border: none;
  color: var(--text-secondary, #8b8b9e);
  font-size: 18px;
  cursor: pointer;
  padding: 2px 8px;
  border-radius: 6px;
}
.hp-close:hover {
  background: var(--bg-hover, rgba(59, 130, 246, 0.16));
  color: var(--text-primary, #eaeaf0);
}
.hp-search-row {
  padding: 10px 14px 6px;
}
.hp-search {
  width: 100%;
  box-sizing: border-box;
  padding: 8px 10px;
  color: var(--text-primary, #eaeaf0);
  background: var(--bg-input, rgba(255, 255, 255, 0.06));
  border: 1px solid var(--border-color, rgba(255, 255, 255, 0.12));
  border-radius: 6px;
  outline: none;
}
.hp-search:focus {
  border-color: var(--accent, #3b82f6);
}
.hp-list {
  flex: 1;
  min-height: 120px;
  overflow-y: auto;
  padding: 6px 8px;
}
.hp-row {
  position: relative;
  padding: 8px 10px 6px;
  border-radius: 8px;
  cursor: pointer;
}
.hp-row:hover,
.hp-row.active {
  background: var(--bg-hover, rgba(59, 130, 246, 0.16));
}
.hp-row-head {
  display: flex;
  align-items: center;
  gap: 6px;
  margin-bottom: 4px;
}
.hp-badge {
  font-size: 11px;
  padding: 1px 7px;
  border-radius: 999px;
  border: 1px solid var(--border-color, rgba(255, 255, 255, 0.16));
  color: var(--text-secondary, #8b8b9e);
  white-space: nowrap;
}
.hp-badge-user {
  color: var(--accent, #3b82f6);
  border-color: var(--accent, #3b82f6);
}
.hp-badge-assistant {
  color: #34d399;
  border-color: #34d399;
}
.hp-badge-steer {
  color: #f59e0b;
  border-color: #f59e0b;
}
.hp-badge-img {
  color: #a78bfa;
  border-color: #a78bfa;
}
.hp-spacer {
  flex: 1;
}
.hp-ts {
  color: var(--text-secondary, #8b8b9e);
  font-size: 11px;
  white-space: nowrap;
}
.hp-row-body {
  color: var(--text-primary, #eaeaf0);
  font-size: 13px;
  line-height: 1.45;
  word-break: break-word;
  white-space: pre-wrap;
}
.hp-snippet {
  color: var(--text-secondary, #b9b9c8);
}
.hp-row-imgs {
  margin-top: 4px;
}
.hp-row-actions {
  position: absolute;
  right: 8px;
  bottom: 6px;
  display: flex;
  gap: 6px;
  opacity: 0;
  transition: opacity 0.12s;
}
.hp-row:hover .hp-row-actions,
.hp-row.active .hp-row-actions {
  opacity: 1;
}
.hp-act {
  font-size: 12px;
  padding: 2px 10px;
  border-radius: 6px;
  border: 1px solid var(--border-color, rgba(255, 255, 255, 0.16));
  background: var(--bg-input, rgba(255, 255, 255, 0.06));
  color: var(--text-primary, #eaeaf0);
  cursor: pointer;
}
.hp-act:hover {
  border-color: var(--accent, #3b82f6);
}
.hp-act-send {
  color: #34d399;
  border-color: #34d399;
}
.hp-empty,
.hp-loading,
.hp-more-hint {
  text-align: center;
  color: var(--text-secondary, #8b8b9e);
  font-size: 12px;
  padding: 18px 0;
}
.hp-foot {
  padding: 8px 14px;
  border-top: 1px solid var(--border-color, rgba(255, 255, 255, 0.08));
  color: var(--text-secondary, #8b8b9e);
  font-size: 11px;
}
</style>
