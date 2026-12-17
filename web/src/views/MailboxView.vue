<script setup lang="ts">
// 邮箱页（邮件基础设施 B3，`mail` feature / VITE_FEATURE_MAIL 门控）：
// mail.* 命令的 Dashboard 管理面。
//
// 四 TAB 结构（2026-12-16 配置页化改造——配置从模态提升为正式面板）：
// 【收件箱】分库统计 + 地址 chips + 左列表右读信（notLoaded = 空态卡引导：
// 未装载态整组 TAB 不存在——2026-12-16 用户裁决，「先配好再装载」引导闭环
// 退役，配置面只在装载后出现；保存即生效三层语义兜住全流程）；
// 【收信地址】域名联动注册表单（域 ∉ local_domains 内联警示 + 一键跳服务端）；
// 【服务端】SMTP/POP3 配置 + 重启/停止服务；【发信客户端】出站配置 + 测试信。
//
// 生效语义（三层，后端 config_set 单点裁决）：
// 未装载 + 总闸开 = 热装载（勾选即用）；已装载 + 总闸开 = init 幂等重入刷
// 内存快照 + server_start 重启两面（保存即生效，免网关重启）；其余 = 重启
// 语义 note 透传。manual server_start/stop 供服务端 TAB 运维按钮。
//
// 实时性：SMTP 落信 → 插件 notify_mail_in → SSE `mailbox.updated` 广播 →
// 300ms 防抖静默刷新（数据换新不闪 loading，board-changed 同款纪律）；
// 发信回执走 `mail.sent`（toast 提示 message_id）。
//
// 降级：mail.* 数据面命令在槽空（插件未装载/总闸关）时后端诚实报错——
// TAB1 中央空态卡呈现（检查清单 + 重试）；config_get/config_set 先于句柄
// 闸——服务端/发信 TAB 在未装载态照常可配（先配好再装载引导闭环）。
import { ref, reactive, computed, watch, onMounted, onUnmounted } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { useToast } from '../composables/useToast'
import { useLoadError } from '../composables/useLoadError'
import LoadNotice from '../components/LoadNotice.vue'
import { on as onSSE, off as offSSE } from '../composables/useSSE'

const { request } = useWSAPI()
const toast = useToast()

interface MailItem {
  id: string
  mailbox: string
  seen: boolean
  from: string
  subject: string
  date: string
  message_id: string
  size: number
}
interface MailboxStat { mailbox: string; total: number; unread: number; bytes: number }
interface ServerFace { running: boolean; bind?: string; port?: number; tls?: boolean }
interface MailStatus { loaded: boolean; hint?: string; smtp?: ServerFace; pop3?: ServerFace }
interface ReadResult {
  meta: { id?: string; from?: string; subject?: string; date?: string; mailbox?: string }
  body: string
}

// ---- TAB 导航（未装载态整组 TAB 不存在——邮箱模块没装载就没有任何配置面；
//      装载（空态卡开关勾选热装载）后 TAB 出现，配置保存即生效） ----
type MailTab = 'inbox' | 'addresses' | 'server' | 'client' | 'public' | 'pubreceive'
const tab = ref<MailTab>('inbox')

const notLoaded = ref(false)
const status = ref<MailStatus | null>(null)
// booted = 首次状态探测完成（status 已落值）。mount 到 loadStatus 返回间的
// 窗口期整页静默（只剩标题）：notLoaded 初始 false，无此闸则未装载环境进页
// TAB bar 会先闪现一帧再消失——2026-12-16 用户裁决「TAB 不该展示，甚至不该
// 存在」的首帧残余违背。
const booted = computed(() => status.value !== null)
const stats = ref<MailboxStat[]>([])
const addresses = ref<string[]>([])
const defaultAddr = ref('')
const currentMailbox = ref('')   // '' = 默认主库
const unreadOnly = ref(false)
const items = ref<MailItem[]>([])
const loading = ref(false)
const selected = ref<ReadResult | null>(null)
const selectedId = ref('')

// ---- 写信表单 ----
const composeOpen = ref(false)
const composeTo = ref('')
const composeSubject = ref('')
const composeBody = ref('')
const sending = ref(false)

// ---- 地址注册管理（TAB2 内联表单；busy 函数闸 BUG-20261127-014） ----
const addrInput = ref('')
const addrBusy = ref(false)

// ---- 配置编辑态（TAB3/TAB4 内联；config_get/config_set 先于句柄闸） ----
const cfgBusy = ref(false)
const cfgSaving = ref(false)
const cfgPath = ref('')
const cfgLoadedOnce = ref(false)
// 读到的原始 config 整体保留：保存时以它为底只覆写表单管辖键——表单是
// 「已知键视图 + 未知键保留」，防整体落盘静默抹掉 notify 等表单外段。
const cfgRaw = ref<any>({})
// BUG-20261218-006：读失败 = 显式错误态 + 编辑/开关面停用（读不到现状就不许改）。
const { error: cfgLoadError, failed: cfgBlocked, run: runCfgLoad } = useLoadError()
const { error: switchLoadError, failed: switchBlocked, run: runSwitchLoad } = useLoadError()
// 扁平编辑态（嵌套键与表单互转集中在 applyToForm / formToConfig 两处，防散落）。
const cfg = reactive({
  enabled: false,
  smtpEnabled: false, smtpBind: '127.0.0.1', smtpPort: 2525,
  smtpDomains: '', smtpMaxMsgs: 20, smtpMaxRcptFails: 10, smtpIdle: 300,
  smtpTls: false, smtpTlsCert: '', smtpTlsKey: '',
  pop3Enabled: false, pop3Bind: '127.0.0.1', pop3Port: 1110,
  pop3User: '', pop3Pass: '', pop3Plaintext: false, pop3Idle: 600,
  pop3Tls: false, pop3TlsCert: '', pop3TlsKey: '',
  cliEnabled: false, cliHost: '', cliPort: 465,
  cliUser: '', cliPass: '', cliFrom: '', cliCa: '', cliTlsMode: 'auto',
  // 发信方式（direct=直投对方 MX，无需认证；relay=三方中继，需账号授权码）。
  // 缺省 direct：账号/密码/CA 三方才需要的字段直投态整组隐藏（少即是多）。
  cliSendMode: 'direct',
  cliEhlo: '',
  pubDkimEnabled: false, pubDkimDomain: '', pubDkimSelector: '', pubDkimKeyPath: '',
  srvEhloName: '',
})

// 进 TAB2/3/4 时幂等读盘上配置（TAB2 需要域名做联动警示；TAB3/4 需要表单底）。
async function ensureConfigLoaded() {
  if (cfgLoadedOnce.value) return
  cfgBusy.value = true
  try {
    const v: any = await runCfgLoad(() => request('mail', 'config_get'))
    if (cfgBlocked.value) return
    cfgPath.value = v?.path ?? ''
    cfgRaw.value = v?.config ?? {}
    applyToForm(cfgRaw.value)
    cfgLoadedOnce.value = true
  } finally {
    cfgBusy.value = false
  }
}

watch(tab, (t) => {
  if (t === 'addresses' || t === 'server' || t === 'client' || t === 'public' || t === 'pubreceive') void ensureConfigLoaded()
})

// 装载态翻转兜底：进入未装载（重试探测到 DLL 消失 / 热卸载）时 TAB 归位
// 收件箱——TAB bar 与各面板随 notLoaded 整体消失，tab 不得残留非收件箱值。
watch(notLoaded, (v) => {
  if (v) tab.value = 'inbox'
})

function applyToForm(c: any) {
  cfg.enabled = !!c.enabled
  cfg.smtpEnabled = !!c.smtp?.enabled
  cfg.smtpBind = c.smtp?.bind ?? '127.0.0.1'
  cfg.smtpPort = c.smtp?.port ?? 2525
  cfg.smtpDomains = Array.isArray(c.smtp?.local_domains) ? c.smtp.local_domains.join(', ') : (c.smtp?.local_domains ?? '')
  cfg.smtpMaxMsgs = c.smtp?.max_messages_per_connection ?? 20
  cfg.smtpMaxRcptFails = c.smtp?.max_rcpt_failures ?? 10
  cfg.smtpIdle = c.smtp?.idle_timeout_secs ?? 300
  cfg.smtpTls = !!c.smtp?.tls?.enabled
  cfg.smtpTlsCert = c.smtp?.tls?.cert_path ?? ''
  cfg.smtpTlsKey = c.smtp?.tls?.key_path ?? ''
  cfg.pop3Enabled = !!c.pop3?.enabled
  cfg.pop3Bind = c.pop3?.bind ?? '127.0.0.1'
  cfg.pop3Port = c.pop3?.port ?? 1110
  cfg.pop3User = c.pop3?.username ?? ''
  cfg.pop3Pass = c.pop3?.password ?? ''
  cfg.pop3Plaintext = !!c.pop3?.allow_plaintext_auth
  cfg.pop3Idle = c.pop3?.idle_timeout_secs ?? 600
  cfg.pop3Tls = !!c.pop3?.tls?.enabled
  cfg.pop3TlsCert = c.pop3?.tls?.cert_path ?? ''
  cfg.pop3TlsKey = c.pop3?.tls?.key_path ?? ''
  cfg.cliEnabled = !!c.client?.enabled
  cfg.cliHost = c.client?.smtp_host ?? ''
  cfg.cliPort = c.client?.smtp_port ?? 465
  cfg.cliUser = c.client?.username ?? ''
  cfg.cliPass = c.client?.password ?? ''
  cfg.cliFrom = c.client?.from ?? ''
  cfg.cliCa = c.client?.ca_cert_path ?? ''
  cfg.cliTlsMode = c.client?.tls_mode ?? 'auto'
  cfg.cliSendMode = c.client?.send_mode === 'relay' ? 'relay' : 'direct'
  cfg.cliEhlo = c.client?.ehlo_name ?? ''
  cfg.pubDkimEnabled = !!c.client?.dkim?.enabled
  cfg.pubDkimDomain = c.client?.dkim?.domain ?? ''
  cfg.pubDkimSelector = c.client?.dkim?.selector ?? ''
  cfg.pubDkimKeyPath = c.client?.dkim?.key_path ?? ''
  cfg.srvEhloName = c.smtp?.ehlo_name ?? ''
}

