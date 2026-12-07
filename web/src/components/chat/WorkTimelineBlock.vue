<script setup lang="ts">
/**
 * WorkTimelineBlock（2026-10-30 ChatPanel 长任务时间线改造）。
 *
 * 「中间轮叙述+工具调用」交错时间线的统一渲染块，两个位置两态共用：
 * - 落地态（live=false）：assistant 消息上方，默认折叠成一条头部
 *   （用时 + 失败/截断徽标），点开回看——取代旧 toolEvents 卡片组 +
 *   roundTexts 折叠条两块并行。
 * - live 态（live=true）：typing 占位区内，默认展开，新内容到达时
 *   emit('grown') 供宿主贴底滚动。
 *
 * 数据形状 = store WorkTimeline（后端 work_timeline.rs serde 镜像，
 * snake_case 原样）；本组件纯渲染不改数据。
 */
import { computed, nextTick, onBeforeUnmount, onMounted, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import type { WorkTimeline, WorkToolEntry } from '../../stores/chat'
import { toolLabel, spawnTaskFromArgs, jobIdFromPreview } from './workLabels'
import { useWSAPI } from '../../composables/useWSAPI'
import ProcessOutputTail from '../process/ProcessOutputTail.vue'

const props = withDefaults(
  defineProps<{
    work: WorkTimeline
    /** live=true：执行中（typing 区），默认展开 + 每秒走表。 */
    live?: boolean
    /** B3（2026-11-09）流式思考增量：进行中 LLM 调用的思考实时缓冲
     *  （store liveThinking；非空 = 渲染增长中的思考卡）。轮发布后思考
     *  折叠进 rounds，本卡让位——单份展示不双份。 */
    liveThinking?: string
    /** 插话窗正文流预览（2026-11-25 插话中间过程补全）：⚡ 注记到插话
     *  回应之间的 provider 正文流增长缓冲（store steerLiveText）。非空
     *  且窗口未收口 = 注记行下渲染增长中的预览卡；回应落地后由注记轮
     *  steer_response 段接棒，预览让位——单份展示不双份。 */
    steerLiveText?: string
  }>(),
  { live: false, liveThinking: '', steerLiveText: '' },
)

const emit = defineEmits<{ (e: 'grown'): void }>()

// 折叠态：落地默认收起（用户要看自己去点，2026-10-30 决策）；执行中默认
// 展开实时滚动。两态是两个组件实例，各自的初值即终值（live 块随回复落地
// 整体卸载，由落地态实例接棒）。
const open = ref(props.live)

// 失败徽标：终态失败的工具数（running 占位 ok=false 不计）。
const failedCount = computed(
  () => props.work.rounds.flatMap(r => r.tools).filter(t => !t.running && !t.ok).length,
)
// 进行中工具数（live 头部「运行中 N」）。
const runningCount = computed(
  () => props.work.rounds.flatMap(r => r.tools).filter(t => t.running).length,
)
// 思考链轮数（批次二 2026-10-31；头部 💭 N 徽标，有思考才显示）。
const thinkCount = computed(
  () => props.work.rounds.filter(r => r.reasoning).length,
)
// 插话注入注记轮数（2026-11-21 用户反馈改版：注记进时间线过程流；头部
// ⚡ N 徽标让折叠态可发现插话落点——展开即见「自己的插话在哪里」）。
const steerCount = computed(
  () => props.work.rounds.filter(r => r.steer_note).length,
)
// message 工具中途回复轮数（2026-12-07 接线批：独立回复轮进时间线；头部
// 💬 N 徽标让折叠态可发现中途回复落点——展开即见「AI 中途说过什么」）。
const midReplyCount = computed(
  () => props.work.rounds.filter(r => r.mid_reply).length,
)

// --- 用时（live 每秒走表；落地取 ended_at_ms 定格）---
const nowTick = ref(Date.now())
let tickTimer: number | null = null
onMounted(() => {
  if (props.live) tickTimer = window.setInterval(() => (nowTick.value = Date.now()), 1000)
})
onBeforeUnmount(() => {
  if (tickTimer !== null) window.clearInterval(tickTimer)
})
const durationMs = computed(() => {
  const end = props.live ? Math.max(props.work.ended_at_ms, nowTick.value) : props.work.ended_at_ms
  return Math.max(0, end - props.work.started_at_ms)
})

function formatDuration(ms: number): string {
  const s = Math.floor(ms / 1000)
  if (s < 60) return `${s}秒`
  const m = Math.floor(s / 60)
  if (m < 60) return `${m}分${s % 60}秒`
  // ≥1h 保留秒（2026-11-25 与资源窗 fmtElapsed 同形状对齐：秒位常驻）。
  return `${Math.floor(m / 60)}时${m % 60}分${s % 60}秒`
}

function formatToolMs(ms: number): string {
  if (ms < 1000) return `${ms}ms`
  const s = ms / 1000
  return `${s % 1 === 0 ? s : s.toFixed(1)}s`
}

// --- spawn 行钻取（2026-11-06 B 档）：历史/落地态里子代理调用的钻取入口 ---
// 显示任务文本（替代原始参数 JSON），点击按任务文本匹配台账行 → 深链
// /executors?tab=subagents&focus=<id>；台账缺席（过旧被逐出/WS 未就绪）回落
// 执行单元页子代理 TAB。
const router = useRouter()
const { request } = useWSAPI()

function spawnTask(t: WorkToolEntry): string {
  return t.tool === 'spawn' ? spawnTaskFromArgs(t.args_preview ?? '') : ''
}

async function openSpawn(t: WorkToolEntry) {
  if (t.tool !== 'spawn') return
  const task = spawnTaskFromArgs(t.args_preview ?? '')
  if (!task) return
  // 截断伪影剥离：后端预览截断以 … 收尾（tool_event_hook truncate_chars），
  // 匹配前剥掉才能作为前缀命中台账行（展示侧保留 … = 诚实截断信号）。
  const needle = task.endsWith('…') ? task.slice(0, -1) : task
  let focus = ''
  try {
    const r = await request('subagents', 'list', {})
    const tasks = (r?.tasks as Array<{ id: string; task: string }>) || []
    const hit =
      tasks.find((x) => x.task === needle) || tasks.find((x) => !!needle && x.task.startsWith(needle))
    if (hit) focus = hit.id
  } catch { /* WS 未就绪——落台账页 */ }
  router.push(
    focus ? { path: '/executors', query: { tab: 'subagents', focus } } : { path: '/executors', query: { tab: 'subagents' } },
  )
}

// --- background_start 行（2026-11-06 后台进程实时输出）：内嵌迷你 live
// tail + 深链 /executors?tab=processes&focus=<id>。job_id 直接从
// result_preview 抽取
//（start 返回值带 job_id），无需查台账——spawn 需要文本匹配而这里
// id 是结构化的，两个钻取路径的差别是刻意的。tail 挂在行外（group
// 包裹），点击 tail 区域不会误触发行级深链。 -1 哨兵 = 无 tail。
function bgJob(t: WorkToolEntry): number {
  return t.tool === 'background_start' ? (jobIdFromPreview(t.result_preview ?? '') ?? -1) : -1
}

function openBg(t: WorkToolEntry) {
  const id = bgJob(t)
  if (id >= 0) router.push({ path: '/executors', query: { tab: 'processes', focus: String(id) } })
}

// 新内容到达（轮数或工具数增长，或注记轮补上收口回应）→ 通知宿主贴底
//（live 态才有意义；回应落在既有注记轮上——轮数不变，单独计入）。
watch(
  () =>
    props.work.rounds.length +
    props.work.rounds.reduce((n, r) => n + r.tools.length, 0) +
    props.work.rounds.reduce((n, r) => n + (r.steer_response ? 1 : 0), 0),
  () => {
    if (props.live) emit('grown')
  },
)
// B3：流式思考增量增长同样贴底（思考卡是 live 面的一部分；delta 合并窗
// ~64 字符/150ms 限频，不会逐字符触发）。
watch(
  () => props.liveThinking,
  () => {
    if (props.live) emit('grown')
  },
)
// 插话窗正文预览同族（2026-11-25）：预览卡增长同样贴底。
watch(
  () => props.steerLiveText,
  () => {
    if (props.live) emit('grown')
  },
)
// 插话处理中指示（2026-11-25）：注记轮未收口（无 steer_response）= 插话
// 正在被处理——live 态渲染活动指示（非流式模型无正文增量也有反馈，不再
// 「⚡ 之后大段空白」）。落地态不渲染（历史回看注记轮恒已收口或轮已终局）。
const steerProcessing = computed(
  () => props.live && props.work.rounds.some(r => r.steer_note && !r.steer_response),
)

// --- exec 执行中输出尾窗（2026-11-08 ToolOutput 实时流）---
// 内容级签名（不能用长度：稳态替换窗恒 2048 字符，长度不变内容在换）。
// 变化 → 贴底信号 + 尾窗滚动条钉底（最新输出永远可见）。
const liveTailSig = computed(() =>
  props.work.rounds.flatMap(r => r.tools).map(t => t.live_tail ?? '').join('\u0000'),
)
const bodyEl = ref<HTMLElement | null>(null)
watch(liveTailSig, () => {
  if (props.live) emit('grown')
  nextTick(() => {
    bodyEl.value?.querySelectorAll('.wt-live-tail').forEach(el => {
      el.scrollTop = el.scrollHeight
    })
  })
})
</script>

<template>
  <div class="wt-block" :class="{ live }">
    <button class="wt-header" type="button" @click="open = !open">
      <span class="wt-icon">⚒</span>
      <span class="wt-title">用时 {{ formatDuration(durationMs) }}</span>
      <span v-if="live" class="wt-badge wt-live"><span class="wt-dot"></span>进行中</span>
      <span v-if="steerCount" class="wt-badge wt-steer">⚡ {{ steerCount }}</span>
      <span v-if="midReplyCount" class="wt-badge wt-mid-reply">💬 {{ midReplyCount }}</span>
      <span v-if="thinkCount" class="wt-badge wt-think">💭 {{ thinkCount }}</span>
      <span v-if="runningCount" class="wt-badge wt-running">运行中 {{ runningCount }}</span>
      <span v-if="failedCount" class="wt-badge wt-failed">失败 {{ failedCount }}</span>
      <span v-if="work.truncated" class="wt-badge wt-truncated">已截断</span>
      <span class="wt-caret">{{ open ? '▾' : '▸' }}</span>
    </button>
    <div v-if="open" ref="bodyEl" class="wt-body">
      <template v-for="(r, ri) in work.rounds" :key="ri">
        <!-- B4（2026-11-09）轮内时序修正：思考 → 应答 → 操作（真实时间流
             顺序——思考先于叙述产生）。此前思考折叠卡排在叙述之后，与模型
             实际产出顺序相反。 -->
        <!-- 插话注入注记轮（2026-11-21 用户反馈改版：注记进「LLM 返回的
             过程」）——独立轮渲染在过程流内（claim 发生在上一轮工具之后、
             本轮内容之前），用户一眼看到自己的插话在哪里被消化、后续思考
             块的出现不再突兀。 -->
        <div v-if="r.steer_note" class="wt-steer-note">{{ r.steer_note }}</div>
        <!-- message 工具中途回复轮（2026-12-07 接线批）：独立回复轮渲染在
             过程流内（工具执行成功时刻投递），绿色系 = 「AI 的即时发言落点」
             ——区别于插话注记（琥珀 = 用户的话）/思考（紫）/工具（accent）。
             终局为空时该内容被收作正式终局（绿色段与终局回复同文，各归各
             载体——时间线是过程面，气泡是答案面）。 -->
        <div v-if="r.mid_reply" class="wt-mid-reply">
          <span class="wt-mid-reply-tag">💬 中途回复</span>
          <span class="wt-mid-reply-body">{{ r.mid_reply }}</span>
        </div>
        <!-- 插话处理窗中间面（2026-11-25 插话中间过程补全）：注记轮未收口
             且 live = 插话正在被处理。① 活动指示常驻（非流式模型无正文
             增量也有「在干活」的反馈）；② steerLiveText 非空 = provider
             正文流增长预览（边生成边长出来，回应落地后由下方 steer_
             response 接棒，预览让位——单份展示不双份）。窗口内仅一个
             未收口注记轮（后续插话排队不注入，后端原子性拍板），两行
             天然归属唯一活动窗口。
             2026-11-27 修复：条件必须含 r 本身（r.steer_note &&
             !r.steer_response）——steerProcessing 是全局窗口条件（some），
             此前直接挂在 per-round v-for 里令每一轮都渲染一条指示行，
             一条插话在多轮时间线下产生 N 个标记（回归锁
             WorkTimelineBlock.spec.ts 插话处理指示唯一性组）。 -->
        <div
          v-if="steerProcessing && r.steer_note && !r.steer_response"
          class="wt-steer-working"
        >
          <span class="wt-spinner"></span>
          <span>处理插话中…</span>
        </div>
        <div
          v-if="
            steerProcessing && r.steer_note && !r.steer_response && steerLiveText
          "
          class="wt-steer-live-text"
        >{{ steerLiveText }}</div>
        <!-- 插话专轮收口回应（2026-11-21 插话专轮批）：后端
             record_steer_response 反查最近未回注记轮——回应记在注记轮上，
             本行紧随注记行成对渲染（「我的插话 → 中间回应」相邻可读；注记轮
             恒为裸轮，无思考/工具夹层）。回应是模型的对话内容 → 主文本色
             （与 wt-round-text 同语义），标签头沿琥珀家族与注记成对。无注记
             轮的兜底轮（截断极端场景）由本行独立渲染。瞬态 receive 帧与落盘
             work 键两路同形。 -->
        <div v-if="r.steer_response" class="wt-steer-response">
          <span class="wt-steer-tag">⚡ 回应</span>
          <span class="wt-steer-response-body">{{ r.steer_response }}</span>
        </div>
        <!-- 思考链折叠卡（批次二）：原生 details 默认收起（用户决策：思考
             是可看不可刷的次级内容，65k 级长文不默认展开）；正文 pre-wrap，
             高度钳制滚动——万级 token 思考不撑爆时间线。 -->
        <details v-if="r.reasoning" class="wt-think">
          <summary>💭 思考过程</summary>
          <div class="wt-think-body">{{ r.reasoning }}</div>
        </details>
        <div v-if="r.text" class="wt-round-text">{{ r.text }}</div>
        <div
          v-for="t in r.tools"
          :key="t.call_id"
          class="wt-tool-group"
        >
          <div
            class="wt-tool"
            :class="{ 'wt-tool-spawn': t.tool === 'spawn', 'wt-tool-bg': t.tool === 'background_start' }"
            :title="t.args_preview || t.tool"
            :data-task="spawnTask(t)"
            @click="t.tool === 'spawn' ? openSpawn(t) : t.tool === 'background_start' ? openBg(t) : undefined"
          >
            <span class="wt-tool-status" :class="t.running ? 'is-running' : t.ok ? 'is-ok' : 'is-fail'">
              <span v-if="t.running" class="wt-spinner"></span>
              <template v-else>{{ t.ok ? '✓' : '✗' }}</template>
            </span>
            <span class="wt-tool-label">{{ toolLabel(t.tool) }}</span>
            <span v-if="spawnTask(t)" class="wt-tool-args wt-tool-task">{{ spawnTask(t) }}</span>
            <span v-else-if="t.args_preview" class="wt-tool-args">{{ t.args_preview }}</span>
            <span class="wt-tool-dur">{{ formatToolMs(t.duration_ms) }}</span>
          </div>
          <!-- exec 执行中输出尾窗（2026-11-08 ToolOutput 实时流）：仅
               running 且有尾窗时渲染——replacement 窗整体替换，终态由
               result_preview 接棒（Finished 清 live_tail）。 -->
          <div v-if="t.running && t.live_tail" class="wt-live-wrap">
            <pre class="wt-live-tail">{{ t.live_tail }}</pre>
            <div class="wt-live-meta">实时输出 · {{ t.live_total_bytes ?? 0 }}B</div>
          </div>
          <!-- background_start 内嵌迷你 live tail（compact：4KB 窗口 +
               「完整输出」深链 /executors?tab=processes&focus=<id>）；挂在行外——点击
               tail 不触发行级深链。job_id 抽取失败（截断伪影）= 无 tail
               诚实降级，行点击仍可深链台账页。 -->
          <ProcessOutputTail v-if="bgJob(t) >= 0" :job-id="bgJob(t)" compact />
        </div>
      </template>
      <!-- B3 流式思考卡：轮尚未发布的进行中思考（live 态专用 prop）。默认
           展开——「边想边长出来」是思考可看性的主视图（与已发布轮的折叠卡
           相反：那是有完整全文后的回看面）。轮发布（RoundText）即清 store
           缓冲，本卡让位给轮内折叠卡，单份展示不双份。 -->
      <details v-if="liveThinking" class="wt-think wt-think-live" open>
        <summary>💭 思考中<span class="wt-think-ellipsis">…</span></summary>
        <div class="wt-think-body">{{ liveThinking }}</div>
      </details>
    </div>
  </div>
</template>

<style scoped>
/* 复用 ChatPanel 工具卡/折叠条同款视觉语言（胶囊头部 + 浅字叙述体）。 */
.wt-block {
  margin-bottom: 6px;
}
.wt-header {
  display: inline-flex;
  align-items: center;
  gap: 6px;
  padding: 3px 10px;
  border: 1px solid var(--border);
  border-radius: 999px;
  background: var(--bg-elev, rgba(128, 128, 128, 0.06));
  color: var(--text-muted);
  font-size: var(--text-xs, 12px);
  cursor: pointer;
}
.wt-header:hover {
  color: var(--text);
  border-color: var(--accent);
}
.wt-icon {
  font-size: 11px;
}
.wt-caret {
  font-size: 10px;
}
.wt-badge {
  padding: 0 6px;
  border-radius: 999px;
  font-size: 10px;
  line-height: 16px;
}
.wt-live {
  color: var(--accent);
}
.wt-running {
  color: var(--accent);
  background: rgba(59, 130, 246, 0.12);
}
.wt-failed {
  color: #e05252;
  background: rgba(224, 82, 82, 0.12);
}
.wt-truncated {
  color: #c98a2b;
  background: rgba(201, 138, 43, 0.12);
}
/* 插话注入注记（2026-11-21 用户反馈改版）：头部计数徽标 + 过程流内注记
   行。琥珀暖色 = 「用户的插话落点」——区别于思考（紫）/工具（accent）/
   失败（红），一眼认出「我的插话在这里被消化」。 */
span.wt-badge.wt-steer {
  color: #c98a2b;
  background: rgba(201, 138, 43, 0.12);
}
.wt-steer-note {
  color: #c98a2b;
  background: rgba(201, 138, 43, 0.08);
  border-radius: 6px;
  padding: 2px 8px;
  font-size: var(--text-xs, 12px);
  line-height: 1.5;
  word-break: break-word;
}
/* 插话专轮收口回应（2026-11-21 插话专轮批）：注记行正下方成对渲染。回应
   是模型的中间对话内容 → 主文本色（wt-round-text 同语义），标签头沿琥珀
   家族与注记行成对可见。 */
.wt-steer-response {
  display: flex;
  gap: 6px;
  align-items: baseline;
  padding: 2px 8px;
  font-size: var(--text-sm, 13px);
  line-height: 1.5;
}
.wt-steer-tag {
  flex: none;
  color: #c98a2b;
  font-size: var(--text-xs, 12px);
}
.wt-steer-response-body {
  color: var(--text);
  white-space: pre-wrap;
  word-break: break-word;
}
/* 插话处理窗中间面（2026-11-25 插话中间过程补全）：活动指示 + 正文流
   增长预览。指示沿琥珀家族（与注记/回应成对）；预览卡形态随 live 思考
   卡（增长中内容 = 半透明 + pre-wrap），正文色让回应段保持唯一权威态。 */
.wt-steer-working {
  display: flex;
  gap: 6px;
  align-items: center;
  padding: 2px 8px;
  color: #c98a2b;
  font-size: var(--text-xs, 12px);
}
.wt-steer-working .wt-spinner {
  width: 12px;
  height: 12px;
  border-width: 2px;
}
.wt-steer-live-text {
  margin: 2px 8px 0;
  padding: 6px 8px;
  color: var(--text);
  opacity: 0.75;
  background: rgba(201, 138, 43, 0.05);
  border-radius: 6px;
  font-size: var(--text-sm, 13px);
  line-height: 1.55;
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 280px;
  overflow-y: auto;
}
/* message 工具中途回复（2026-12-07 接线批）：头部计数徽标 + 过程流内
   回复段。绿色系 = 「AI 的即时发言落点」（wt-tool-status.is-ok 同色族
   ——投递成功语义），区别于插话注记（琥珀 = 用户的话）。 */
span.wt-badge.wt-mid-reply {
  color: #4caf7d;
  background: rgba(76, 175, 125, 0.12);
}
.wt-mid-reply {
  display: flex;
  gap: 6px;
  align-items: baseline;
  padding: 2px 8px;
  background: rgba(76, 175, 125, 0.08);
  border-radius: 6px;
}
.wt-mid-reply-tag {
  flex: none;
  color: #4caf7d;
  font-size: var(--text-xs, 12px);
  white-space: nowrap;
}
.wt-mid-reply-body {
  color: var(--text);
  font-size: var(--text-sm, 13px);
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
}
/* 思考链（批次二 2026-10-31）：头部计数徽标 + 正文折叠卡。元素限定选择
   器——徽标 span 与 details 共用 wt-think 类名但形态不同。紫色系 = 「思
   考/推理」次级语义，与工具（accent）/失败（红）区分。2026-11-15 用户
   拍板：紫色升格为思考卡全程身份色——落地卡不再退灰（流式 0.45 浓档 =
   进行中，落地 0.3 淡档 = 已完成），正文/标题/hover 同走紫色相，静态
   回看行为（默认折叠、无动画）不变。 */
span.wt-think {
  color: #9b7fd4;
  background: rgba(155, 127, 212, 0.12);
}
details.wt-think {
  border: 1px solid rgba(155, 127, 212, 0.3);
  border-radius: 6px;
  padding: 2px 8px;
  font-size: var(--text-xs, 12px);
  color: #9b7fd4;
}
details.wt-think > summary {
  cursor: pointer;
  user-select: none;
  line-height: 1.6;
}
details.wt-think > summary:hover {
  color: #b39ae4;
}
/* 折叠正文：pre-wrap 原样保留模型思考的换行/缩进；高度钳制 + 滚动——
   65k 级思考展开后不撑爆时间线，也不截断内容（滚动能看全）。正文紫色
   （全程身份色，2026-11-15）：靠既有 opacity 0.9 自然柔一档，长文不刺眼。 */
.wt-think-body {
  white-space: pre-wrap;
  word-break: break-word;
  max-height: 240px;
  overflow-y: auto;
  line-height: 1.5;
  margin-top: 2px;
  padding: 4px 0 2px;
  border-top: 1px dashed rgba(155, 127, 212, 0.35);
  opacity: 0.9;
}
/* B3 流式思考卡（live）：轮未发布的增长中思考，默认展开 + 尾随省略号
   呼吸动画（进行中语义，与「运行中」徽标同族）；正文钳制滚动同轮内卡。 */
details.wt-think-live {
  border-color: rgba(155, 127, 212, 0.45);
}
details.wt-think-live > summary {
  color: #9b7fd4;
}
.wt-think-ellipsis {
  animation: wt-pulse 1.2s ease-in-out infinite;
}
.wt-dot {
  display: inline-block;
  width: 6px;
  height: 6px;
  margin-right: 4px;
  border-radius: 50%;
  background: var(--accent);
  animation: wt-pulse 1.2s ease-in-out infinite;
}
@keyframes wt-pulse {
  0%,
  100% {
    opacity: 1;
  }
  50% {
    opacity: 0.3;
  }
}
.wt-body {
  margin-top: 6px;
  padding: 6px 10px;
  border-left: 2px solid var(--border);
  display: flex;
  flex-direction: column;
  gap: 4px;
}
.wt-round-text {
  /* 中间轮叙述与正常回复同色（2026-11-13 用户反馈：muted 灰在明暗两套
     主题下都看不清；叙述是对话内容不是元数据，应继承主文本色）。 */
  color: var(--text);
  font-size: var(--text-sm, 13px);
  line-height: 1.5;
  white-space: pre-wrap;
  word-break: break-word;
  padding: 2px 0;
}
.wt-round-text + .wt-tool,
.wt-tool + .wt-round-text {
  margin-top: 2px;
}
.wt-tool {
  display: flex;
  align-items: center;
  gap: 6px;
  min-width: 0;
  font-size: var(--text-xs, 12px);
  color: var(--text-muted);
  padding: 1px 0;
}
.wt-tool-status {
  flex: none;
  width: 14px;
  text-align: center;
}
.wt-tool-status.is-ok {
  color: #4caf7d;
}
.wt-tool-status.is-fail {
  color: #e05252;
}
.wt-spinner {
  display: inline-block;
  width: 9px;
  height: 9px;
  border: 2px solid var(--accent);
  border-top-color: transparent;
  border-radius: 50%;
  animation: wt-spin 0.8s linear infinite;
  vertical-align: -1px;
}
@keyframes wt-spin {
  to {
    transform: rotate(360deg);
  }
}
.wt-tool-label {
  flex: none;
  color: var(--text);
}
.wt-tool-args {
  flex: 1 1 auto;
  min-width: 0;
  overflow: hidden;
  text-overflow: ellipsis;
  white-space: nowrap;
  font-family: var(--font-mono, monospace);
  font-size: 11px;
  opacity: 0.75;
}
.wt-tool-dur {
  flex: none;
  font-size: 10px;
  opacity: 0.7;
}
/* spawn 行钻取（2026-11-06 B 档）：可点 + 悬停标签提亮（点击按任务文本
   匹配台账行深链 /executors?tab=subagents&focus=<id>）。 */
.wt-tool-spawn {
  cursor: pointer;
}
.wt-tool-spawn:hover .wt-tool-label {
  color: var(--accent, #3b82f6);
}
.wt-tool-task {
  font-family: inherit;
  opacity: 0.85;
}
/* background_start 行（2026-11-06 后台进程实时输出）：可点深链同 spawn；
   group 包裹行 + 内嵌迷你 tail（tail 自带 margin-top）。 */
.wt-tool-group {
  display: flex;
  flex-direction: column;
}
.wt-tool-bg {
  cursor: pointer;
}
.wt-tool-bg:hover .wt-tool-label {
  color: var(--accent, #3b82f6);
}
/* exec 执行中输出尾窗（2026-11-08 ToolOutput 实时流）：等宽 pre-wrap +
   高度钳制滚动，watch 钉底——最新输出永远可见；meta 行字节计数。 */
.wt-live-wrap {
  margin: 2px 0 2px 20px;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}
.wt-live-tail {
  margin: 0;
  padding: 4px 8px;
  max-height: 160px;
  overflow-y: auto;
  font-family: var(--font-mono, monospace);
  font-size: 11px;
  line-height: 1.45;
  white-space: pre-wrap;
  word-break: break-word;
  color: var(--text-muted);
  background: var(--bg-elev, rgba(128, 128, 128, 0.05));
}
.wt-live-meta {
  padding: 2px 8px;
  border-top: 1px dashed var(--border);
  font-size: 10px;
  color: var(--text-muted);
  opacity: 0.75;
}
</style>
