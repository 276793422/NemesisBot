<script setup lang="ts">
// L8（devtool-upgrade 阶段 7）：PTY 内嵌终端（dashboard 终端 tab）。
//
// 后端：`/ws/pty`（nemesis-web/src/pty.rs，`terminal` feature +
// config `terminal.enabled` 双闸）。S26 首帧认证：连接后先发
// `{"type":"auth","token":...}` 文本帧，auth_ok 后 shell 才接通（协议
// 单一真相源 nemesis_utils::ws_first_auth）。协议：Binary 帧 = PTY 原始
// 字节；Text 帧 = control JSON（本页只发 resize；ping/pong 心跳可选）。
//
// 诚实边界（与后端模块头一致）：交互 shell 无法逐命令审批，信任级 =
// dashboard 登录用户；全部 I/O 审计落 `<workspace>/logs/terminal/`，
// **含回显的密码类输入**。
import { ref, onMounted, onUnmounted, nextTick } from 'vue'
import { Terminal } from '@xterm/xterm'
import { FitAddon } from '@xterm/addon-fit'
import '@xterm/xterm/css/xterm.css'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useAuthStore } from '../stores/auth'
import { wsUrl } from '../lib/appBase'
import { buildAuthFrame } from '../lib/wsAuthFrame'

const { request } = useWSAPI()
const toast = useToast()

const WELCOME =
  'NemesisBot 终端\r\n' +
  '信任级：dashboard 登录用户（交互 shell 不逐命令审批）。\r\n' +
  '全部输入/输出已审计（含回显的密码类输入）。\r\n\r\n'

const container = ref<HTMLDivElement | null>(null)
const status = ref<'disconnected' | 'connecting' | 'connected'>('disconnected')
// 终端启用开关（config.json terminal.enabled）。null = 配置读取失败（退回旧行为）。
// 后端 pty 闸每次 WS 升级 fresh-read config → 切换即生效，无需重启网关。
const terminalEnabled = ref<boolean | null>(null)
const toggling = ref(false)

async function loadTerminalConfig() {
  try {
    const cfg = await request('config', 'get')
    terminalEnabled.value = !!(cfg as { terminal?: { enabled?: boolean } } | null)?.terminal?.enabled
  } catch {
    terminalEnabled.value = null
  }
}

async function toggleTerminal(e: Event) {
  const box = e.target as HTMLInputElement
  if (terminalEnabled.value === null || toggling.value) return
  const next = !terminalEnabled.value
  toggling.value = true
  try {
    await request('config', 'set_field', { path: 'terminal.enabled', value: next })
    terminalEnabled.value = next
    if (next) {
      term?.writeln('\x1b[90m[终端已启用，正在连接…]\x1b[0m\r\n')
      connect()
    } else {
      disconnect()
      term?.writeln('\x1b[90m[终端已停用]\x1b[0m\r\n')
    }
  } catch (err: any) {
    // Vue :checked 对未变化的 vnode 值不回写 DOM——失败时手动回弹，
    // 否则勾选框视觉状态与真实配置脱节。
    box.checked = terminalEnabled.value === true
    toast.error('切换失败: ' + (err?.message ?? err))
  } finally {
    toggling.value = false
  }
}

let ws: WebSocket | null = null
let term: Terminal | null = null
let fit: FitAddon | null = null
let resizeObserver: ResizeObserver | null = null
let disposed = false
// S26 首帧认证窗口闸：auth_ok 前任何业务帧（resize/键盘输入）都会被服务
// 端按 auth 失败计数（3 次断开，Binary 同计）——resize 丢弃（auth_ok 后
// sendResize 补发最新尺寸）；键盘输入入队，auth_ok 后按序回放。
let ptyAuthed = false
let pendingInput: Uint8Array[] = []

function ptyToken(): string {
  // token 真相源 = auth store 的内存 token（本会话主 WS 正是用它通过认证）。
  // localStorage 仅为兜底。历史坑（2026-10-18）：plugin-ui __DASHBOARD_TOKEN__
  // 注入会话曾从不写 localStorage，只读兜底会拿到空/过期值 → /ws/pty 401；
  // 2026-11-13 起 autoLogin 成功也落盘（见 stores/auth.ts），空值窗口已闭，
  // 内存优先仍保留（取最新认证态，防 token 轮换后的旧值）。
  const auth = useAuthStore()
  return auth.token || localStorage.getItem('nemesisbot_auth_token') || ''
}