function formToConfig(): any {
  const c = JSON.parse(JSON.stringify(cfgRaw.value ?? {}))
  c.enabled = cfg.enabled
  c.smtp = {
    ...(c.smtp ?? {}),
    enabled: cfg.smtpEnabled,
    bind: cfg.smtpBind,
    port: cfg.smtpPort,
    // 中英文逗号/空白混排宽容拆分（用户手填常态）
    local_domains: cfg.smtpDomains.split(/[,，\s]+/).map((s: string) => s.trim()).filter(Boolean),
    tls: { enabled: cfg.smtpTls, cert_path: cfg.smtpTlsCert, key_path: cfg.smtpTlsKey },
    max_messages_per_connection: cfg.smtpMaxMsgs,
    max_rcpt_failures: cfg.smtpMaxRcptFails,
    idle_timeout_secs: cfg.smtpIdle,
    ehlo_name: cfg.srvEhloName,
  }
  c.pop3 = {
    ...(c.pop3 ?? {}),
    enabled: cfg.pop3Enabled,
    bind: cfg.pop3Bind,
    port: cfg.pop3Port,
    username: cfg.pop3User,
    password: cfg.pop3Pass,
    allow_plaintext_auth: cfg.pop3Plaintext,
    idle_timeout_secs: cfg.pop3Idle,
    tls: { enabled: cfg.pop3Tls, cert_path: cfg.pop3TlsCert, key_path: cfg.pop3TlsKey },
  }
  c.client = {
    ...(c.client ?? {}),
    enabled: cfg.cliEnabled,
    smtp_host: cfg.cliHost,
    smtp_port: cfg.cliPort,
    username: cfg.cliUser,
    password: cfg.cliPass,
    from: cfg.cliFrom,
    ca_cert_path: cfg.cliCa,
    tls_mode: cfg.cliTlsMode,
    send_mode: cfg.cliSendMode,
    ehlo_name: cfg.cliEhlo,
    // dkim 嵌套段同样「已知键视图 + 未知键保留」（嵌套 spread 同 client 段纪律）
    dkim: {
      ...(c.client?.dkim ?? {}),
      enabled: cfg.pubDkimEnabled,
      domain: cfg.pubDkimDomain,
      selector: cfg.pubDkimSelector,
      key_path: cfg.pubDkimKeyPath,
    },
  }
  return c
}

async function saveConfig(): Promise<boolean> {
  if (cfgBlocked.value) {
    toast.error('邮箱配置读取失败，暂不可保存——请先重试读取')
    return false
  }
  if (cfgSaving.value) return false
  cfgSaving.value = true
  try {
    // 生效语义后端单点裁决（note 响应驱动）：未装载+总闸开 = 热装载；已装载
    // = 刷新快照 + 服务面重启（保存即生效）；闭包缺席/停用 = 重启语义透传。
    const v: any = await request('mail', 'config_set', { config: formToConfig() })
    if (v?.load_error) {
      toast.error(`已保存；即时装载失败：${v.load_error}`)
    } else if (v?.restart_error) {
      toast.error(v?.note ?? '已保存；服务重启失败')
    } else {
      toast.success(v?.note ?? '配置已保存')
    }
    await loadAll()
    return true
  } catch (e: any) {
    toast.error(`保存失败：${e?.message ?? e}`)
    return false
  } finally {
    cfgSaving.value = false
  }
}

// ---- 服务端 TAB 运维按钮（manual restart/stop；server_start = 先停旧再按
// 盘上配置重绑的重启语义；stop 幂等全停） ----
const srvBusy = ref(false)

async function restartServers() {
  if (srvBusy.value) return
  srvBusy.value = true
  try {
    await request('mail', 'server_start', {})
    toast.success('服务已按当前配置重启')
    await loadStatus()
  } catch (e: any) {
    toast.error(`服务重启失败：${e?.message ?? e}`)
  } finally {
    srvBusy.value = false
  }
}

async function stopServers() {
  if (srvBusy.value) return
  if (!window.confirm('确认停止 SMTP/POP3 服务？停止期间不收信（配置保留）。')) return
  srvBusy.value = true
  try {
    await request('mail', 'server_stop', {})
    toast.success('服务已停止')
    await loadStatus()
  } catch (e: any) {
    toast.error(`停止失败：${e?.message ?? e}`)
  } finally {
    srvBusy.value = false
  }
}

// ---- TAB4 测试信（预填写信模态：完整走 client → SMTP relay → 收件库链路） ----
function sendTestMail() {
  composeTo.value = defaultAddr.value || ''
  composeSubject.value = '邮箱自检测试'
  composeBody.value = `这是一封自检测试信。\n发送时间：${new Date().toLocaleString()}\n验证出站发信链路（发信客户端 → SMTP → 收件库落信）。`
  composeOpen.value = true
}

// ---- 域名联动（TAB2：注册域 ∉ local_domains 内联警示 + 一键跳服务端） ----
const localDomains = computed<string[]>(() =>
  Array.isArray(cfgRaw.value?.smtp?.local_domains) ? cfgRaw.value.smtp.local_domains : [],
)

const addrDomainWarning = computed(() => {
  if (cfgBlocked.value) return ''
  const a = addrInput.value.trim().toLowerCase()
  if (!a.includes('@')) return ''
  const dom = a.split('@').pop() as string
  if (!localDomains.value.length) return '尚未配置收信域名——注册后仍收不到信'
  if (!localDomains.value.some((d) => d.trim().toLowerCase() === dom)) {
    return `域「${dom}」不在收信域名内——SMTP 投递将被 550 拒绝`
  }
  return ''
})

function goServerDomains() {
  tab.value = 'server'
}

// ---- 空态卡总闸直置开关（2026-11-20 热装载通路）----
// 未装载态最常见真因 = 总闸未开（enabled 缺省 false）。开关勾选 = 以盘上
// config 为底只覆写 enabled:true → 后端热装载（勾选即用，不等重启）；
// 取消勾选 = 只落盘（未装载态无运行面可停）。开关态来自盘上 config_get
// （空态卡出现时预取；配置面板保存后同步）。
const emptySwitch = ref(false)
const emptySwitchBusy = ref(false)

async function prefetchEmptySwitch() {
  const v: any = await runSwitchLoad(() => request('mail', 'config_get'))
  if (switchBlocked.value) return
  cfgRaw.value = v?.config ?? {} // 开关保存以盘上 config 为底（未知键保留）
  emptySwitch.value = !!cfgRaw.value?.enabled
}

async function toggleEmptySwitch(on: boolean) {
  if (emptySwitchBusy.value) return
  if (switchBlocked.value) {
    toast.error('邮箱配置读取失败，暂不可切换——请先重试读取')
    return
  }
  emptySwitchBusy.value = true
  try {
    const raw = JSON.parse(JSON.stringify(cfgRaw.value ?? {}))
    raw.enabled = on
    const v: any = await request('mail', 'config_set', { config: raw })
    if (on && v?.loaded) {
      toast.success('已启用并即时装载（热生效）')
      await loadAll() // 整页活：空态卡消失、邮箱可用
      return
    }
    if (on && v?.load_error) {
      // 装载失败（DLL 缺席/签名拒载等）——盘已保存，开关留在勾选态
      // （配置正确性已成立，原因不在总闸），错误弹 toast 引导。
      toast.error(`已保存；即时装载失败：${v.load_error}`)
      return
    }
    if (!on) {
      toast.success(v?.note ?? '已保存')
    } else {
      // on 且无 load_error 且未 loaded：闭包未注入形态（非 gateway 装配）
      // ——落盘已成立，重启生效。
      toast.success(v?.note ?? '已保存；重启网关后生效')
    }
  } catch (e: any) {
    toast.error(`保存失败：${e?.message ?? e}`)
    emptySwitch.value = !on // 失败回退开关视觉态
  } finally {
    emptySwitchBusy.value = false
  }
}

const mailboxOptions = computed(() => [
  { value: '', label: defaultAddr.value ? `默认主库（${defaultAddr.value}）` : '默认主库' },
  ...addresses.value.filter(a => a !== defaultAddr.value).map(a => ({ value: a, label: a })),
])

function mailboxLabel(m: string): string {
  if (!m) return '默认主库'
  return m
}

// 分库卡点击：默认主库归一化为 ''（与下拉 option value 对齐——默认库的
// option value 是 ''，赋具体地址会导致 select 无匹配显示空白），并显式
// 刷新列表（程序化赋值不触发 select 的 @change）。
function selectMailbox(m: string) {
  currentMailbox.value = m === defaultAddr.value ? '' : m
  loadList()
}

// 状态探测先行：缺席（loaded:false / 请求失败）时短路返回，不发其余三个
// 注定失败的请求（也消除并行竞态——loadList 失败先到时 notLoaded 尚未置位
// 会弹一次多余的「列信失败」toast）。重试恢复路径：status 恢复 loaded:true
// 后继续全量拉齐。
async function loadAll() {
  await loadStatus()
  if (notLoaded.value) {
    await prefetchEmptySwitch() // 空态卡总闸开关态（盘上 enabled 真值）
    return
  }
  await Promise.all([loadStats(), loadAddr(), loadList()])
}

