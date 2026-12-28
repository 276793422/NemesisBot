<script setup lang="ts">
import { ref, watch } from 'vue'
import { useWSAPI } from '../../composables/useWSAPI'

// v3 批次 3（B8）：会话报文子页——会话 home `llm/` 直读快路径
// （sessions.llm_logs）。折叠面板：无 dir 列轮清单（降序 + 杂务尾缀
// 徽标），点轮拉该轮文件内容（单文件 2MB 封顶，超限后端截断回
// truncated:true）。全局时间流（logs.requests）维持现状零回归。

interface RoundEntry {
  name: string
  is_aux: boolean
  is_subagent: boolean
  files: string[]
}

interface RoundFile {
  name: string
  content: string
  truncated: boolean
}

const props = defineProps<{ session: string }>()

const { request } = useWSAPI()

const expanded = ref(false)
const loading = ref(false)
const rounds = ref<RoundEntry[]>([])
// 会话级缓存：切换回来时不重复拉取（报文是 append-only，会话详情生命
// 周期内够用——InjectionPanel 同纪律）。
const listCache = new Map<string, RoundEntry[]>()
const detailCache = new Map<string, RoundFile[]>()

const openRound = ref<string | null>(null)
const detailLoading = ref(false)
const detailFiles = ref<RoundFile[]>([])
const openFiles = ref<Record<string, boolean>>({})
// BUG-20261228-105：同会话快速连点两轮的乱序响应守卫（WSAPI 逐请求并发
// 派发，响应到达顺序不保证；kbLoadSeq 同款代次闸）。
let detailToken = 0

async function loadList() {
  if (listCache.has(props.session)) {
    rounds.value = listCache.get(props.session)!
    return
  }
  const sess = props.session
  loading.value = true
  try {
    const data = await request('sessions', 'llm_logs', { session_id: sess })
    if (sess !== props.session) return // 会话已切换：在途响应丢弃
    rounds.value = (data?.rounds ?? []) as RoundEntry[]
    listCache.set(sess, rounds.value)
  } catch {
    if (sess !== props.session) return
    rounds.value = []
  } finally {
    if (sess === props.session) loading.value = false
  }
}

async function openRoundDetail(name: string) {
  if (openRound.value === name) {
    openRound.value = null
    return
  }
  openRound.value = name
  const token = ++detailToken
  if (detailCache.has(`${props.session}:${name}`)) {
    const files = detailCache.get(`${props.session}:${name}`)!
    detailFiles.value = files
    // 与拉取路径同构：首文件默认展开（切会话回来 openFiles 已被重置）。
    openFiles.value = files.length ? { [files[0].name]: true } : {}
    // 缓存命中也要熄灯：前一轮在途期间连点本轮，在途 finally 不归本代次管。
    detailLoading.value = false
    return
  }
  const sess = props.session
  detailLoading.value = true
  try {
    const data = await request('sessions', 'llm_logs', { session_id: sess, dir: name })
    if (sess !== props.session) return // 会话已切换：在途响应丢弃
    const files = (data?.files ?? []) as RoundFile[]
    detailCache.set(`${sess}:${name}`, files)
    if (openRound.value !== name) return // 轮已切换：晚到响应只进缓存，不覆写展示
    detailFiles.value = files
    // 默认展开第一个文件（00.request.md 通常是用户消息，最有信息量）。
    openFiles.value = files.length ? { [files[0].name]: true } : {}
  } catch {
    if (sess !== props.session || openRound.value !== name) return
    detailFiles.value = []
  } finally {
    // 代次独占熄灯：旧代次不得熄灭新代次的 loading，会话闸在此不够用
    // （切换会话后在途响应的 finally 仍会跑，但不得卡死新会话的加载态）。
    if (token === detailToken) detailLoading.value = false
  }
}

watch(expanded, v => { if (v) void loadList() })
watch(
  () => props.session,
  () => {
    rounds.value = []
    openRound.value = null
    detailFiles.value = []
    openFiles.value = {}
    detailLoading.value = false // 切会话不留跨代次加载态（BUG-20261228-105）
    if (expanded.value) void loadList()
  },
)

function toggleFile(name: string) {
  openFiles.value = { ...openFiles.value, [name]: !openFiles.value[name] }
}

function roundLabel(name: string): string {
  // `{YYYY-MM-DD_HH-MM-SS.微秒}_{rand}[_aux]` → 取时间戳段展示。
  const ts = name.split('_').slice(0, 2).join(' ')
  return ts || name
}
</script>