function ptyUrl(): string {
  // S26：URL 不携带任何凭据（query 参数零语义）——认证在连接内首帧完成。
  const backend = (window as any).__DASHBOARD_BACKEND__
  return backend ? 'ws://' + backend + '/ws/pty' : wsUrl('/ws/pty')
}

function sendResize() {
  if (!ws || ws.readyState !== WebSocket.OPEN || !ptyAuthed || !fit || !term) return
  try { fit.fit() } catch { /* 容器不可见时 fit 抛错，忽略 */ }
  ws.send(JSON.stringify({ type: 'resize', cols: term.cols, rows: term.rows }))
}

function connect() {
  if (ws && (ws.readyState === WebSocket.OPEN || ws.readyState === WebSocket.CONNECTING)) return
  status.value = 'connecting'
  ptyAuthed = false
  ws = new WebSocket(ptyUrl())
  ws.binaryType = 'arraybuffer'

  const sock = ws

  ws.onopen = () => {
    // S26 首帧认证：凭据在 auth 帧体，auth_ok 前不发任何业务帧
    sock.send(buildAuthFrame(ptyToken()))
  }

  ws.onmessage = (ev) => {
    if (typeof ev.data === 'string') {
      let frame: { type?: string } | null = null
      try { frame = JSON.parse(ev.data) } catch { return }
      if (frame?.type === 'auth_ok') {
        ptyAuthed = true
        status.value = 'connected'
        term?.writeln('')
        // 认证窗口内积压的键入按序回放（useWebSocket flushQueue 同款语义）
        while (pendingInput.length > 0) {
          const chunk = pendingInput.shift()
          if (chunk && sock.readyState === WebSocket.OPEN) sock.send(chunk)
        }
        sendResize()
      } else if (frame?.type === 'auth_err') {
        term?.write('\r\n\x1b[31m[认证被拒：凭据无效]\x1b[0m\r\n')
        sock.close()
      }
      // 其余 control JSON（pong 等）——本页只关心展示，忽略
      return
    }
    term?.write(new Uint8Array(ev.data))
  }

  ws.onclose = () => {
    ptyAuthed = false
    status.value = 'disconnected'
    term?.write('\r\n\x1b[90m[连接已断开]\x1b[0m\r\n')
  }

  ws.onerror = () => {
    status.value = 'disconnected'
  }
}

function disconnect() {
  if (ws) { ws.close(); ws = null }
  ptyAuthed = false
  // 手动断开 = 终结语义：旧积压不得经重连复活（useWebSocket disconnect 同款）
  pendingInput = []
  status.value = 'disconnected'
}

function clearScreen() {
  term?.clear()
  term?.write('\x1b[H\x1b[2J')
}

onMounted(async () => {
  await nextTick()
  if (!container.value || disposed) return
  term = new Terminal({
    cursorBlink: true,
    fontSize: 13,
    fontFamily: 'Consolas, "Courier New", monospace',
    theme: { background: '#141821', foreground: '#d4d4d4' },
    scrollback: 5000,
  })
  fit = new FitAddon()
  term.loadAddon(fit)
  term.open(container.value)
  term.writeln(WELCOME.replace(/\r\n/g, '\r\n'))
  term.onData((data) => {
    if (!ws || ws.readyState !== WebSocket.OPEN) return
    const bytes = new TextEncoder().encode(data)
    if (ptyAuthed) {
      ws.send(bytes)
    } else {
      // BUG-20261207-022：认证窗口键入入队等 auth_ok 回放——直发会被服务端按认证失败计数（3 键断连）
      pendingInput.push(bytes)
    }
  })
  // 容器尺寸变化 → fit + 通知 PTY resize
  resizeObserver = new ResizeObserver(() => sendResize())
  resizeObserver.observe(container.value)
  // 先读配置：未启用时不发起连接（避免必然失败的重连噪音）；读取失败退回旧行为
  await loadTerminalConfig()
  if (terminalEnabled.value !== false) connect()
})