// 服务端运行态（mail.status：槽空 = loaded:false 的 Ok，不进 catch）。
async function loadStatus() {
  try {
    const v: any = await request('mail', 'status')
    if (v?.loaded === false) {
      notLoaded.value = true
      status.value = v
      return
    }
    notLoaded.value = false
    status.value = { loaded: true, smtp: v?.smtp, pop3: v?.pop3 }
  } catch (e: any) {
    // status 正常不报错；兜底按未装载渲染。
    notLoaded.value = true
    status.value = { loaded: false, hint: e?.message ?? String(e) }
  }
}

async function loadStats() {
  try {
    const v: any = await request('mail', 'stats')
    notLoaded.value = false
    stats.value = (v?.mailboxes ?? []) as MailboxStat[]
  } catch (e: any) {
    notLoaded.value = true
  }
}

async function loadAddr() {
  try {
    const v: any = await request('mail', 'addr_list')
    addresses.value = (v?.addresses ?? []) as string[]
    defaultAddr.value = (v?.default ?? '') as string
  } catch {
    // 槽空时 stats 已置 notLoaded，这里静默
  }
}

async function loadList() {
  loading.value = true
  try {
    const v: any = await request('mail', 'list', {
      mailbox: currentMailbox.value,
      unread_only: unreadOnly.value,
      limit: 200,
      offset: 0,
    })
    items.value = (v?.items ?? []) as MailItem[]
    notLoaded.value = false
  } catch (e: any) {
    items.value = []
    if (!notLoaded.value) toast.error(`列信失败：${e?.message ?? e}`)
  } finally {
    loading.value = false
  }
}

async function openMessage(it: MailItem) {
  try {
    const v: any = await request('mail', 'read', { id: it.id })
    selected.value = { meta: v?.meta ?? {}, body: v?.body ?? '' } as ReadResult
    selectedId.value = it.id
    if (!it.seen) {
      // 打开即标已读（maildir new→cur 语义在插件侧；前端乐观刷新）。
      it.seen = true
      try { await request('mail', 'mark_read', { id: it.id }) } catch { /* 静默——列表已乐观更新 */ }
      loadStats()
    }
  } catch (e: any) {
    toast.error(`读信失败：${e?.message ?? e}`)
  }
}

async function markRead(it: MailItem) {
  // mark_read 是单向置读（插件侧无未读回置）；列表内已读信不再提供操作。
  try {
    await request('mail', 'mark_read', { id: it.id })
    it.seen = true
    loadStats()
  } catch (e: any) {
    toast.error(`标记失败：${e?.message ?? e}`)
  }
}

async function deleteMessage(it: MailItem) {
  if (!window.confirm(`确认删除邮件「${it.subject || it.id}」？删除不可恢复。`)) return
  try {
    await request('mail', 'delete', { id: it.id })
    toast.success('已删除')
    if (selectedId.value === it.id) { selected.value = null; selectedId.value = '' }
    loadList()
    loadStats()
  } catch (e: any) {
    toast.error(`删除失败：${e?.message ?? e}`)
  }
}

async function sendMail() {
  if (!composeTo.value.trim()) { toast.error('收件人不能为空'); return }
  sending.value = true
  try {
    const v: any = await request('mail', 'send', {
      to: composeTo.value.trim(),
      subject: composeSubject.value,
      body: composeBody.value,
    })
    toast.success(`已发送（message_id: ${v?.message_id ?? '?'}）`)
    composeOpen.value = false
    composeTo.value = ''
    composeSubject.value = ''
    composeBody.value = ''
    loadStats()
  } catch (e: any) {
    toast.error(`发送失败：${e?.message ?? e}`)
  } finally {
    sending.value = false
  }
}

function fmtSize(n: number): string {
  if (n < 1024) return `${n} B`
  if (n < 1024 * 1024) return `${(n / 1024).toFixed(1)} KB`
  return `${(n / 1024 / 1024).toFixed(1)} MB`
}

// ---- 地址注册管理（TAB2 内联表单） ----
async function addAddress() {
  // 函数内 busy 闸（BUG-20261127-014）：输入框 @keyup.enter 不经按钮的
  // :disabled——快速连按 Enter 会并发双发 addr_add。对齐 VaultView
  // runUnlockTest 同形态先例（按钮闸之外补函数闸）。
  if (addrBusy.value) return
  const address = addrInput.value.trim()
  if (!address) { toast.error('地址不能为空'); return }
  addrBusy.value = true
  try {
    await request('mail', 'addr_add', { address })
    toast.success(`已注册 ${address}`)
    addrInput.value = ''
    loadAddr()
    loadStats()
  } catch (e: any) {
    // 插件侧校验诚实报错回显（域不在 local_domains / 形态非法等）。
    toast.error(`注册失败：${e?.message ?? e}`)
  } finally {
    addrBusy.value = false
  }
}

async function removeAddress(a: string) {
  if (!window.confirm(`注销地址「${a}」？该地址将停止收信（信件保留不删除）。`)) return
  try {
    await request('mail', 'addr_remove', { address: a })
    toast.success(`已注销 ${a}`)
    if (currentMailbox.value === a) currentMailbox.value = ''
    loadAddr()
    loadList()
    loadStats()
  } catch (e: any) {
    toast.error(`注销失败：${e?.message ?? e}`)
  }
}

// ---- DKIM 一键密钥生成（TAB5 指南第 3 步；busy 函数闸同 addr_add 形态） ----
const dkimGenBusy = ref(false)
const dkimResult = ref<{
  key_path: string
  bits: number
  txt_host: string
  txt_value: string
  txt_segments: string[]
  // 生成时三格快照——回显卡展示的 DNS 记录以它为真相，启用按钮据此回填
  // 表单（防「生成后改表单再点启用」把 DNS 记录与配置 selector 错位）。
  gen_key_path: string
  gen_domain: string
  gen_selector: string
} | null>(null)

async function generateDkimKey() {
  if (dkimGenBusy.value) return
  const keyPath = cfg.pubDkimKeyPath.trim()
  const domain = cfg.pubDkimDomain.trim()
  const selector = cfg.pubDkimSelector.trim()
  // 表单三格现读直传（不依赖盘上配置——未保存也能生成）；插件侧另有
  // 覆盖护栏（私钥已存在 = 拒绝，防覆盖已发布 DNS 的密钥）。
  if (!keyPath) { toast.error('先在上方填「DKIM 私钥路径」'); return }
  if (!domain) { toast.error('先在上方填「签名域（d=）」'); return }
  if (!selector) { toast.error('先在上方填「选择器（s=）」'); return }
  dkimGenBusy.value = true
  try {
    const v: any = await request('mail', 'dkim_keygen', { key_path: keyPath, domain, selector })
    // 插件拒绝（覆盖护栏等）走 data.ok=false（response 层无 error 不 reject）
    // ——必须显式检查，否则假成功 + 空回显吞掉 err_msg。
    if (!v?.ok) {
      toast.error(`生成失败：${v?.err_msg ?? v?.error ?? '未知错误'}`)
      return
    }
    dkimResult.value = {
      key_path: v?.key_path ?? keyPath,
      bits: v?.bits ?? 2048,
      txt_host: v?.txt_host ?? '',
      txt_value: v?.txt_value ?? '',
      txt_segments: Array.isArray(v?.txt_segments) ? v.txt_segments : [],
      gen_key_path: keyPath,
      gen_domain: domain,
      gen_selector: selector,
    }
    dkimAutoEnabled.value = false
    toast.success(`密钥对已写入 ${keyPath}——按下方 DNS 记录去域名控制台发布`)
  } catch (e: any) {
    toast.error(`生成失败：${e?.message ?? e}`)
  } finally {
    dkimGenBusy.value = false
  }
}

// 生成后一键启用：按回显卡展示的生成时快照回填表单（domain/selector/key_path
// 与用户正看到的 DNS 记录一致）再 enabled=true 走既有保存即生效链路——不让
// 用户滚回上方找 checkbox 手动勾选再找保存按钮，也杜绝「生成后手滑改了表单
// 再点启用」导致 DNS 公钥与签名配置错位（全部验证失败退信）。密钥已落盘，
// 启用是唯一合理下一步。
const dkimAutoEnabled = ref(false)
async function enableDkimAfterGen() {
  if (cfgSaving.value || dkimGenBusy.value) return
  const snap = dkimResult.value
  if (snap) {
    cfg.pubDkimKeyPath = snap.gen_key_path
    cfg.pubDkimDomain = snap.gen_domain
    cfg.pubDkimSelector = snap.gen_selector
  }
  cfg.pubDkimEnabled = true
  if (await saveConfig()) dkimAutoEnabled.value = true
}

async function copyText(t: string, label = '内容') {
  try {
    await navigator.clipboard.writeText(t)
    toast.success(`${label}已复制`)
  } catch {
    toast.error('复制失败——请手动选择复制')
  }
}

// ---- SSE 实时刷新（mailbox.updated 防抖 300ms；mail.sent 回执 toast）----
let debounceTimer: ReturnType<typeof setTimeout> | null = null
function onMailboxUpdated() {
  if (notLoaded.value) return // 空态卡：无操作面可刷新，不发注定失败的请求
  if (debounceTimer !== null) clearTimeout(debounceTimer)
  debounceTimer = setTimeout(() => {
    debounceTimer = null
    loadList()
    loadStats()
  }, 300)
}
function onMailSent(data: any) {
  toast.success(`发信回执：${data?.to ?? ''}（${data?.message_id ?? ''}）`)
}
onSSE('mailbox.updated', onMailboxUpdated)
onSSE('mail.sent', onMailSent)

onMounted(loadAll)
onUnmounted(() => {
  offSSE('mailbox.updated', onMailboxUpdated)
  offSSE('mail.sent', onMailSent)
  if (debounceTimer !== null) clearTimeout(debounceTimer)
})
</script>