<template>
  <div class="llm-rounds-panel">
    <button class="panel-toggle" @click="expanded = !expanded">
      <span class="toggle-icon">{{ expanded ? '▾' : '▸' }}</span>
      📡 LLM 报文
      <span v-if="rounds.length" class="toggle-count">{{ rounds.length }} 轮</span>
    </button>

    <div v-if="expanded" class="panel-body">
      <div v-if="loading" class="panel-hint">加载中…</div>

      <template v-else-if="rounds.length">
        <div v-for="r in rounds" :key="r.name" class="round-row">
          <button class="round-head" @click="openRoundDetail(r.name)">
            <span class="toggle-icon">{{ openRound === r.name ? '▾' : '▸' }}</span>
            <span class="round-no">{{ roundLabel(r.name) }}</span>
            <span v-if="r.is_aux" class="round-flag">🧹 压缩杂务</span>
            <span v-if="r.is_subagent" class="round-flag">🧩 子代理</span>
            <span class="round-meta">{{ r.files.length }} 个文件</span>
          </button>

          <div v-if="openRound === r.name" class="round-detail">
            <div v-if="detailLoading" class="panel-hint">加载中…</div>
            <template v-else>
              <div v-for="f in detailFiles" :key="f.name" class="file-block">
                <button class="file-toggle" @click="toggleFile(f.name)">
                  <span class="toggle-icon">{{ openFiles[f.name] ? '▾' : '▸' }}</span>
                  {{ f.name }}
                  <span v-if="f.truncated" class="trunc-flag" title="文件超过 2MB，内容未回传">✂️ 过大</span>
                </button>
                <pre v-if="openFiles[f.name]" class="file-content scrollable">{{ f.content }}</pre>
              </div>
              <div v-if="!detailFiles.length" class="panel-hint">该轮无文件</div>
            </template>
          </div>
        </div>
      </template>

      <div v-else class="panel-hint">该会话无 LLM 报文记录（未绑定会话或尚未产生调用）</div>
    </div>
  </div>
</template>

<style scoped>
.llm-rounds-panel {
  border-bottom: 1px solid var(--border-light);
  background: var(--bg-secondary);
}

.panel-toggle {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  width: 100%;
  padding: var(--space-2) var(--space-4);
  background: transparent;
  border: none;
  cursor: pointer;
  color: var(--text-secondary);
  font-size: var(--text-sm);
  text-align: left;
}

.panel-toggle:hover { color: var(--text-primary); background: var(--bg-hover); }

.toggle-icon { font-size: var(--text-xs); width: 12px; }

.toggle-count {
  margin-left: auto;
  color: var(--text-muted);
  font-size: var(--text-xs);
}

.panel-body {
  padding: var(--space-2) var(--space-4) var(--space-3);
  max-height: 280px;
  overflow-y: auto;
}

.panel-hint {
  color: var(--text-muted);
  font-size: var(--text-xs);
  padding: var(--space-1) 0;
}

.round-row {
  padding: var(--space-1) 0;
  border-bottom: 1px dashed var(--border-light);
}
.round-row:last-child { border-bottom: none; }

.round-head {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  width: 100%;
  background: transparent;
  border: none;
  cursor: pointer;
  padding: var(--space-1) 0;
  text-align: left;
}
.round-head:hover { color: var(--text-primary); }

.round-no {
  font-size: var(--text-sm);
  color: var(--text-primary);
  font-weight: 600;
  font-family: monospace;
}

.round-meta {
  margin-left: auto;
  font-size: var(--text-xs);
  color: var(--text-muted);
}

.round-flag {
  font-size: var(--text-xs);
  padding: 1px 6px;
  border-radius: var(--radius-sm);
  background: var(--accent-muted);
  color: var(--accent);
}

.round-detail {
  padding: var(--space-1) 0 var(--space-2) var(--space-4);
}

.file-block { margin-bottom: var(--space-1); }

.file-toggle {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  background: transparent;
  border: none;
  cursor: pointer;
  color: var(--text-secondary);
  font-size: var(--text-xs);
  font-family: monospace;
  padding: 2px 0;
  text-align: left;
}
.file-toggle:hover { color: var(--text-primary); }

.trunc-flag {
  padding: 1px 6px;
  border-radius: var(--radius-sm);
  background: rgba(245, 158, 11, 0.15);
  color: #d97706;
}

.file-content {
  margin: var(--space-1) 0 0;
  padding: var(--space-2);
  max-height: 200px;
  overflow: auto;
  background: var(--bg-primary);
  border: 1px solid var(--border-light);
  border-radius: var(--radius-sm);
  font-size: var(--text-xs);
  line-height: 1.45;
  white-space: pre-wrap;
  word-break: break-word;
}

.scrollable { overflow-y: auto; }
</style>
