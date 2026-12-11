<script setup lang="ts">
// 【启动web通道】卡片（M1.5 webchat 进程内通道批，2026-12-11）。
//
// 零配置入口：点站点按钮 = 写 enabled 真相源（webchat/config.toml）+
// config.json model_list 幂等补条目（protocol=webchat）+ 登录好即设为
// 默认通道（后端 webchat.enable，D5 缺省 set_default=true）+ 打开浏览器
// 窗口供登录。登录态由真实浏览器 profile 保留，后续轮次免登录直跑。
//
// 边界（写进卡片文案，不进聊天——D8）：
// - 需要宿主机有浏览器（Edge/Chrome）；通道走本机真实浏览器会话。
// - 引擎未装配（webchat feature 裁剪/headless 构建）= 卡片静默隐藏。
// - 新品牌接入 = 盘上放一份适配器 TOML 即出现新按钮（无需改 UI）。
import { ref, onMounted, onUnmounted } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'

interface WebChatSite {
  id: string
  name: string
  enabled: boolean
  url: string
  default_variant: string
  routable_variants: string[]
  model_ids: string[]
  login: string // ready | need_login | unknown | disabled
  login_hint: string | null
  is_default_model?: boolean
  // handler 投影：站点模型条目是否已在 config.json model_list 实际接入。
  // M1 默认 config 预置 deepseek enabled=true（独立网关首跑友好），但全新
  // 安装 model_list 无条目——动作面必须由 enabled && in_model_list 派生，
  // 否则「设为默认」会指向不存在的条目。
  in_model_list?: boolean
}

const { request } = useWSAPI()
const toast = useToast()

const visible = ref(false)
const sites = ref<WebChatSite[]>([])
const loading = ref(false)
// 逐站点在飞闸（enable 有浏览器冷启动墙钟，防连点双发）。
const busySite = ref<string | null>(null)

// 登录态自动跟随（2026-12-11 用户实测「徽标不自动变、要手动刷新页面」
// 根修）：有已接入但未就绪的站点时每 4s 实探一次（页面隐藏时暂停），
// ready 即停。探针是免费快照求值（引擎侧 2s 缓存），常驻轮询成本可忽略。
const POLL_MS = 4000
let pollTimer: number | null = null

async function refresh(probe = false, silent = false): Promise<boolean> {
  if (!silent) loading.value = true
  try {
    const out = await request('webchat', 'status', { probe })
    sites.value = Array.isArray(out?.sites) ? out.sites : []
    visible.value = true
    return true
  } catch {
    // webchat 引擎未装配（feature 裁剪 / gateway 未注入）——诚实隐藏。
    visible.value = false
    return false
  } finally {
    if (!silent) loading.value = false
  }
}

/// 挂载引导：首次失败（WS 未就绪等瞬态）重试一次再定隐藏——挂载窗口
/// 撞上连接建立就把卡片藏死 = 用户要手动刷新页面才见卡片（实测反馈）。
async function boot() {
  if (await refresh()) return
  await new Promise((r) => setTimeout(r, 1500))
  await refresh()
}

function pollTick() {
  if (document.hidden) return
  if (!sites.value.some((s) => wired(s) && s.login !== 'ready')) return
  void refresh(true, true)
}

/// 站点是否已实际接入（config.toml enabled && model_list 有条目）——
/// 卡片动作面的单一派生基。
function wired(s: WebChatSite): boolean {
  return s.enabled && s.in_model_list === true
}

function loginChip(s: WebChatSite): { text: string; cls: string } | null {
  if (!wired(s)) return null
  if (s.login === 'ready') return { text: '已登录', cls: 'wc-login-ok' }
  if (s.login === 'need_login') return { text: '未登录', cls: 'wc-login-warn' }
  return { text: '登录态未知', cls: 'wc-login-unknown' }
}

async function enableSite(s: WebChatSite) {
  busySite.value = s.id
  try {
    // 浏览器冷启动 + 登录探针有墙钟——给足超时（默认 30s 不够）。
    const out = await request('webchat', 'enable', { site: s.id }, 90000)
    if (out?.login === 'need_login') {
      toast.info(`${s.name} 已启用并设为默认通道——浏览器窗口已打开，请完成登录（登录态会保留，之后免登录直用）`, 8000)
    } else {
      toast.success(`${s.name} 已启用并设为默认通道`)
    }
    await refresh()
  } catch (e: any) {
    toast.error(`启用 ${s.name} 失败：${e?.message || e}`)
  } finally {
    busySite.value = null
  }
}

async function disableSite(s: WebChatSite) {
  const willLoseDefault = s.is_default_model
  const msg = willLoseDefault
    ? `停用 ${s.name} 将移除其模型条目，默认通道回落到剩余模型（若无其余模型则置空）。确定停用？`
    : `停用 ${s.name} 将移除其模型条目（登录态保留，可随时重新启用）。确定停用？`
  if (!confirm(msg)) return
  busySite.value = s.id
  try {
    await request('webchat', 'disable', { site: s.id })
    toast.success(`${s.name} 已停用`)
    await refresh()
  } catch (e: any) {
    toast.error(`停用 ${s.name} 失败：${e?.message || e}`)
  } finally {
    busySite.value = null
  }
}