<template>
  <div class="page mailbox-page">
    <div class="page-header">
      <h1>邮箱</h1>
      <div v-if="!notLoaded && booted" class="header-actions">
        <button class="btn primary" @click="composeOpen = true">✉ 写信</button>
        <button class="btn" @click="loadAll">↻ 刷新</button>
      </div>
    </div>

    <!-- TAB bar（装载后渲染：未装载态整组 TAB 不存在——2026-12-16 用户裁决，
         「先配好再装载」引导闭环退役；流程 = 空态卡开关勾选热装载 → TAB 出现
         → 各 TAB 配置保存即生效，不需要先配后载。booted = 探测完成才渲染，
         mount 首帧窗口不得闪现 TAB） -->
    <div v-if="!notLoaded && booted" class="mail-tabs">
      <button class="mail-tab" :class="{ active: tab === 'inbox' }" @click="tab = 'inbox'">收件箱</button>
      <button class="mail-tab" :class="{ active: tab === 'addresses' }" @click="tab = 'addresses'">收信地址</button>
      <button class="mail-tab" :class="{ active: tab === 'server' }" @click="tab = 'server'">服务端</button>
      <button class="mail-tab" :class="{ active: tab === 'client' }" @click="tab = 'client'">发信客户端</button>
      <button class="mail-tab" :class="{ active: tab === 'public' }" @click="tab = 'public'">公网发信</button>
      <button class="mail-tab" :class="{ active: tab === 'pubreceive' }" @click="tab = 'pubreceive'">公网收信</button>
    </div>

    <!-- 插件缺席空态卡（未装载态唯一渲染面）：编译态（mail feature 裁掉）
         整页不存在；运行时缺席（DLL 缺席/总闸关/名册关）= 此卡引导；总闸开关
         勾选 = 后端热装载（勾选即用，不等重启——2026-11-20 热装载通路）；
         在场 = 完整邮箱（TAB 出现后到各 TAB 配置，保存即生效）。 -->
    <div v-if="notLoaded" class="mail-empty">
      <div class="empty-icon">✉</div>
      <h2>邮箱插件未装载</h2>
      <p class="empty-hint">{{ status?.hint || 'plugin_mail DLL 缺席、config.mail.json 总闸未开或插件名册未启用。' }}</p>
      <label class="empty-switch-row" :class="{ busy: emptySwitchBusy }">
        <input
          type="checkbox"
          data-test="mail-empty-switch"
          :checked="emptySwitch"
          :disabled="emptySwitchBusy || switchBlocked"
          @change="toggleEmptySwitch(($event.target as HTMLInputElement).checked)"
        />
        <span>启用邮箱插件（勾选即时装载，无需重启网关）</span>
      </label>
      <LoadNotice
        v-if="switchBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="switchLoadError"
        test-id="mail-switch-load-error"
        @retry="prefetchEmptySwitch"
      />
      <ul class="empty-checklist">
        <li>确认 <code>plugins/plugin_mail.dll</code>（exe 旁 plugins/ 目录）存在</li>
        <li>总闸 <code>config.mail.json</code> <code>{"enabled": true}</code>——上方开关勾选即自动写入并热装载</li>
        <li>插件名册 <code>config.plugin.native.json</code> 未将 plugin_mail 关闭（缺文件 = 默认启用）</li>
        <li>DLL / 名册修改需重启网关生效；总闸开关勾选即时生效</li>
      </ul>
      <p class="empty-next">启用成功后 TAB 出现——收信域名、发信客户端等都在各 TAB 配置，保存即生效。</p>
      <div class="empty-actions">
        <button class="btn primary" @click="loadAll">↻ 重试</button>
      </div>
    </div>

    <!-- 服务端运行态卡（SMTP 收信 / POP3 取信 各自 running/bind/port/tls）：
         tls 徽标 = STARTTLS（SMTP）或 POP3S；运行无 TLS 时小字「明文」提示
         （公网部署信号——后端准入闸已兜底，此处只做可感知）。四 TAB 共享顶置
         ——运行状态对收件/配置/发信都有意义。 -->
    <div v-if="!notLoaded && status" class="srv-strip">
      <div class="srv-card" :class="{ up: status.smtp?.running }">
        <span class="srv-dot">{{ status.smtp?.running ? '●' : '○' }}</span>
        <b>SMTP 收信</b>
        <template v-if="status.smtp?.running">
          <span class="srv-ep">{{ status.smtp.bind }}:{{ status.smtp.port }}</span>
          <span v-if="status.smtp.tls" class="srv-tls">🔒STARTTLS</span>
          <span v-else class="srv-plain">明文</span>
        </template>
        <span v-else class="srv-off">未启用（服务端 TAB 配置 smtp.enabled）</span>
      </div>
      <div class="srv-card" :class="{ up: status.pop3?.running }">
        <span class="srv-dot">{{ status.pop3?.running ? '●' : '○' }}</span>
        <b>POP3 取信</b>
        <template v-if="status.pop3?.running">
          <span class="srv-ep">{{ status.pop3.bind }}:{{ status.pop3.port }}</span>
          <span v-if="status.pop3.tls" class="srv-tls">🔒POP3S</span>
          <span v-else class="srv-plain">明文</span>
        </template>
        <span v-else class="srv-off">未启用（服务端 TAB 配置 pop3.enabled）</span>
      </div>
    </div>

    <!-- ======== TAB1 收件箱 ======== -->
    <template v-if="tab === 'inbox' && !notLoaded && booted">
      <!-- 状态条：分库统计 + 地址注册制 -->
      <div class="stat-strip">
        <div v-for="s in stats" :key="s.mailbox" class="stat-card" :class="{ active: currentMailbox === s.mailbox || (!currentMailbox && s.mailbox === defaultAddr) }" @click="selectMailbox(s.mailbox)">
          <div class="stat-name">{{ mailboxLabel(s.mailbox) }}</div>
          <div class="stat-nums">{{ s.total }} 封 <span v-if="s.unread" class="unread-badge">{{ s.unread }} 未读</span></div>
          <div class="stat-bytes">{{ fmtSize(s.bytes) }}</div>
        </div>
        <div v-if="!stats.length" class="stat-card empty">（未注册任何地址——到「收信地址」TAB 注册）</div>
      </div>
      <div v-if="addresses.length" class="addr-chips">
        <span class="chip" v-for="a in addresses" :key="a" :class="{ def: a === defaultAddr }" :title="a === defaultAddr ? '默认主库' : ''">
          {{ a }}<span v-if="a === defaultAddr"> ·默认</span>
          <button class="chip-x" title="注销该地址" @click="removeAddress(a)">×</button>
        </span>
      </div>

      <!-- 主区：列表 + 读信 -->
      <div class="mail-main">
        <div class="list-pane">
          <div class="list-tools">
            <select v-model="currentMailbox" @change="loadList" class="sel">
              <option v-for="o in mailboxOptions" :key="o.value" :value="o.value">{{ o.label }}</option>
            </select>
            <label class="chk"><input type="checkbox" v-model="unreadOnly" @change="loadList" /> 只看未读</label>
          </div>
          <div v-if="loading" class="muted pad">加载中…</div>
          <div v-else-if="!items.length" class="muted pad">（此库暂无邮件）</div>
          <div v-else class="mail-list">
            <div v-for="it in items" :key="it.id" class="mail-row" :class="{ unread: !it.seen, selected: selectedId === it.id }" @click="openMessage(it)">
              <span class="dot">{{ it.seen ? '' : '●' }}</span>
              <span class="from">{{ it.from }}</span>
              <span class="subject">{{ it.subject || '（无主题）' }}</span>
              <span class="date">{{ it.date }}</span>
              <button class="row-btn" title="标记已读" v-if="!it.seen" @click.stop="markRead(it)">✓</button>
              <button class="row-btn danger" title="删除" @click.stop="deleteMessage(it)">🗑</button>
            </div>
          </div>
        </div>

        <div class="reader-pane">
          <template v-if="selected">
            <div class="reader-head">
              <div class="reader-subject">{{ selected.meta.subject || '（无主题）' }}</div>
              <div class="reader-meta">
                发件人：{{ selected.meta.from || '?' }}
                <span v-if="selected.meta.date"> · {{ selected.meta.date }}</span>
                <span v-if="selected.meta.mailbox"> · 库：{{ mailboxLabel(selected.meta.mailbox || '') }}</span>
              </div>
            </div>
            <pre class="reader-body">{{ selected.body }}</pre>
          </template>
          <div v-else class="muted pad">← 从左侧选择一封邮件阅读</div>
        </div>
      </div>
    </template>

    <!-- ======== TAB2 收信地址 ======== -->
    <div v-if="tab === 'addresses' && !notLoaded && booted" class="panel addr-panel">
      <LoadNotice
        v-if="cfgBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="cfgLoadError"
        test-id="mailbox-config-load-error"
        @retry="ensureConfigLoaded"
      />
      <section class="cfg-sec">
        <h4>收信域名（决定哪些域的信投到本机）</h4>
        <div v-if="localDomains.length" class="domain-chips">
          <span class="chip" v-for="d in localDomains" :key="d">{{ d }}</span>
        </div>
        <p v-else-if="!cfgBlocked" class="cfg-note warn">尚未配置收信域名——SMTP 将拒绝全部投递（550）。</p>
        <button class="btn-link" @click="goServerDomains">→ 到服务端 TAB 管理域名</button>
      </section>
      <section class="cfg-sec">
        <h4>注册收信地址</h4>
        <div class="addr-form-row">
          <input
            v-model="addrInput"
            class="addr-input"
            type="text"
            placeholder="name@your.domain（域需已在上方面）"
            @keyup.enter="addAddress"
          />
          <button class="btn primary" :disabled="addrBusy" @click="addAddress">{{ addrBusy ? '注册中…' : '注册' }}</button>
        </div>
        <p v-if="addrDomainWarning" class="cfg-note warn">⚠ {{ addrDomainWarning }}——<button class="btn-link" @click="goServerDomains">去服务端添加域名</button></p>
        <p class="cfg-note">注册后即可经 SMTP 收信（RCPT 两级判定）与 POP3 认证取信。</p>
      </section>
      <section class="cfg-sec">
        <h4>已注册地址（{{ addresses.length }}）</h4>
        <div v-if="!addresses.length" class="cfg-note">（暂无——注册第一个地址后即可收信）</div>
        <div v-else class="addr-list">
          <div v-for="a in addresses" :key="a" class="addr-card" :class="{ def: a === defaultAddr }">
            <span class="addr-name">{{ a }}</span>
            <span v-if="a === defaultAddr" class="addr-badge">默认主库</span>
            <button class="row-btn danger" title="注销该地址" @click="removeAddress(a)">注销</button>
          </div>
        </div>
        <p class="cfg-note">首个注册地址 = 默认主库（agent 工具面与 POP3 免认证并集的缺省库）。注销只停收不删库。</p>
      </section>
    </div>

    <!-- ======== TAB3 服务端 ======== -->
    <div v-if="tab === 'server' && !notLoaded && booted" class="panel server-panel">
      <p class="cfg-path">{{ cfgPath || 'workspace/config/config.mail.json' }}</p>
      <div v-if="cfgBusy" class="muted pad">加载配置中…</div>
      <LoadNotice
        v-else-if="cfgBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="cfgLoadError"
        test-id="mailbox-config-load-error"
        @retry="ensureConfigLoaded"
      />
      <template v-else>
        <section class="cfg-sec">
          <h4>总闸</h4>
          <label class="chk-row"><input type="checkbox" v-model="cfg.enabled" /> 启用邮箱插件（总闸关闭 = 全部收发面停用）</label>
        </section>
        <section class="cfg-sec">
          <h4>SMTP 收信（外部邮件投递入口）</h4>
          <label class="chk-row"><input type="checkbox" v-model="cfg.smtpEnabled" /> 启用 SMTP 收信服务</label>
          <div class="cfg-grid">
            <label class="fld">绑定地址
              <input v-model="cfg.smtpBind" placeholder="127.0.0.1（公网收信改 0.0.0.0）" />
            </label>
            <label class="fld">端口
              <input v-model.number="cfg.smtpPort" type="number" min="1" max="65535" placeholder="2525" />
            </label>
            <label class="fld cfg-wide">收信域名（逗号分隔；空 = 拒绝全部投递）
              <input v-model="cfg.smtpDomains" placeholder="corp.example, mail.corp.example" />
            </label>
            <label class="fld">单连接投递上限
              <input v-model.number="cfg.smtpMaxMsgs" type="number" min="0" placeholder="20（0=不限）" />
            </label>
            <label class="fld">单连接 RCPT 拒绝上限
              <input v-model.number="cfg.smtpMaxRcptFails" type="number" min="0" placeholder="10（0=不限）" />
            </label>
            <label class="fld">会话空闲超时（秒）
              <input v-model.number="cfg.smtpIdle" type="number" min="0" placeholder="300（0=不限）" />
            </label>
          </div>
          <label class="chk-row"><input type="checkbox" v-model="cfg.smtpTls" /> STARTTLS（RFC 3207；需证书，配了才广告 250-STARTTLS）</label>
          <div class="cfg-grid" v-if="cfg.smtpTls">
            <label class="fld">证书路径（PEM）
              <input v-model="cfg.smtpTlsCert" placeholder="cert.pem" />
            </label>
            <label class="fld">私钥路径（PEM）
              <input v-model="cfg.smtpTlsKey" placeholder="key.pem" />
            </label>
          </div>
          <p class="cfg-note">配证书后装配失败将拒绝启动（fail-closed）；非回环绑址 + 明文形态会启动 WARN。证书生成方法见 docs/INFO 邮件互通配置样例。</p>
        </section>
        <section class="cfg-sec">
          <h4>POP3 取信（客户端拉取）</h4>
          <label class="chk-row"><input type="checkbox" v-model="cfg.pop3Enabled" /> 启用 POP3 取信服务</label>
          <div class="cfg-grid">
            <label class="fld">绑定地址
              <input v-model="cfg.pop3Bind" placeholder="127.0.0.1" />
            </label>
            <label class="fld">端口
              <input v-model.number="cfg.pop3Port" type="number" min="1" max="65535" placeholder="1110（995=标准 POP3S）" />
            </label>
            <label class="fld">认证用户名
              <input v-model="cfg.pop3User" placeholder="（空 = 免认证并集，仅限回环）" />
            </label>
            <label class="fld">认证密码
              <input v-model="cfg.pop3Pass" type="password" placeholder="（空 = 免认证）" />
            </label>
            <label class="fld">会话空闲超时（秒）
              <input v-model.number="cfg.pop3Idle" type="number" min="0" placeholder="600（0=不限）" />
            </label>
          </div>
          <label class="chk-row"><input type="checkbox" v-model="cfg.pop3Tls" /> POP3S 整面 implicit TLS（非回环必须；需证书）</label>
          <div class="cfg-grid" v-if="cfg.pop3Tls">
            <label class="fld">证书路径（PEM）
              <input v-model="cfg.pop3TlsCert" placeholder="cert.pem" />
            </label>
            <label class="fld">私钥路径（PEM）
              <input v-model="cfg.pop3TlsKey" placeholder="key.pem" />
            </label>
          </div>
          <label class="chk-row"><input type="checkbox" v-model="cfg.pop3Plaintext" /> 允许非回环明文认证（逃生阀；默认拒启，LAN 内网自担）</label>
        </section>
        <div class="panel-actions">
          <button class="btn primary" :disabled="cfgBusy || cfgSaving" @click="saveConfig">{{ cfgSaving ? '保存中…' : '保存（立即生效）' }}</button>
          <button class="btn" :disabled="srvBusy || notLoaded" @click="restartServers">{{ srvBusy ? '执行中…' : '↻ 重启服务' }}</button>
          <button class="btn" :disabled="srvBusy || notLoaded" @click="stopServers">■ 停止服务</button>
        </div>
      </template>
    </div>

    <!-- ======== TAB4 发信客户端 ======== -->
    <div v-if="tab === 'client' && !notLoaded && booted" class="panel client-panel">
      <p class="cfg-path">{{ cfgPath || 'workspace/config/config.mail.json' }}</p>
      <div v-if="cfgBusy" class="muted pad">加载配置中…</div>
      <LoadNotice
        v-else-if="cfgBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="cfgLoadError"
        test-id="mailbox-config-load-error"
        @retry="ensureConfigLoaded"
      />
      <template v-else>
        <section class="cfg-sec">
          <h4>出站发信（与【公网发信】TAB 同一组配置，两处编辑实时同步）</h4>
          <label class="chk-row"><input type="checkbox" v-model="cfg.cliEnabled" /> 启用出站发信</label>
          <div class="mode-row">
            <label class="chk-row"><input type="radio" value="direct" v-model="cfg.cliSendMode" /> <b>直投发信</b>——本机直连对方域 MX 投递，无需账号密码</label>
            <label class="chk-row"><input type="radio" value="relay" v-model="cfg.cliSendMode" /> <b>三方发信</b>——经中继服务商（QQ / 163 / SendGrid 等）提交，需登录账号 + 授权码</label>
          </div>
          <div class="cfg-grid">
            <label class="fld">{{ cfg.cliSendMode === 'direct' ? 'SMTP 服务器（对方域的 MX 主机）' : 'SMTP 服务器（服务商 SMTP）' }}
              <input v-model="cfg.cliHost" :placeholder="cfg.cliSendMode === 'direct' ? 'mx1.qq.com（nslookup -type=mx qq.com 查询）' : 'smtp.qq.com'" />
            </label>
            <label class="fld">端口
              <input v-model.number="cfg.cliPort" type="number" min="1" max="65535" :placeholder="cfg.cliSendMode === 'direct' ? '25（SMTP 投递标准端口）' : '465（implicit TLS）/ 587（STARTTLS）'" />
            </label>
            <label class="fld">TLS 连接模式
              <select v-model="cfg.cliTlsMode">
                <option value="auto">auto（按端口推断：25=STARTTLS 优先 / 465=直连 TLS，不广告则明文）</option>
                <option value="implicit">implicit（连接即 TLS，465 形态）</option>
                <option value="starttls">starttls（明文连接后升级；对端无 STARTTLS 则拒发）</option>
                <option value="plain">plain（全程明文，仅内网可信环境）</option>
              </select>
            </label>
            <template v-if="cfg.cliSendMode === 'relay'">
              <label class="fld">登录账号
                <input v-model="cfg.cliUser" placeholder="完整邮箱地址（如 12345@qq.com）" />
              </label>
              <label class="fld">登录密码 / 授权码
                <input v-model="cfg.cliPass" type="password" placeholder="QQ/163 用授权码（非登录密码）" />
              </label>
            </template>
            <label class="fld">发件人（From）
              <input v-model="cfg.cliFrom" :placeholder="cfg.cliSendMode === 'direct' ? 'bot@your.domain（你域名下的地址）' : '缺省 = 登录账号'" />
            </label>
            <label v-if="cfg.cliSendMode === 'relay'" class="fld">自定义 CA 证书（PEM）
              <input v-model="cfg.cliCa" placeholder="留空 = 公共根内置（公共邮箱直连）" />
            </label>
          </div>
          <p v-if="cfg.cliSendMode === 'direct'" class="cfg-note">直投只需四项：对方 MX、端口 25、TLS、发件人——投递不认证，账号密码用不上。DKIM 签名在【公网发信】TAB 配。</p>
          <p v-else class="cfg-note">QQ 邮箱：设置→账户→开启 SMTP 服务→生成授权码；163 同理。公共邮箱 CA 证书留空即可（内置公共根）。</p>
        </section>
        <div class="panel-actions">
          <button class="btn" :disabled="!defaultAddr" title="预填一封测试信走完整发信链路" @click="sendTestMail">✉ 发送测试信</button>
          <button class="btn primary" :disabled="cfgBusy || cfgSaving" @click="saveConfig">{{ cfgSaving ? '保存中…' : '保存（立即生效）' }}</button>
        </div>
      </template>
    </div>

    <!-- ======== TAB5 公网发信（直投）======== -->
    <div v-if="tab === 'public' && !notLoaded && booted" class="panel public-panel">
      <p class="cfg-path">{{ cfgPath || 'workspace/config/config.mail.json' }}</p>
      <div v-if="cfgBusy" class="muted pad">加载配置中…</div>
      <LoadNotice
        v-else-if="cfgBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="cfgLoadError"
        test-id="mailbox-config-load-error"
        @retry="ensureConfigLoaded"
      />
      <template v-else>
        <p class="panel-hint">
          <b>直投</b> = 不经中继服务商，本机直接连对方域的 MX 服务器投信。本插件协议面已备齐
          （EHLO 名可配 + DKIM 签名 + AUTH + 四种 TLS 模式）；能否送达取决于下方「信任面」——
          DNS 记录与端口放行需要你自己在域名服务商 / 机房 / 云控制台操作。
        </p>
        <section class="cfg-sec">
          <h4>直投发信参数（写进每封出站信）</h4>
          <div class="cfg-grid">
            <label class="fld cfg-wide">EHLO 名（邮件主机名，须与 PTR 反向解析一致）
              <input v-model="cfg.cliEhlo" placeholder="mx.your.domain" />
            </label>
            <label class="chk-row cfg-wide"><input type="checkbox" v-model="cfg.pubDkimEnabled" /> 启用 DKIM 签名（公网直投强烈建议——无签大概率进垃圾箱）</label>
            <label class="fld">签名域（d=）
              <input v-model="cfg.pubDkimDomain" placeholder="your.domain" />
            </label>
            <label class="fld">选择器（s=）
              <input v-model="cfg.pubDkimSelector" placeholder="nb" />
            </label>
            <label class="fld cfg-wide">DKIM 私钥路径（PEM，PKCS#8 / PKCS#1 均可；每次发信现读，换钥热生效）
              <input v-model="cfg.pubDkimKeyPath" placeholder="keys/dkim.priv.pem" />
            </label>
          </div>
          <p class="cfg-note">私钥文件缺失 / 签名失败 = 该信拒发（诚实报错，不做无签降级）。</p>
        </section>
        <section class="cfg-sec">
          <h4>发信连接参数（与【发信客户端】TAB 同一组配置，两处编辑实时同步）</h4>
          <div class="mode-row">
            <label class="chk-row"><input type="radio" value="direct" v-model="cfg.cliSendMode" /> <b>直投发信</b>——本机直连对方域 MX 投递，无需账号密码</label>
            <label class="chk-row"><input type="radio" value="relay" v-model="cfg.cliSendMode" /> <b>三方发信</b>——经中继服务商（QQ / 163 / SendGrid 等）提交，需登录账号 + 授权码</label>
          </div>
          <div class="cfg-grid">
            <label class="fld">{{ cfg.cliSendMode === 'direct' ? 'SMTP 服务器（对方域的 MX 主机）' : 'SMTP 服务器（服务商 SMTP）' }}
              <input v-model="cfg.cliHost" :placeholder="cfg.cliSendMode === 'direct' ? 'mx1.qq.com（nslookup -type=mx qq.com 查询）' : 'smtp.qq.com'" />
            </label>
            <label class="fld">端口
              <input v-model.number="cfg.cliPort" type="number" min="1" max="65535" :placeholder="cfg.cliSendMode === 'direct' ? '25（SMTP 投递标准端口）' : '465（implicit TLS）/ 587（STARTTLS）'" />
            </label>
            <label class="fld">TLS 连接模式
              <select v-model="cfg.cliTlsMode">
                <option value="auto">auto（按端口推断：25=STARTTLS 优先 / 465=直连 TLS，不广告则明文）</option>
                <option value="implicit">implicit（连接即 TLS）</option>
                <option value="starttls">starttls（明文连接后升级；对端无 STARTTLS 则拒发）</option>
                <option value="plain">plain（全程明文）</option>
              </select>
            </label>
            <template v-if="cfg.cliSendMode === 'relay'">
              <label class="fld">登录账号
                <input v-model="cfg.cliUser" placeholder="完整邮箱地址（如 12345@qq.com）" />
              </label>
              <label class="fld">登录密码 / 授权码
                <input v-model="cfg.cliPass" type="password" placeholder="QQ/163 用授权码（非登录密码）" />
              </label>
            </template>
            <label class="fld">发件人（From）
              <input v-model="cfg.cliFrom" :placeholder="cfg.cliSendMode === 'direct' ? 'bot@your.domain（你域名下的地址）' : '缺省 = 登录账号'" />
            </label>
          </div>
          <p v-if="cfg.cliSendMode === 'direct'" class="cfg-note">直投只需这四项：对方 MX、端口 25、TLS、发件人。投递不认证，账号密码字段不存在——不用管。</p>
          <p v-else class="cfg-note">三方中继 = 经服务商提交（免自建信誉）：服务商 SMTP + 授权码；QQ 邮箱在「设置→账户」开启 SMTP 并生成授权码，163 同理。</p>
        </section>
        <section class="cfg-sec">
          <h4>公网信任面六步（DNS 与端口，需你自己操作）</h4>
          <ol class="guide">
            <li><b>固定公网 IP + 出站 25 端口可用</b>
              <div class="why">动态 IP 与家宽出站 25 普遍被封——发出去石沉大海；先验证连通性（<code>Test-NetConnection mx1.qq.com -Port 25</code>），云厂商/运营商控制台申请解封 25 出站。</div>
            </li>
            <li><b>PTR 反向解析</b>：把 IP 反解为你的邮件主机名（IP 所属机房 / 云控制台设置，如 <code>mx.your.domain</code>）
              <div class="why">对方 MX 收信第一眼做 IP→名字反查，PTR 缺失或与 EHLO 名对不上 = 典型垃圾信特征。</div>
            </li>
            <li><b>生成 DKIM 密钥对并发布公钥 DNS</b>
              <div class="keygen-row">
                <button class="btn btn-xs" :disabled="dkimGenBusy" @click="generateDkimKey">{{ dkimGenBusy ? '生成中…' : '🔑 一键生成密钥对' }}</button>
                <span class="muted">按上方「签名域 / 选择器 / DKIM 私钥路径」生成 2048 位 RSA，私钥自动落盘，下方给出要发布的 DNS 记录。</span>
              </div>
              <div v-if="dkimResult" class="dkim-result">
                <div class="dkim-line">✅ RSA {{ dkimResult.bits }} 位密钥对已写入 <code>{{ dkimResult.key_path }}</code></div>
                <div class="dkim-line dkim-enable-row">
                  <button v-if="!dkimAutoEnabled" class="btn btn-xs primary" :disabled="cfgSaving" @click="enableDkimAfterGen">{{ cfgSaving ? '启用中…' : '✅ 启用 DKIM 签名并保存（直接生效）' }}</button>
                  <span v-else class="dkim-enabled-note">✅ DKIM 签名已启用并生效——下次发信即带签名</span>
                  <span v-if="!dkimAutoEnabled" class="muted">点按钮即把上方表单参数写入配置并启用，无需手动勾选</span>
                </div>
                <div class="dkim-line">TXT 记录主机名：<code>{{ dkimResult.txt_host }}</code>
                  <button class="btn btn-xs" @click="copyText(dkimResult.txt_host, '主机名')">复制</button>
                </div>
                <div class="dkim-line">记录值{{ dkimResult.txt_segments.length > 1 ? '（超 255 字符：DNS 控制台按多字符串分段粘贴，各段之间留一个空格）' : '（整条粘贴）' }}：</div>
                <div v-for="(seg, i) in dkimResult.txt_segments" :key="i" class="cmd-block seg-row">
                  <span class="seg-text">{{ seg }}</span>
                  <button class="btn btn-xs" @click="copyText(seg, '分段')">复制</button>
                </div>
              </div>
              <details class="manual-way">
                <summary>手工方式（openssl 自行生成）</summary>
                <div class="cmd-block">openssl genpkey -algorithm RSA -pkeyopt rsa_keygen_bits:2048 -out dkim.priv.pem</div>
                <div class="cmd-block">openssl rsa -in dkim.priv.pem -pubout -out dkim.pub.pem</div>
                <div>加一条 TXT 记录：主机名 <code>&lt;选择器&gt;._domainkey.your.domain</code>，值（公钥去头尾拼一行）：</div>
                <div class="cmd-block">v=DKIM1; k=rsa; p=&lt;dkim.pub.pem 里 base64 那段&gt;</div>
              </details>
              <div class="why">DKIM 给每封信盖防伪签名章；QQ / Gmail 收信时到 DNS 取你的公钥验签，过 = 信没被篡改且真来自你的域。</div>
            </li>
            <li><b>SPF 记录</b>：TXT 记录挂在 <code>your.domain</code>，值 <code>v=spf1 ip4:&lt;你的IP&gt; -all</code>
              <div class="why">声明「哪些 IP 有权替我发信」——没被 SPF 授权的来源发你的域名 = 收件方可直接拒。</div>
            </li>
            <li><b>DMARC 记录（可选）</b>：TXT 挂 <code>_dmarc.your.domain</code>，值 <code>v=DMARC1; p=none; rua=mailto:you@your.domain</code>
              <div class="why">告诉收件方 SPF / DKIM 都不过时怎么办；<code>p=none</code> 只观察不拒信，报告发到你邮箱，稳定后再收紧。</div>
            </li>
            <li><b>信誉养成</b>
              <div class="why">新 IP 没有历史，大厂先收进垃圾箱观察；保持低量、真实通信，逐步提升信誉。</div>
            </li>
          </ol>
        </section>
        <div class="panel-actions">
          <button class="btn primary" :disabled="cfgBusy || cfgSaving" @click="saveConfig">{{ cfgSaving ? '保存中…' : '保存（立即生效）' }}</button>
        </div>
      </template>
    </div>

    <!-- ======== TAB6 公网收信 ======== -->
    <div v-if="tab === 'pubreceive' && !notLoaded && booted" class="panel pubreceive-panel">
      <p class="cfg-path">{{ cfgPath || 'workspace/config/config.mail.json' }}</p>
      <div v-if="cfgBusy" class="muted pad">加载配置中…</div>
      <LoadNotice
        v-else-if="cfgBlocked"
        label="邮箱配置读取失败（mail.config_get）"
        :error="cfgLoadError"
        test-id="mailbox-config-load-error"
        @retry="ensureConfigLoaded"
      />
      <template v-else>
        <p class="panel-hint">
          让互联网上的邮箱（Gmail / QQ / 163…）能把信直接投进本机 SMTP：需要<b>域名 DNS 三条记录 + 25 端口入站放行</b>，
          再把收信域名和地址在本页注册。本机只收注册过的本域地址、绝不转发外域信——<b>不是 open relay</b>。
        </p>
        <section class="cfg-sec">
          <h4>服务端名（greeting / EHLO 应答标识）</h4>
          <div class="cfg-grid">
            <label class="fld cfg-wide">SMTP 服务端名（公网收信须与 PTR / A 记录一致；空 = mailbot）
              <input v-model="cfg.srvEhloName" placeholder="mx.your.domain" />
            </label>
          </div>
        </section>
        <section class="cfg-sec">
          <h4>收信服务面（与【服务端】TAB 同一组配置，两处编辑实时同步）</h4>
          <label class="chk-row"><input type="checkbox" v-model="cfg.smtpEnabled" /> 启用 SMTP 收信服务</label>
          <div class="cfg-grid">
            <label class="fld">监听地址
              <input v-model="cfg.smtpBind" placeholder="0.0.0.0（公网收信须放开回环限制）" />
            </label>
            <label class="fld">端口
              <input v-model.number="cfg.smtpPort" type="number" min="1" max="65535" placeholder="25（公网投递标准端口）" />
            </label>
            <label class="fld cfg-wide">收信域名（逗号分隔）
              <input v-model="cfg.smtpDomains" placeholder="your.domain" />
            </label>
            <label class="chk-row cfg-wide"><input type="checkbox" v-model="cfg.smtpTls" /> STARTTLS（公网收信强烈建议，需证书）</label>
          </div>
          <div class="cfg-grid" v-if="cfg.smtpTls">
            <label class="fld">证书路径（PEM）
              <input v-model="cfg.smtpTlsCert" placeholder="cert.pem（mx.your.domain 的证书，Let's Encrypt 可签）" />
            </label>
            <label class="fld">私钥路径（PEM）
              <input v-model="cfg.smtpTlsKey" placeholder="key.pem" />
            </label>
          </div>
          <p class="cfg-note">收信两道闸：域不在收信域名内、或收件地址未注册（下方注册），投递一律 550 拒——本机只收本域、绝不转发外域信，<b>不是 open relay</b>。</p>
        </section>
        <section class="cfg-sec">
          <h4>快速注册收信地址（完整管理——列表 / 注销 / 设默认，在【收信地址】TAB）</h4>
          <div class="addr-chips">
            <input
              class="addr-input"
              v-model="addrInput"
              :disabled="addrBusy"
              placeholder="xxx@your.domain"
              @keyup.enter="addAddress"
            />
            <button class="btn" :disabled="addrBusy || !addrInput.trim()" @click="addAddress">＋ 注册</button>
          </div>
          <p v-if="addrDomainWarning" class="cfg-note warn">{{ addrDomainWarning }}</p>
        </section>
        <section class="cfg-sec">
          <h4>公网收信准备（DNS 与端口，需你自己操作）</h4>
          <ol class="guide">
            <li><b>A 记录</b>：<code>mx.your.domain</code> → 你的公网 IP
              <div class="why">给邮件服务一个固定主机名——MX、PTR、证书都挂它。</div>
            </li>
            <li><b>MX 记录</b>：挂在 <code>your.domain</code>，指向 <code>mx.your.domain</code>，优先级 <code>10</code>
              <div class="why">别人发信到 xxx@your.domain 时，发件方靠 MX 查「该连哪台机器」——没有 MX 就无处投递。</div>
            </li>
            <li><b>PTR 反向解析</b>：公网 IP 反解为 <code>mx.your.domain</code>（IP 所属机房 / 云控制台设置）
              <div class="why">严格的收件方（包括我们自己）会反查发件 IP；缺 PTR 或与 A 记录对不上容易被拒。</div>
            </li>
            <li><b>25 端口入站放行</b>
              <div class="why">SMTP 投递固定打 25；云安全组 / 防火墙放行 TCP 25 入站。Linux 上 1024 以下属特权端口——systemd 服务加 <code>AmbientCapabilities=CAP_NET_BIND_SERVICE</code>，或以 root 启动后降权。</div>
            </li>
            <li><b>TLS 证书（强烈建议）</b>：准备 <code>mx.your.domain</code> 的 PEM 证书对（Let's Encrypt 免费签发），在上方「收信服务面」勾选 STARTTLS 并填证书路径
              <div class="why">Gmail 等发件方优先走加密投递；无 STARTTLS 时部分严格发件方降权或拒发。</div>
            </li>
            <li><b>注册收信域名与地址</b>：上方「收信服务面」<code>收信域名</code> 填 <code>your.domain</code>；「快速注册」填 <code>xxx@your.domain</code>
              <div class="why">两道闸：域不在收信域名或地址未注册，投递一律 550 拒收——这是我们不是 open relay 的根本。</div>
            </li>
          </ol>
          <p class="cfg-note warn">对端 SPF 验证（收信时验对方是否 SPF 授权）暂未实现，属后续版本计划；当前收信面不受影响。</p>
        </section>
        <div class="panel-actions">
          <button class="btn primary" :disabled="cfgBusy || cfgSaving" @click="saveConfig">{{ cfgSaving ? '保存中…' : '保存（立即生效）' }}</button>
        </div>
      </template>
    </div>

    <!-- 写信模态 -->
    <div v-if="composeOpen" class="modal-mask" @click.self="composeOpen = false">
      <div class="modal compose-modal">
        <h3>写信</h3>
        <label class="fld">收件人
          <input v-model="composeTo" type="text" placeholder="name@your.domain" />
        </label>
        <label class="fld">主题
          <input v-model="composeSubject" type="text" placeholder="（可空）" />
        </label>
        <label class="fld">正文
          <textarea v-model="composeBody" rows="10" placeholder="邮件正文…"></textarea>
        </label>
        <div class="modal-actions">
          <button class="btn" @click="composeOpen = false">取消</button>
          <button class="btn primary" :disabled="sending" @click="sendMail">{{ sending ? '发送中…' : '发送' }}</button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