onUnmounted(() => {
  disposed = true
  resizeObserver?.disconnect()
  resizeObserver = null
  disconnect()
  term?.dispose()
  term = null
})
</script>

<template>
  <div class="terminal-view">
    <div class="terminal-toolbar">
      <div class="terminal-title">
        <svg width="16" height="16" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2">
          <path d="M4 17l6-6-6-6M12 19h8" />
        </svg>
        <span>终端</span>
        <span class="terminal-status" :class="status">
          {{ status === 'connected' ? '已连接' : status === 'connecting' ? '连接中…' : (terminalEnabled === false ? '未启用' : '未连接') }}
        </span>
      </div>
      <div class="terminal-actions">
        <label class="terminal-switch" title="启用后可使用本机 shell（写入 config.json，立即生效）">
          <input
            type="checkbox"
            :checked="terminalEnabled === true"
            :disabled="toggling || terminalEnabled === null"
            @change="toggleTerminal"
          >
          <span>{{ terminalEnabled ? '已启用' : '启用终端' }}</span>
        </label>
        <button v-if="status !== 'connected'" class="terminal-btn" @click="connect">连接</button>
        <button v-else class="terminal-btn" @click="disconnect">断开</button>
        <button class="terminal-btn" @click="clearScreen">清屏</button>
      </div>
    </div>
    <div v-if="terminalEnabled === false" class="terminal-disabled-banner">
      终端功能当前未启用。打开右上角「启用终端」开关即可使用本机 shell（写入配置立即生效，无需重启网关；estop 急停会断开全部会话）。
    </div>
    <div ref="container" class="terminal-container"></div>
    <div class="terminal-footer">
      信任级：dashboard 登录用户（交互 shell 不逐命令审批）· 全部 I/O 审计于 workspace/logs/terminal/（含回显的密码类输入）
    </div>
  </div>
</template>

<style scoped>
.terminal-view {
  display: flex;
  flex-direction: column;
  height: 100%;
  min-height: 0;
}
.terminal-toolbar {
  display: flex;
  align-items: center;
  justify-content: space-between;
  padding: 8px 12px;
  border-bottom: 1px solid var(--border-color, #2a2f3a);
  flex-shrink: 0;
}
.terminal-title {
  display: flex;
  align-items: center;
  gap: 8px;
  font-weight: 600;
}
.terminal-status {
  font-size: 12px;
  font-weight: 400;
  padding: 2px 8px;
  border-radius: 10px;
  background: var(--bg-tertiary, #1d222c);
  color: var(--text-secondary, #8b93a3);
}
.terminal-status.connected { color: #2ecc71; }
.terminal-status.connecting { color: #f39c12; }
.terminal-actions { display: flex; gap: 8px; align-items: center; }
.terminal-switch {
  display: flex;
  align-items: center;
  gap: 6px;
  font-size: 12px;
  color: var(--text-secondary, #8b93a3);
  cursor: pointer;
  user-select: none;
}
.terminal-switch input { cursor: pointer; accent-color: var(--accent, #3b82f6); }
.terminal-switch input:disabled { cursor: not-allowed; opacity: 0.5; }
.terminal-disabled-banner {
  padding: 8px 12px;
  font-size: 12px;
  color: var(--text-secondary, #8b93a3);
  background: var(--bg-tertiary, #1d222c);
  border-bottom: 1px solid var(--border-color, #2a2f3a);
}
.terminal-btn {
  padding: 4px 12px;
  font-size: 12px;
  border: 1px solid var(--border-color, #2a2f3a);
  border-radius: 6px;
  background: transparent;
  color: var(--text-primary, inherit);
  cursor: pointer;
}
.terminal-btn:hover { background: var(--bg-tertiary, #1d222c); }
.terminal-container {
  flex: 1;
  min-height: 0;
  padding: 6px 8px;
  background: #141821;
}
.terminal-footer {
  flex-shrink: 0;
  padding: 6px 12px;
  font-size: 11px;
  color: var(--text-secondary, #8b93a3);
  border-top: 1px solid var(--border-color, #2a2f3a);
}
</style>