async function setDefault(s: WebChatSite) {
  const target = s.model_ids?.[0]
  if (!target) return
  busySite.value = s.id
  try {
    await request('models', 'set_default', { name: target })
    toast.success(`默认通道已切到 ${s.name}`)
    await refresh()
  } catch (e: any) {
    toast.error(`切换默认通道失败：${e?.message || e}`)
  } finally {
    busySite.value = null
  }
}

onMounted(() => {
  pollTimer = window.setInterval(pollTick, POLL_MS)
  void boot()
})
onUnmounted(() => {
  if (pollTimer !== null) window.clearInterval(pollTimer)
})
</script>

<template>
  <div v-if="visible" class="card wc-card">
    <div class="card-header wc-header">
      <h3>启动web通道</h3>
      <span class="wc-hint">一键启用网页聊天站作为模型通道——点按钮自动配好一切并打开浏览器登录，登录好即默认通道</span>
      <button class="btn btn-sm" :disabled="loading" title="重新读取站点状态" @click="refresh(false)">刷新</button>
    </div>
    <div class="card-body wc-body">
      <div v-for="s in sites" :key="s.id" class="wc-site-row">
        <div class="wc-site-main">
          <span class="wc-site-name">{{ s.name }}</span>
          <span v-if="s.enabled && s.is_default_model" class="wc-badge wc-badge-default">默认通道</span>
          <span v-if="s.enabled && loginChip(s)" class="wc-badge" :class="loginChip(s)?.cls">{{ loginChip(s)?.text }}</span>
          <span v-if="s.login !== 'ready' && s.login_hint" class="wc-hint-text">{{ s.login_hint }}</span>
        </div>
        <div class="wc-site-actions">
          <button
            v-if="!wired(s)"
            class="btn btn-sm btn-primary"
            :disabled="busySite === s.id"
            @click="enableSite(s)"
          >
            <span v-if="busySite === s.id" class="spinner" style="width:12px;height:12px;"></span>
            {{ busySite === s.id ? '启用中…' : `启用 ${s.name}` }}
          </button>
          <template v-else>
            <button
              v-if="!s.is_default_model"
              class="btn btn-sm"
              :disabled="busySite === s.id"
              title="将此站点设为默认对话通道"
              @click="setDefault(s)"
            >设为默认</button>
            <button
              class="btn btn-sm"
              :disabled="busySite === s.id"
              title="实探登录态（只读检查——浏览器未开启时如实报告，不会拉起窗口）"
              @click="refresh(true)"
            >检查登录</button>
            <button class="btn btn-sm btn-danger" :disabled="busySite === s.id" @click="disableSite(s)">停用</button>
          </template>
        </div>
      </div>
      <div class="wc-footnote">
        需宿主机有浏览器（Edge / Chrome）；通道走本机真实浏览器会话，登录态落在专用 profile 中与日常浏览器互不影响。后续接入新站点会自动出现在这里。
      </div>
    </div>
  </div>
</template>

<style scoped>
.wc-card {
  margin-bottom: var(--space-4);
}
.wc-header {
  display: flex;
  align-items: baseline;
  gap: var(--space-3);
  flex-wrap: wrap;
}
.wc-header h3 {
  margin: 0;
}
.wc-hint {
  color: var(--text-secondary);
  font-size: 12px;
  flex: 1;
}
.wc-body {
  padding-top: var(--space-2);
}
.wc-site-row {
  display: flex;
  align-items: center;
  justify-content: space-between;
  gap: var(--space-3);
  padding: var(--space-2) 0;
  border-bottom: 1px solid var(--border-color);
  flex-wrap: wrap;
}
.wc-site-row:last-of-type {
  border-bottom: none;
}
.wc-site-main {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.wc-site-name {
  font-weight: 600;
}
.wc-badge {
  font-size: 11px;
  padding: 1px 8px;
  border-radius: 10px;
  border: 1px solid var(--border-color);
  color: var(--text-secondary);
}
.wc-badge-default {
  color: var(--success, #2e9e5b);
  border-color: currentColor;
}
.wc-login-ok {
  color: var(--success, #2e9e5b);
  border-color: currentColor;
}
.wc-login-warn {
  color: var(--warning, #c7811f);
  border-color: currentColor;
}
.wc-login-unknown {
  color: var(--text-secondary);
}
.wc-hint-text {
  color: var(--text-secondary);
  font-size: 12px;
}
.wc-site-actions {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  flex-wrap: wrap;
}
.wc-footnote {
  margin-top: var(--space-2);
  color: var(--text-secondary);
  font-size: 12px;
}
</style>