/* 主题 token 全走 theme.css 真相源（--accent/--text/--text-muted/--border/
   --surface 族）——不引用 --nb-*（皮肤自定义名，主题态无定义点，静默吃
   fallback 是白底白字事故同款反模式）；亮色主题自动跟随。 */
.mailbox-page { display: flex; flex-direction: column; gap: 12px; height: 100%; overflow-y: auto; }
.page-header { display: flex; align-items: center; justify-content: space-between; }
.header-actions { display: flex; gap: 8px; }
.mail-tabs { display: flex; gap: 4px; border-bottom: 1px solid var(--border); }
.mail-tab { background: none; border: none; border-bottom: 2px solid transparent; cursor: pointer; padding: 8px 14px; font-size: var(--text-sm); color: var(--text-muted); }
.mail-tab:hover { color: var(--text); }
.mail-tab.active { color: var(--accent); border-bottom-color: var(--accent); font-weight: 600; }
.panel { display: flex; flex-direction: column; gap: 12px; }
.panel-hint { font-size: var(--text-sm); color: var(--text-muted); padding: var(--space-4); border: 1px dashed var(--border); border-radius: var(--radius-md); }
.panel-actions { display: flex; gap: var(--space-2); align-items: center; }
.btn-link { background: none; border: none; color: var(--accent); cursor: pointer; font-size: var(--text-sm); padding: 0; }
.btn-link:hover { text-decoration: underline; }
.stat-strip { display: flex; gap: 10px; flex-wrap: wrap; }
.stat-card { border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-2) var(--space-4); cursor: pointer; min-width: 140px; }
.stat-card.active { border-color: var(--accent); }
.stat-card.empty { color: var(--text-muted); cursor: default; }
.stat-name { font-weight: 600; font-size: var(--text-sm); }
.stat-nums { font-size: var(--text-xs); color: var(--text-secondary); }
.stat-bytes { font-size: 11px; color: var(--text-muted); }
.unread-badge { color: var(--accent); font-weight: 600; }
.addr-chips { display: flex; gap: 6px; flex-wrap: wrap; align-items: center; }
.chip { font-size: var(--text-xs); border: 1px solid var(--border); border-radius: var(--radius-full); padding: 2px 6px 2px 10px; color: var(--text-muted); display: inline-flex; align-items: center; gap: 4px; }
.chip.def { color: var(--accent); border-color: var(--accent); }
.chip-x { background: none; border: none; cursor: pointer; color: var(--text-muted); font-size: var(--text-sm); line-height: 1; padding: 0 2px; }
.chip-x:hover { color: var(--error); }
.domain-chips { display: flex; gap: 6px; flex-wrap: wrap; }
.srv-strip { display: flex; gap: 10px; flex-wrap: wrap; }
.srv-card { display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm); border: 1px solid var(--border); border-radius: var(--radius-md); padding: 6px var(--space-4); color: var(--text-muted); }
.srv-card.up { color: var(--text-secondary); }
.srv-dot { color: var(--text-muted); }
.srv-card.up .srv-dot { color: var(--success); }
.srv-ep { font-family: var(--font-mono); color: var(--accent); }
.srv-tls { font-size: 11px; color: var(--success); }
.srv-plain { font-size: 11px; color: var(--warning); }
.srv-off { font-size: var(--text-xs); color: var(--text-muted); }
.addr-form-row { display: flex; gap: var(--space-2); align-items: center; }
.addr-input { flex: 1; background: var(--bg-secondary); color: var(--text-secondary); border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 6px 10px; font-size: var(--text-sm); font-family: inherit; }
.addr-list { display: flex; flex-direction: column; gap: 6px; }
.addr-card { display: flex; align-items: center; gap: var(--space-2); border: 1px solid var(--border-light); border-radius: var(--radius-sm); padding: 6px 10px; font-size: var(--text-sm); }
.addr-card.def { border-color: var(--accent); }
.addr-name { font-family: var(--font-mono); color: var(--text-secondary); flex: 1; }
.addr-badge { font-size: 11px; color: var(--accent); border: 1px solid var(--accent); border-radius: var(--radius-full); padding: 1px 8px; }
.cfg-path { margin: 0; font-size: var(--text-xs); color: var(--text-muted); font-family: var(--font-mono); word-break: break-all; }
.cfg-sec { border: 1px solid var(--border-light); border-radius: var(--radius-md); padding: 10px 12px; display: flex; flex-direction: column; gap: 8px; }
.cfg-sec h4 { margin: 0; font-size: var(--text-sm); color: var(--text-secondary); }
.cfg-grid { display: grid; grid-template-columns: 1fr 1fr; gap: 8px 12px; }
.cfg-grid .fld input, .cfg-grid .fld select { width: 100%; box-sizing: border-box; }
.cfg-wide { grid-column: 1 / -1; }
.chk-row { display: flex; align-items: center; gap: 6px; font-size: var(--text-sm); color: var(--text-secondary); }
/* 发信方式 radio 组（直投/三方互斥）：竖排两行，行距紧凑贴卡片头 */
.mode-row { display: flex; flex-direction: column; gap: 6px; margin: 6px 0 10px; }
.cfg-note { margin: 0; font-size: var(--text-xs); color: var(--text-muted); }
.cfg-note.warn { color: var(--warning); }
/* 公网发信/收信指南（TAB5/TAB6）：步骤列表 + 命令块 */
.guide { margin: 0; padding-left: 18px; display: flex; flex-direction: column; gap: 8px; font-size: var(--text-sm); }
.guide li::marker { color: var(--accent); }
.guide .why { color: var(--text-muted); font-size: var(--text-xs); margin-top: 2px; }
.guide code, .cfg-note code { background: var(--surface-alt); border-radius: var(--radius-sm); padding: 1px 4px; font-family: var(--font-mono); font-size: var(--text-xs); }
.cmd-block { background: var(--surface-alt); border: 1px solid var(--border-light); border-radius: var(--radius-sm); padding: 6px 10px; font-family: var(--font-mono); font-size: var(--text-xs); white-space: pre-wrap; word-break: break-all; margin: 4px 0 0; color: var(--text-secondary); }
.keygen-row { display: flex; align-items: center; gap: 8px; margin-top: 4px; flex-wrap: wrap; }
.keygen-row .muted { color: var(--text-muted); font-size: var(--text-xs); }
.dkim-result { margin-top: 8px; padding: 8px 10px; background: var(--surface-alt); border: 1px solid var(--border-light); border-radius: var(--radius-sm); display: flex; flex-direction: column; gap: 6px; }
.dkim-line { font-size: var(--text-xs); color: var(--text-secondary); display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
.dkim-line code { word-break: break-all; }
.dkim-enable-row { padding: 2px 0; }
.dkim-enabled-note { color: var(--success, #2e9e5b); font-weight: 600; }
.seg-row { display: flex; align-items: flex-start; gap: 8px; }
.seg-row .seg-text { flex: 1; min-width: 0; }
.seg-row .btn { flex-shrink: 0; }
.manual-way { margin-top: 6px; font-size: var(--text-xs); color: var(--text-muted); }
.manual-way summary { cursor: pointer; color: var(--text-secondary); }
.manual-way[open] { padding: 4px 0 2px; }
.mail-main { display: grid; grid-template-columns: minmax(320px, 5fr) 7fr; gap: 12px; flex: 1; min-height: 320px; }
.list-pane, .reader-pane { border: 1px solid var(--border); border-radius: var(--radius-md); display: flex; flex-direction: column; overflow: hidden; }
.list-tools { display: flex; align-items: center; gap: 10px; padding: var(--space-2) 10px; border-bottom: 1px solid var(--border); }
.sel { background: var(--surface); color: var(--text-secondary); border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 4px var(--space-2); font-size: var(--text-sm); }
.chk { font-size: var(--text-sm); color: var(--text-muted); display: flex; align-items: center; gap: 4px; }
.mail-list { overflow-y: auto; flex: 1; }
.mail-row { display: flex; align-items: center; gap: var(--space-2); padding: var(--space-2) 10px; border-bottom: 1px solid var(--border-light); cursor: pointer; font-size: var(--text-sm); }
.mail-row:hover { background: var(--surface-hover); }
.mail-row.selected { background: var(--surface-active); }
.mail-row.unread .subject { font-weight: 700; color: var(--text); }
.mail-row .dot { width: 12px; color: var(--accent); flex: none; }
.mail-row .from { max-width: 180px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-muted); flex: none; }
.mail-row .subject { flex: 1; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; color: var(--text-muted); }
.mail-row .date { font-size: 11px; color: var(--text-muted); flex: none; }
.row-btn { background: none; border: none; cursor: pointer; font-size: var(--text-sm); padding: 2px 4px; color: var(--text-muted); }
.row-btn:hover { color: var(--text); }
.row-btn.danger:hover { color: var(--error); }
.reader-head { padding: 12px 14px; border-bottom: 1px solid var(--border); }
.reader-subject { font-size: var(--text-lg); font-weight: 700; color: var(--text); }
.reader-meta { font-size: var(--text-xs); color: var(--text-muted); margin-top: 4px; }
.reader-body { flex: 1; overflow-y: auto; padding: 14px; margin: 0; font-size: var(--text-sm); line-height: 1.6; white-space: pre-wrap; word-break: break-word; font-family: inherit; color: var(--text-secondary); }
.muted { color: var(--text-muted); }
.pad { padding: var(--space-4); font-size: var(--text-sm); }
.modal-mask { position: fixed; inset: 0; background: rgba(0,0,0,.55); display: flex; align-items: center; justify-content: center; z-index: 200; }
.modal { background: var(--surface); border: 1px solid var(--border); border-radius: 10px; padding: 18px; min-width: 420px; max-width: 640px; }
.compose-modal { display: flex; flex-direction: column; gap: 10px; width: min(640px, 92vw); }
.compose-modal h3 { margin: 0; }
.fld { display: flex; flex-direction: column; gap: 4px; font-size: var(--text-sm); color: var(--text-muted); }
.fld input, .fld textarea { background: var(--bg-secondary); color: var(--text-secondary); border: 1px solid var(--border); border-radius: var(--radius-sm); padding: 6px 10px; font-size: var(--text-sm); font-family: inherit; }
.modal-actions { display: flex; justify-content: flex-end; gap: var(--space-2); margin-top: 6px; }
.mail-empty { border: 1px dashed var(--border); border-radius: 10px; padding: 40px 24px; display: flex; flex-direction: column; align-items: center; gap: 10px; text-align: center; margin-top: var(--space-2); }
.mail-empty .empty-icon { font-size: 42px; opacity: .45; }
.mail-empty h2 { margin: 0; font-size: 17px; color: var(--text-secondary); }
.mail-empty .empty-hint { margin: 0; font-size: var(--text-sm); color: var(--text-muted); max-width: 560px; }
.mail-empty .empty-checklist { margin: 6px 0 2px; padding: 0; list-style: none; text-align: left; font-size: var(--text-sm); color: var(--text-muted); display: flex; flex-direction: column; gap: 6px; max-width: 560px; }
.mail-empty .empty-checklist code { font-size: var(--text-xs); color: var(--accent); word-break: break-all; }
.mail-empty .empty-next { margin: 0; font-size: var(--text-sm); color: var(--text-secondary); max-width: 560px; }
.mail-empty .empty-switch-row { display: flex; align-items: center; gap: 8px; font-size: var(--text-sm); color: var(--text-secondary); cursor: pointer; user-select: none; margin: 4px 0 2px; padding: 8px 14px; border: 1px solid var(--border); border-radius: var(--radius-sm); background: var(--bg-secondary); }
.mail-empty .empty-switch-row input { accent-color: var(--accent); width: 15px; height: 15px; cursor: pointer; }
.mail-empty .empty-switch-row.busy { opacity: .6; pointer-events: none; }
.mail-empty .empty-actions { display: flex; gap: var(--space-2); }
</style>
