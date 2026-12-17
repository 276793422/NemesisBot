<script setup lang="ts">
import { ref, computed, onMounted, onUnmounted, watch } from 'vue'
import { useWSAPI } from '../composables/useWSAPI'
import { on as sseOn, off as sseOff } from '../composables/useSSE'
import { addMessageHandler, removeMessageHandler } from '../composables/useWebSocket'
import { useToast } from '../composables/useToast'
import { useLoadError } from '../composables/useLoadError'
import LoadNotice from '../components/LoadNotice.vue'
import ModelInstallDialog from '../components/ModelInstallDialog.vue'

const { request } = useWSAPI()
const toast = useToast()

// --- State ---
const loading = ref(true)
const status = ref<any>(null)
const showConfig = ref(false)
const configContent = ref('')
// BUG-20261218-006：读失败 = 显式错误态 + 保存面停用（读不到现状就不许改）。
const { error: cfgLoadError, failed: cfgBlocked, run: runCfgLoad } = useLoadError()
const { error: vCfgLoadError, failed: vCfgBlocked, run: runVCfgLoad } = useLoadError()
const { error: rtLoadError, failed: rtBlocked, run: runRtLoad } = useLoadError()
const configExists = ref(false)
const setupProgress = ref('')

// Voice config
const selectedSpeaker = ref(45)
const volume = ref(50)
const speed = ref(1.0)
const captureDevice = ref('')
const playbackDevice = ref('')
const sttEnabled = ref(false)
const ttsEnabled = ref(false)
const punctEnabled = ref(false)
const aecEnabled = ref(false)

// 实时语音（realtime P1 G6）：config.chat.json 的 realtime 段，热生效。
// enabled 是主开关（ChatPanel 工具条同款）；子开关只在总开下有意义。
const rtEnabled = ref(false)
const rtStreamStt = ref(false)
const rtTwoPass = ref(true)
const rtTtsRelay = ref(false)
const rtBargeIn = ref(false)
const rtSpokenForm = ref(false)
const rtVoicePrompt = ref(false)
// 流式 STT 模型在位（engine_status 探测；只探测不下载）
const sttStreamReady = ref(false)
// AEC 进阶参数：房间预设映射到 filter_length（16kHz 下的采样数）。改后重启 STT 生效。
const aecAdvancedOpen = ref(false)
const aecFilterLength = ref(8192) // 与后端 DEFAULT_FILTER_LENGTH 对齐
const aecPreprocess = ref(true)

// 房间类型预设：filter_length（采样数）≈ 回声尾 ms × 16
const AEC_ROOM_PRESETS = [
  { key: 'small', label: '小房间', filterLength: 4096, ms: 256 },
  { key: 'normal', label: '普通房间', filterLength: 8192, ms: 512 },
  { key: 'large', label: '空旷大房', filterLength: 16384, ms: 1024 },
] as const
// 当前值命中的预设（没命中说明值被手动改过，按钮组不高亮）
const aecCurrentRoomKey = computed(() => {
  const found = AEC_ROOM_PRESETS.find((p) => p.filterLength === aecFilterLength.value)
  return found ? found.key : ''
})
const aecCurrentRoomMs = computed(() => Math.round(aecFilterLength.value / 16))
function selectAecRoom(filterLength: number) {
  aecFilterLength.value = filterLength
}

// TTS test
const ttsText = ref('')
const ttsPlaying = ref(false)

// STT test
const sttRunning = ref(false)
const sttResults = ref<string[]>([])

// Devices
const inputDevices = ref<any[]>([])
const outputDevices = ref<any[]>([])

// Speakers
const speakers = ref<any[]>([])

// Speaker verification (voiceprint)
const speakerEngineEnabled = ref(false)
const speakerThreshold = ref(0.65)
const silenceTimeout = ref(3.0)
const voiceDialogueActive = ref(false)
const speakerRegistered = ref<string[]>([])
const speakerRegistering = ref(false)
const speakerRegisterName = ref('owner')
const speakerRegisterElapsed = ref(0)
let _registerTimer: ReturnType<typeof setInterval> | null = null
const speakerTesting = ref(false)
const speakerTestResults = ref<{ text: string; similarity: number; matched: boolean }[]>([])

const VOICEPRINT_TEXT = `御街行  土世界
重重稼穑连天外，无金出，无水溉。点点阴火透幽玄，残木唯存灰蔼。借此幽火，抚耀残木，再待参天开。
命如朽壤天上来，稼穑破，多滞碍。幸得玄术镇灵台，师言机缘犹在。地利不及，天时不至，静待亦何奈。`

// SSE handler ref for cleanup
let _onSetupProgress: ((data: any) => void) | null = null
let _wsHandler: ((data: any) => void) | null = null

function formatSize(bytes: number | null | undefined): string {
  if (!bytes) return ''
  if (bytes >= 1024 * 1024) return (bytes / (1024 * 1024)).toFixed(1) + ' MB'
  if (bytes >= 1024) return (bytes / 1024).toFixed(0) + ' KB'
  return bytes + ' B'
}

// --- Data loading ---

async function loadStatus() {
  try {
    status.value = await request('voice', 'status')
  } catch (e: any) {
    toast.error('环境检测失败: ' + e)
  }
}

async function loadDevices() {
  try {
    const data = await request('voice', 'devices')
    inputDevices.value = data?.input || []
    outputDevices.value = data?.output || []
  } catch (e: any) {
    // Non-critical, ignore
  }
}

async function loadSpeakers() {
  try {
    const data = await request('voice', 'speakers')
    speakers.value = data?.speakers || []
  } catch (e: any) {
    // Non-critical
  }
}

async function loadConfig() {
  const data = await runCfgLoad(() => request('voice', 'config_get'))
  if (cfgBlocked.value) return
  configExists.value = data?.exists || false
  configContent.value = data?.content || ''
}

async function loadAll() {
  loading.value = true
  await Promise.all([loadStatus(), loadDevices(), loadSpeakers(), loadConfig()])
  loading.value = false
}

// --- Actions ---

async function checkEnv() {
  try {
    status.value = await request('voice', 'check')
    toast.success('环境检查完成')
  } catch (e: any) {
    toast.error('检查失败: ' + e)
  }
}

async function oneClickSetup() {
  setupProgress.value = '正在安装...'
  try {
    await request('voice', 'setup', undefined, 0)
    toast.success('一键安装完成')
    setupProgress.value = ''
    await loadStatus()
  } catch (e: any) {
    toast.error('安装失败: ' + e)
    setupProgress.value = ''
  }
}

async function stopSetup() {
  try {
    await request('voice', 'stop_setup')
    setupProgress.value = ''
    toast.success('已停止安装')
  } catch (e: any) {
    toast.error('停止失败: ' + e)
  }
}

async function installRuntime() {
  setupProgress.value = '正在安装运行库...'
  try {
    await request('voice', 'install_runtime', undefined, 0)
    toast.success('运行库安装完成')
    setupProgress.value = ''
    await loadStatus()
  } catch (e: any) {
    toast.error('运行库安装失败: ' + e)
    setupProgress.value = ''
  }
}

// --- 模型设置弹窗（2026-10-25）---
// 每行【设置】开弹窗（可选变体安装 + 设为当前）；AEC 是库非模型，保留直装。
const dialogModel = ref<{ category: string; label: string } | null>(null)
function openModelDialog(category: string, label: string) {
  dialogModel.value = { category, label }
}
// 弹窗内安装/设为当前都可能改变 status 投影（ready/current/installed）→ 重拉
async function onDialogChanged() {
  await loadStatus()
  if (dialogModel.value?.category === 'stt_stream') {
    const engines = await request('voice', 'engine_status').catch(() => null)
    sttStreamReady.value = !!engines?.stt_stream_model
  }
}

// 当前默认变体是否已安装（●/○ 判据）：status.models.<cat>.installed 包含
// current；旧后端（无 installed 字段）回退 ready。
function currentInstalled(cat: string): boolean {
  const m = (status.value?.models || {})[cat]
  if (!m) return false
  if (Array.isArray(m.installed)) return !!m.current && m.installed.includes(m.current)
  return !!m.ready
}

async function installAec() {
  setupProgress.value = '正在安装回声消除库...'
  try {
    await request('voice', 'install_aec', undefined, 0)
    toast.success('回声消除库安装完成')
    setupProgress.value = ''
    await loadStatus()
    // 安装即默认开启（触发 watch 自动保存）
    if (aecReady.value && !aecEnabled.value) {
      aecEnabled.value = true
    }
  } catch (e: any) {
    toast.error('回声消除库安装失败: ' + e)
    setupProgress.value = ''
  }
}

async function saveConfig() {
  if (cfgBlocked.value) {
    toast.error('语音配置读取失败，暂不可保存——请先重试读取')
    return
  }
  try {
    await request('voice', 'config_set', { content: configContent.value })
    toast.success('配置已保存')
    await loadStatus()
  } catch (e: any) {
    toast.error('保存失败: ' + e)
  }
}

async function toggleConfig() {
  if (showConfig.value) {
    showConfig.value = false
    return
  }
  showConfig.value = true
  await loadConfig()
}

async function playTTS() {
  if (!ttsText.value.trim()) {
    toast.error('请输入要转换的文字')
    return
  }
  ttsPlaying.value = true
  try {
    await request('voice', 'tts', {
      text: ttsText.value,
      speaker: selectedSpeaker.value,
      speed: speed.value,
      volume: volume.value,
    })
  } catch (e: any) {
    toast.error('TTS 失败: ' + e)
  }
  ttsPlaying.value = false
}

async function startSTT() {
  sttResults.value = []
  try {
    await request('voice', 'stt_start')
    sttRunning.value = true
  } catch (e: any) {
    toast.error('启动听写失败: ' + e)
  }
}

async function stopSTT() {
  try {
    await request('voice', 'stt_stop')
    sttRunning.value = false
  } catch (e: any) {
    toast.error('停止听写失败: ' + e)
  }
}

// --- Computed ---

const dllStatus = computed(() => {
  if (!status.value?.dlls) return []
  return status.value.dlls
})

const runtimeReady = computed(() => status.value?.all_dlls_present && status.value?.config_exists)

const models = computed(() => status.value?.models || {})
const aecReady = computed(() => !!status.value?.aec?.ready)

const currentSpeakerName = computed(() => {
  const s = speakers.value.find((sp: any) => sp.speaker_id === selectedSpeaker.value)
  return s ? `${s.id} (${s.gender})` : `Speaker ${selectedSpeaker.value}`
})

// --- SSE for setup progress ---
_onSetupProgress = (data: any) => {
  // phase=model（模型安装进度）由设置弹窗承接（行内展示），顶部条只管
  // 一键安装/运行库/AEC；弹窗开着时这里抢进度文本会串台。
  if (data?.phase === 'model') return
  if (data?.message) setupProgress.value = data.message
  if (data?.status === 'complete' || data?.status === 'error') {
    setTimeout(() => { setupProgress.value = '' }, 2000)
  }
}
sseOn('voice-setup', _onSetupProgress)

// --- WebSocket push handler for STT results & speaker test ---
_wsHandler = (data: any) => {
  if (data?.type === 'push' && data?.module === 'voice') {
    if (data?.cmd === 'stt_result') {
      const text = data?.data?.text || ''
      if (text) sttResults.value.push(text)
    } else if (data?.cmd === 'speaker_test_result') {
      const r = data?.data
      if (r?.text) {
        speakerTestResults.value.push({
          text: r.text,
          similarity: r.similarity ?? 0,
          matched: r.matched ?? false,
        })
      }
    }
  }
}
addMessageHandler(_wsHandler)

// --- Voice config persistence ---

async function loadVoiceConfig() {
  const data = await runVCfgLoad(() => request('voice', 'voice_config_get'))
  if (vCfgBlocked.value) return
  if (data) {
      if (data.speaker_id != null) selectedSpeaker.value = data.speaker_id
      if (data.volume != null) volume.value = data.volume
      if (data.speed != null) speed.value = data.speed
      if (data.capture_device != null) captureDevice.value = data.capture_device
      if (data.playback_device != null) playbackDevice.value = data.playback_device
      if (data.stt_enabled != null) sttEnabled.value = data.stt_enabled
      if (data.tts_enabled != null) ttsEnabled.value = data.tts_enabled
      if (data.punct_enabled != null) punctEnabled.value = data.punct_enabled
      if (data.aec_enabled != null) aecEnabled.value = data.aec_enabled
      if (data.aec_filter_length != null) aecFilterLength.value = data.aec_filter_length
      if (data.aec_preprocess != null) aecPreprocess.value = data.aec_preprocess
      if (data.speaker_enabled != null) speakerEngineEnabled.value = data.speaker_enabled
      if (data.silence_timeout != null) silenceTimeout.value = data.silence_timeout
  }
}

let _saveTimer: ReturnType<typeof setTimeout> | null = null

function saveVoiceConfigDebounced() {
  if (_saveTimer) clearTimeout(_saveTimer)
  _saveTimer = setTimeout(async () => {
    try {
      if (vCfgBlocked.value) return // 读失败 = 现状未知，不许以默认视图覆写 13 字段
      await request('voice', 'voice_config_set', {
        speaker_id: selectedSpeaker.value,
        volume: volume.value,
        speed: speed.value,
        capture_device: captureDevice.value,
        playback_device: playbackDevice.value,
        stt_enabled: sttEnabled.value,
        tts_enabled: ttsEnabled.value,
        punct_enabled: punctEnabled.value,
        aec_enabled: aecEnabled.value,
        aec_filter_length: aecFilterLength.value,
        aec_preprocess: aecPreprocess.value,
        speaker_enabled: speakerEngineEnabled.value,
        silence_timeout: silenceTimeout.value,
      })
    } catch (_e) {
      // Silent fail
    }
  }, 500)
}

// --- Realtime（实时语音）config persistence（config.chat.json realtime 段）---

async function loadRealtimeConfig() {
  // load 赋值会触发 realtime watch → 防抖保存把刚读到的值原样写回（幂等
  // 但多余，且有旧值覆盖竞态）——照 _skipEngineWatch 先例跳过。
  _skipRealtimeWatch.value = true
  try {
    // 模型在位探测（engine_status 顺带返回 stt_stream_model）
    const engines = await request('voice', 'engine_status').catch(() => null)
    sttStreamReady.value = !!engines?.stt_stream_model
    const data: any = await runRtLoad(() => request('voice', 'chat_config_get'))
    if (rtBlocked.value) return
    const rt = (data as any)?.realtime
    if (rt) {
      rtEnabled.value = rt.enabled ?? false
      rtStreamStt.value = rt.stream_stt ?? false
      rtTwoPass.value = rt.two_pass ?? true
      rtTtsRelay.value = rt.tts_relay ?? false
      rtBargeIn.value = rt.barge_in ?? false
      rtSpokenForm.value = rt.spoken_form ?? false
      rtVoicePrompt.value = rt.voice_prompt ?? false
    }
  } finally {
    _skipRealtimeWatch.value = false
  }
}

let _rtTimer: ReturnType<typeof setTimeout> | null = null

function saveRealtimeDebounced() {
  if (_rtTimer) clearTimeout(_rtTimer)
  _rtTimer = setTimeout(async () => {
    try {
      if (rtBlocked.value) return // 读失败 = 现状未知，不许以默认视图覆写段内字段
      // read-merge-write：chat_config_set 整文件替换，只写 realtime 会把
      // ChatPanel 管理的 4 键抹掉。读不到全文就中止——以空 base 写回会把
      // 其余键全部丢掉。
      const cur = await request('voice', 'chat_config_get').catch(() => null)
      if (!cur) return
      await request('voice', 'chat_config_set', {
        ...(cur as Record<string, unknown>),
        realtime: {
          enabled: rtEnabled.value,
          stream_stt: rtStreamStt.value,
          two_pass: rtTwoPass.value,
          tts_relay: rtTtsRelay.value,
          barge_in: rtBargeIn.value,
          spoken_form: rtSpokenForm.value,
          voice_prompt: rtVoicePrompt.value,
        },
      })
    } catch (_e) {
      // Silent fail
    }
  }, 400)
}

// loadRealtimeConfig 批量赋值期间跳过 realtime watch（照 _skipEngineWatch 先例）
const _skipRealtimeWatch = ref(false)

watch([rtEnabled, rtStreamStt, rtTwoPass, rtTtsRelay, rtBargeIn, rtSpokenForm, rtVoicePrompt], () => {
  if (_skipRealtimeWatch.value) return
  saveRealtimeDebounced()
})

// Engine state initialization flag — prevent engine commands during initial load
const _engineInitialized = ref(false)
const _skipEngineWatch = ref(false)

// Watch all config values and auto-save
watch([selectedSpeaker, volume, speed, captureDevice, playbackDevice, sttEnabled, ttsEnabled, punctEnabled, aecEnabled, aecFilterLength, aecPreprocess, speakerEngineEnabled, silenceTimeout], () => {
  saveVoiceConfigDebounced()
})

// Engine start/stop on STT toggle change
watch(sttEnabled, async (enabled) => {
  if (!_engineInitialized.value || _skipEngineWatch.value) return
  try {
    if (enabled) {
      await request('voice', 'engine_start', { model: 'stt' })
    } else {
      await request('voice', 'engine_stop', { model: 'stt' })
    }
  } catch (e: any) {
    toast.error(enabled ? `STT引擎启动失败: ${e}` : `STT引擎停止失败: ${e}`)
    _skipEngineWatch.value = true
    sttEnabled.value = !enabled
    _skipEngineWatch.value = false
  }
})

// Engine start/stop on TTS toggle change
watch(ttsEnabled, async (enabled) => {
  if (!_engineInitialized.value || _skipEngineWatch.value) return
  try {
    if (enabled) {
      await request('voice', 'engine_start', { model: 'tts' })
    } else {
      await request('voice', 'engine_stop', { model: 'tts' })
    }
  } catch (e: any) {
    toast.error(enabled ? `TTS引擎启动失败: ${e}` : `TTS引擎停止失败: ${e}`)
    _skipEngineWatch.value = true
    ttsEnabled.value = !enabled
    _skipEngineWatch.value = false
  }
})

// Speaker engine start/stop on toggle change
watch(speakerEngineEnabled, async (enabled) => {
  if (!_engineInitialized.value || _skipEngineWatch.value) return
  try {
    if (enabled) {
      await request('voice', 'engine_start', { model: 'speaker' })
      await loadSpeakerStatus()
    } else {
      await request('voice', 'engine_stop', { model: 'speaker' })
    }
  } catch (e: any) {
    toast.error(enabled ? `声纹引擎启动失败: ${e}` : `声纹引擎停止失败: ${e}`)
    _skipEngineWatch.value = true
    speakerEngineEnabled.value = !enabled
    _skipEngineWatch.value = false
  }
})

// Speaker verification functions
async function loadSpeakerStatus() {
  try {
    const data = await request('voice', 'speaker_status')
    if (data) {
      speakerThreshold.value = data.threshold ?? 0.65
      speakerRegistered.value = data.speakers ?? []
      voiceDialogueActive.value = data.stt_dialogue_active ?? false
    }
  } catch {}
}

async function startSpeakerRegister() {
  try {
    speakerRegistering.value = true
    speakerRegisterElapsed.value = 0
    await request('voice', 'speaker_register_start', { name: speakerRegisterName.value })
    _registerTimer = setInterval(() => {
      speakerRegisterElapsed.value += 0.1
      if (speakerRegisterElapsed.value >= 30) {
        stopSpeakerRegister()
      }
    }, 100)
  } catch (e: any) {
    speakerRegistering.value = false
    toast.error(`开始录制失败: ${e}`)
  }
}

async function stopSpeakerRegister() {
  if (_registerTimer) {
    clearInterval(_registerTimer)
    _registerTimer = null
  }
  try {
    const data = await request('voice', 'speaker_register_stop')
    if (data?.registered) {
      toast.success(`声纹注册成功: ${data.name} (${data.duration.toFixed(1)}秒)`)
      await loadSpeakerStatus()
    }
  } catch (e: any) {
    toast.error(`注册失败: ${e}`)
  } finally {
    speakerRegistering.value = false
    speakerRegisterElapsed.value = 0
  }
}

function cancelSpeakerRegister() {
  if (_registerTimer) {
    clearInterval(_registerTimer)
    _registerTimer = null
  }
  request('voice', 'speaker_register_cancel').catch(() => {})
  speakerRegistering.value = false
  speakerRegisterElapsed.value = 0
}

async function removeSpeakerVoiceprint(name: string) {
  try {
    await request('voice', 'speaker_remove', { name })
    toast.success(`已删除声纹: ${name}`)
    await loadSpeakerStatus()
  } catch (e: any) {
    toast.error(`删除失败: ${e}`)
  }
}

async function startSpeakerTest() {
  speakerTestResults.value = []
  speakerTesting.value = true
  try {
    await request('voice', 'speaker_test_start', undefined, 0)
  } catch (e: any) {
    toast.error(`测试失败: ${e}`)
    speakerTesting.value = false
  }
}

async function stopSpeakerTest() {
  try {
    await request('voice', 'speaker_test_stop')
  } catch (e: any) {
    toast.error(`停止失败: ${e}`)
  }
  speakerTesting.value = false
}

async function updateSpeakerThreshold(value: number) {
  // BUG-20261212-056：乐观回滚——此前空 catch 吞错且无回滚，保存失败时
  // UI 显示新阈值、后端保持旧值（重载从后端恢复 = 漂移可见），违背同页
  // 「不假装可用」诚实降级纪律。
  const prev = speakerThreshold.value
  speakerThreshold.value = value
  try {
    await request('voice', 'speaker_set_threshold', { threshold: value })
  } catch (e) {
    speakerThreshold.value = prev
    toast.error('声纹阈值保存失败，已回滚: ' + e)
  }
}

onMounted(async () => {
  await loadAll()
  await loadVoiceConfig()
  await loadSpeakerStatus()
  await loadRealtimeConfig()
  _engineInitialized.value = true
})

onUnmounted(() => {
  if (_onSetupProgress) sseOff('voice-setup', _onSetupProgress)
  if (_wsHandler) removeMessageHandler(_wsHandler)
  if (_saveTimer) clearTimeout(_saveTimer)
  if (_rtTimer) clearTimeout(_rtTimer)
  // BUG-20261101-265：声纹注册中途切页——残留 interval 会带着闭包跑满 30s
  // 注册窗口、后端注册会话变 orphan，重挂载后立即重注册撞「already
  // running」报错卡死（ChatPanel voiceDictation 卸载停会话同款先例）。
  // 切页即视为放弃：清 timer + 取消后端注册会话。
  if (_registerTimer) {
    clearInterval(_registerTimer)
    _registerTimer = null
    speakerRegistering.value = false
    speakerRegisterElapsed.value = 0
    request('voice', 'speaker_register_cancel').catch(() => {})
  }
})
</script>

<template>
  <div v-if="loading" style="text-align: center; padding: var(--space-8);">
    <div class="spinner spinner-lg" style="margin: 0 auto;"></div>
  </div>

  <div v-if="!loading" style="display: flex; flex-direction: column; gap: var(--space-4);">

    <!-- Setup progress bar -->
    <div v-if="setupProgress" class="card" style="padding: var(--space-3) var(--space-4); background: var(--accent-bg, rgba(59,130,246,0.08)); border-color: var(--accent);">
      <div style="display: flex; align-items: center; gap: var(--space-3);">
        <div class="spinner spinner-sm"></div>
        <span style="font-size: var(--text-sm); color: var(--accent);">{{ setupProgress }}</span>
      </div>
    </div>

    <!-- Row 1: Environment + Configuration -->
    <div style="display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-4);">

    <!-- Section 1: Environment Management -->
    <div class="card">
      <div class="card-header" style="display: flex; justify-content: space-between; align-items: center;">
        <h3 style="margin: 0;">环境管理</h3>
        <div style="display: flex; gap: var(--space-2);">
          <button class="btn btn-sm" @click="toggleConfig">{{ showConfig ? '隐藏配置' : '查看配置' }}</button>
          <button class="btn btn-sm" @click="checkEnv">检查环境</button>
          <button class="btn btn-sm btn-primary" @click="oneClickSetup" :disabled="!!setupProgress">一键安装</button>
          <button v-if="setupProgress" class="btn btn-sm btn-danger" @click="stopSetup">停止安装</button>
        </div>
      </div>
      <div class="card-body">
        <!-- Runtime DLLs -->
        <div style="margin-bottom: var(--space-3);">
          <div style="display: flex; justify-content: space-between; align-items: center; margin-bottom: var(--space-2);">
            <span style="font-weight: 500;">运行库</span>
            <button class="btn btn-sm" @click="installRuntime" :disabled="!!setupProgress || runtimeReady">安装</button>
          </div>
          <div style="padding-left: var(--space-4);">
            <div v-for="dll in dllStatus" :key="dll.name" style="display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0; font-size: var(--text-sm);">
              <span :style="{ color: dll.exists ? 'var(--success)' : 'var(--text-secondary)' }">{{ dll.exists ? '●' : '○' }}</span>
              <span>{{ dll.name }}</span>
              <span v-if="dll.size_bytes" style="color: var(--text-secondary);">({{ formatSize(dll.size_bytes) }})</span>
            </div>
          </div>
        </div>

        <!-- Models：每行【设置】开弹窗（可选变体安装 + 设为当前）；●/○ = 当前默认变体已安装 -->
        <div>
          <div style="font-weight: 500; margin-bottom: var(--space-2);">模型</div>
          <div style="display: flex; flex-direction: column; gap: var(--space-2); padding-left: var(--space-4);">
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('stt') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('stt') ? '●' : '○' }}</span>
                <span>STT 模型</span>
                <span v-if="models.stt?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.stt.current }}</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('stt', 'STT')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;" title="实时语音的流式识别小模型（可选；未安装则实时模式下退化为整段离线识别）">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('stt_stream') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('stt_stream') ? '●' : '○' }}</span>
                <span>流式 STT 模型</span>
                <span v-if="models.stt_stream?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.stt_stream.current }}</span>
                <span style="color: var(--text-secondary); font-size: 11px;">（实时语音可选）</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('stt_stream', '流式STT')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('vad') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('vad') ? '●' : '○' }}</span>
                <span>VAD 模型</span>
                <span v-if="models.vad?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.vad.current }}</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('vad', 'VAD')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('tts') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('tts') ? '●' : '○' }}</span>
                <span>TTS 模型</span>
                <span v-if="models.tts?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.tts.current }}</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('tts', 'TTS')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('punct') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('punct') ? '●' : '○' }}</span>
                <span>标点模型</span>
                <span v-if="models.punct?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.punct.current }}</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('punct', '标点')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: currentInstalled('speaker') ? 'var(--success)' : 'var(--text-secondary)' }">{{ currentInstalled('speaker') ? '●' : '○' }}</span>
                <span>声纹模型</span>
                <span v-if="models.speaker?.current" style="color: var(--text-secondary); font-size: 11px;">{{ models.speaker.current }}</span>
              </span>
              <button class="btn btn-sm" @click="openModelDialog('speaker', '声纹')">设置</button>
            </div>
            <div style="display: flex; justify-content: space-between; align-items: center;">
              <span style="display: flex; align-items: center; gap: var(--space-2); font-size: var(--text-sm);">
                <span :style="{ color: aecReady ? 'var(--success)' : 'var(--text-secondary)' }">{{ aecReady ? '●' : '○' }}</span>
                <span>回声消除</span>
              </span>
              <button class="btn btn-sm" @click="installAec" :disabled="!!setupProgress || aecReady">安装</button>
            </div>
          </div>
        </div>

        <!-- Config editor (toggle) -->
        <div v-if="showConfig" style="margin-top: var(--space-4); border-top: 1px solid var(--border); padding-top: var(--space-4);">
          <LoadNotice
            v-if="cfgBlocked"
            label="语音配置读取失败（voice.config_get）"
            :error="cfgLoadError"
            test-id="voice-config-load-error"
            @retry="loadConfig"
          />
          <template v-else>
          <textarea class="form-textarea" style="min-height: 300px; font-family: var(--font-mono); font-size: var(--text-xs);" v-model="configContent" :disabled="!configExists"></textarea>
          <div style="margin-top: var(--space-2); display: flex; justify-content: flex-end;">
            <button class="btn btn-sm btn-primary" @click="saveConfig" :disabled="!configExists">保存</button>
          </div>
          </template>
        </div>
      </div>
    </div>

    <!-- Section 2: Voice Configuration -->
    <div class="card">
      <div class="card-header"><h3 style="margin: 0;">语音配置</h3></div>
      <div class="card-body">
        <LoadNotice
          v-if="vCfgBlocked"
          label="语音参数读取失败（voice.voice_config_get）"
          :error="vCfgLoadError"
          test-id="voice-vcfg-load-error"
          @retry="loadVoiceConfig"
        />
        <div v-else class="settings-grid">
          <!-- Speaker -->
          <span class="settings-key">输出音色</span>
          <select class="form-select" v-model.number="selectedSpeaker" style="width: 100%;">
            <option v-for="sp in speakers" :key="sp.speaker_id" :value="sp.speaker_id">
              {{ sp.id }} ({{ sp.gender }})
            </option>
          </select>

          <!-- Volume -->
          <span class="settings-key">合成音量</span>
          <div style="display: flex; align-items: center; gap: var(--space-3);">
            <input type="range" min="1" max="100" v-model.number="volume" style="flex: 1;" />
            <span style="font-size: var(--text-sm); min-width: 32px; text-align: right;">{{ volume }}</span>
          </div>

          <!-- Speed -->
          <span class="settings-key">语速</span>
          <div style="display: flex; align-items: center; gap: var(--space-3);">
            <input type="range" min="0.5" max="2.0" step="0.1" v-model.number="speed" style="flex: 1;" />
            <span style="font-size: var(--text-sm); min-width: 40px; text-align: right;">{{ speed.toFixed(1) }}x</span>
          </div>

          <!-- Input device -->
          <span class="settings-key">输入设备</span>
          <select class="form-select" v-model="captureDevice" style="width: 100%;">
            <option value="">默认麦克风</option>
            <option v-for="dev in inputDevices" :key="dev.index" :value="dev.name">
              {{ dev.name }}{{ dev.is_default ? ' (默认)' : '' }}
            </option>
          </select>

          <!-- Output device -->
          <span class="settings-key">输出设备</span>
          <select class="form-select" v-model="playbackDevice" style="width: 100%;">
            <option value="">默认扬声器</option>
            <option v-for="dev in outputDevices" :key="dev.index" :value="dev.name">
              {{ dev.name }}{{ dev.is_default ? ' (默认)' : '' }}
            </option>
          </select>

          <!-- Speaker engine toggle -->
          <span class="settings-key">声纹模型</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="speakerEngineEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ speakerEngineEnabled ? '启用' : '停用' }}</span>
          </label>

          <!-- TTS toggle -->
          <span class="settings-key">TTS 模型</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="ttsEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ ttsEnabled ? '启用' : '停用' }}</span>
          </label>

          <!-- STT toggle -->
          <span class="settings-key">STT 模型</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="sttEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ sttEnabled ? '启用' : '停用' }}</span>
          </label>

          <!-- Punct toggle -->
          <span class="settings-key">标点模型</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="punctEnabled" :disabled="sttEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ punctEnabled ? '启用' : '停用' }}</span>
          </label>

          <!-- AEC toggle（库未下载时灰，需关 STT 才能切，下次启动 STT 生效） -->
          <span class="settings-key">回声消除</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="aecEnabled" :disabled="!aecReady || sttEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ !aecReady ? '未安装' : (aecEnabled ? '启用' : '停用') }}</span>
          </label>

          <!-- AEC 进阶参数（仅 AEC 已启用且库就绪；改后重启语音对话生效） -->
          <div v-if="aecReady && aecEnabled" class="aec-advanced">
            <div class="aec-advanced-header" @click="aecAdvancedOpen = !aecAdvancedOpen">
              <span class="aec-caret">{{ aecAdvancedOpen ? '▾' : '▸' }}</span>
              <span>AEC 进阶</span>
            </div>
            <div v-if="aecAdvancedOpen" class="aec-advanced-body">
              <div class="aec-row">
                <span class="aec-row-key">房间类型</span>
                <div class="aec-room-group">
                  <button
                    v-for="p in AEC_ROOM_PRESETS"
                    :key="p.key"
                    type="button"
                    class="aec-room-btn"
                    :class="{ active: aecCurrentRoomKey === p.key }"
                    @click="selectAecRoom(p.filterLength)"
                  >{{ p.label }}</button>
                </div>
                <span class="aec-hint">当前回声尾 {{ aecCurrentRoomMs }} ms</span>
              </div>
              <div class="aec-row">
                <span class="aec-row-key">降噪预处理</span>
                <label class="toggle-switch">
                  <input type="checkbox" v-model="aecPreprocess" />
                  <span class="toggle-slider"></span>
                  <span class="toggle-label">{{ aecPreprocess ? '启用' : '停用' }}</span>
                </label>
              </div>
              <div class="aec-restart-hint">⚠ 修改后重启语音对话生效</div>
            </div>
          </div>

          <!-- Silence timeout -->
          <span class="settings-key">自动发送</span>
          <div style="display: flex; align-items: center; gap: var(--space-2);">
            <input type="number" v-model.number="silenceTimeout" min="1" max="30" step="0.5" style="width: 70px; text-align: center;" :disabled="voiceDialogueActive" />
            <span style="font-size: var(--text-sm); color: var(--text-secondary);">秒</span>
          </div>
        </div>
      </div>
    </div>

    </div><!-- End Row 1 -->

    <!-- Section 2.5: Realtime（实时语音；config.chat.json realtime 段，全部热生效） -->
    <div class="card">
      <div class="card-header"><h3 style="margin: 0;">实时语音</h3></div>
      <div class="card-body">
        <div style="font-size: var(--text-sm); color: var(--text-secondary); margin-bottom: var(--space-3); line-height: 1.6;">
          流式语音对话：边说边识别、回复语音接力播报、说话即打断。与聊天页工具栏的「实时语音」开关是同一总开关；以下子开关均可独立调节，<strong>保存即热生效，无需重启</strong>。
        </div>
        <LoadNotice
          v-if="rtBlocked"
          label="实时语音配置读取失败（voice.chat_config_get）"
          :error="rtLoadError"
          test-id="voice-rt-load-error"
          @retry="loadRealtimeConfig"
        />
        <div v-else class="settings-grid">
          <!-- 总开关 -->
          <span class="settings-key">实时语音总开关</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ rtEnabled ? '启用' : '停用' }}</span>
          </label>

          <!-- 流式识别 -->
          <span class="settings-key" title="边说边出字（部分结果实时上屏）；未安装流式 STT 模型时自动退化为整段识别，不影响使用">流式识别</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtStreamStt" :disabled="!rtEnabled || !sttStreamReady" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ !sttStreamReady ? '需装流式模型' : (rtStreamStt ? '启用' : '停用') }}</span>
          </label>

          <!-- 两遍识别 -->
          <span class="settings-key" title="说话过程用流式模型快速出字，句尾再用高精度模型整段精识一次，准确率更高（推荐开启）">两遍识别（推荐）</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtTwoPass" :disabled="!rtEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ rtTwoPass ? '启用' : '停用' }}</span>
          </label>

          <!-- TTS 接力 -->
          <span class="settings-key" title="AI 文字回复自动转语音播报，无需手动点击播放">回复语音接力</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtTtsRelay" :disabled="!rtEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ rtTtsRelay ? '启用' : '停用' }}</span>
          </label>

          <!-- 打断 -->
          <span class="settings-key" :title="aecEnabled ? 'AI 播报时你开口说话即暂停播报、停止生成（需要回声消除避免误触发）' : '需要先在「语音配置」中启用回声消除（AEC），否则播报声会被误识别为自己的说话'">
            语音打断
          </span>
          <div style="display: flex; align-items: center; gap: var(--space-3);">
            <label class="toggle-switch">
              <input type="checkbox" v-model="rtBargeIn" :disabled="!rtEnabled || !aecEnabled" />
              <span class="toggle-slider"></span>
              <span class="toggle-label">{{ !aecEnabled ? '需回声消除' : (rtBargeIn ? '启用' : '停用') }}</span>
            </label>
            <span v-if="rtBargeIn && !aecEnabled" style="font-size: 11px; color: var(--warning, #f59e0b);">未启用回声消除，打断不会生效</span>
          </div>

          <!-- 语音化 -->
          <span class="settings-key" title="播报前把文字改写为更适合口播的形式（如「→」读作「到」、URL 读作链接）；关闭则按原文播报">播报口语化</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtSpokenForm" :disabled="!rtEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ rtSpokenForm ? '启用' : '停用' }}</span>
          </label>

          <!-- 语音提示词 -->
          <span class="settings-key" title="语音模式下让 AI 用更短、更口语化的方式回复（关闭则按普通文字风格回复）">回复口语化</span>
          <label class="toggle-switch">
            <input type="checkbox" v-model="rtVoicePrompt" :disabled="!rtEnabled" />
            <span class="toggle-slider"></span>
            <span class="toggle-label">{{ rtVoicePrompt ? '启用' : '停用' }}</span>
          </label>
        </div>
        <div v-if="!rtEnabled" style="font-size: var(--text-sm); color: var(--text-secondary); margin-top: var(--space-2);">
          总开关关闭时，语音对话与现状完全一致（逐段识别、手动播放），任何子开关都不参与。
        </div>
      </div>
    </div>

    <!-- Row 2: Speaker + Voice Test -->
    <div style="display: grid; grid-template-columns: 1fr 1fr; gap: var(--space-4);">

    <!-- Section 3: Speaker Verification (Voiceprint) -->
    <div class="card">
      <div class="card-header"><h3 style="margin: 0;">声纹识别</h3></div>
      <div class="card-body">
        <!-- Threshold -->
        <div style="display: flex; align-items: center; gap: var(--space-3); margin-bottom: var(--space-3);">
          <span style="font-size: var(--text-sm); color: var(--text-secondary);">匹配阈值:</span>
          <input type="range" min="0.3" max="0.95" step="0.01" v-model.number="speakerThreshold" @change="updateSpeakerThreshold(speakerThreshold)" style="width: 120px;" :disabled="!speakerEngineEnabled" />
          <span style="font-size: var(--text-sm); min-width: 36px;">{{ speakerThreshold.toFixed(2) }}</span>
        </div>

        <!-- Registered voiceprints -->
        <div style="margin-bottom: var(--space-3);">
          <span style="font-weight: 500; font-size: var(--text-sm);">已注册声纹:</span>
          <div v-if="speakerRegistered.length > 0" style="margin-top: var(--space-1); padding-left: var(--space-4);">
            <div v-for="name in speakerRegistered" :key="name" style="display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0;">
              <span style="color: var(--success);">●</span>
              <span style="font-size: var(--text-sm);">{{ name }}</span>
              <button class="btn btn-sm btn-danger" @click="removeSpeakerVoiceprint(name)" style="margin-left: auto; font-size: 11px; padding: 1px 6px;" :disabled="speakerEngineEnabled">删除</button>
            </div>
          </div>
          <div v-else style="color: var(--text-secondary); font-size: var(--text-sm); padding-left: var(--space-4);">
            未注册
          </div>
        </div>

        <!-- Register new voiceprint -->
        <div style="margin-bottom: var(--space-4);">
          <div style="font-weight: 500; margin-bottom: var(--space-3);">录制新声纹</div>
          <div style="font-size: var(--text-sm); color: var(--text-secondary); margin-bottom: var(--space-3); line-height: 1.6;">你有 30 秒的时间，读完如下内容，然后系统会根据你的声音生成新的声纹。系统只给你 30 秒时间，若你读不完，则系统不会等你。</div>
          <div style="border-left: 3px solid var(--border); padding: var(--space-3) var(--space-4); margin-bottom: var(--space-3); font-size: var(--text-sm); line-height: 1.8; white-space: pre-line; color: var(--text-secondary);">{{ VOICEPRINT_TEXT }}</div>
          <div v-if="!speakerRegistering" style="margin-top: var(--space-2);">
            <button class="btn btn-primary" @click="startSpeakerRegister" :disabled="speakerEngineEnabled || sttEnabled">开始录制</button>
          </div>
          <div v-else style="margin-top: var(--space-2);">
            <div style="display: flex; align-items: center; gap: var(--space-3); margin-bottom: var(--space-2);">
              <progress :value="speakerRegisterElapsed" max="30" style="flex: 1; height: 8px;"></progress>
              <span style="font-size: var(--text-sm); color: var(--accent); min-width: 80px;">{{ speakerRegisterElapsed.toFixed(1) }}s / 30.0s</span>
            </div>
            <div style="display: flex; gap: var(--space-2);">
              <button class="btn btn-danger" @click="stopSpeakerRegister">停止录制</button>
              <button class="btn" @click="cancelSpeakerRegister">取消</button>
            </div>
          </div>
        </div>

        <!-- Test (placeholder — will be redesigned in C) -->
        <div>
          <div style="font-weight: 500; margin-bottom: var(--space-2);">声纹测试</div>
          <div style="display: flex; gap: var(--space-2); margin-bottom: var(--space-3);">
            <button v-if="!speakerTesting" class="btn btn-primary" @click="startSpeakerTest" :disabled="speakerEngineEnabled || sttEnabled">开始测试</button>
            <button v-if="speakerTesting" class="btn btn-danger" @click="stopSpeakerTest">停止测试</button>
          </div>
          <div v-if="speakerTestResults.length > 0" style="border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-3); max-height: 250px; overflow-y: auto;">
            <div v-for="(r, i) in speakerTestResults" :key="i" style="display: flex; align-items: center; gap: var(--space-2); padding: var(--space-1) 0; font-size: var(--text-sm);">
              <span :style="{ color: r.matched ? 'var(--success)' : 'var(--danger)', fontWeight: 500 }">{{ r.matched ? '✓' : '✗' }}</span>
              <span style="flex: 1;">{{ r.text }}</span>
              <span style="color: var(--text-secondary); min-width: 100px; text-align: right;">相似度: {{ r.similarity.toFixed(2) }}</span>
            </div>
          </div>
          <div v-else-if="speakerTesting" style="color: var(--text-secondary); font-size: var(--text-sm);">
            请说话...
          </div>
        </div>
      </div>
    </div>

    <!-- Section 4: Voice Test -->
    <div class="card">
      <div class="card-header"><h3 style="margin: 0;">语音测试</h3></div>
      <div class="card-body">
        <!-- TTS test -->
        <div style="margin-bottom: var(--space-4);">
          <div style="font-weight: 500; margin-bottom: var(--space-2);">TTS 合成</div>
          <div style="display: flex; gap: var(--space-2);">
            <textarea class="form-textarea" style="flex: 1; min-height: 80px; resize: vertical;" v-model="ttsText" placeholder="输入要转换的文字..." @keydown.ctrl.enter="playTTS"></textarea>
            <button class="btn btn-primary" @click="playTTS" :disabled="ttsPlaying || !ttsText.trim() || ttsEnabled">
              {{ ttsPlaying ? '播放中...' : '播放' }}
            </button>
          </div>
        </div>

        <!-- STT test -->
        <div>
          <div style="font-weight: 500; margin-bottom: var(--space-2);">STT 听写</div>
          <div style="display: flex; gap: var(--space-2); margin-bottom: var(--space-3);">
            <button v-if="!sttRunning" class="btn btn-primary" @click="startSTT" :disabled="sttEnabled">开始听写</button>
            <button v-if="sttRunning" class="btn btn-danger" @click="stopSTT">停止听写</button>
          </div>
          <div v-if="sttResults.length > 0" style="background: var(--bg-secondary); border: 1px solid var(--border); border-radius: var(--radius-md); padding: var(--space-3); max-height: 200px; overflow-y: auto;">
            <div v-for="(line, i) in sttResults" :key="i" style="font-size: var(--text-sm); padding: var(--space-1) 0;">
              {{ line }}
            </div>
          </div>
          <div v-else-if="sttRunning" style="color: var(--text-secondary); font-size: var(--text-sm);">
            请说话...
          </div>
        </div>
      </div>
    </div>

    </div><!-- End Row 2 -->

    <!-- 模型设置弹窗（唯一关闭途径 = 弹窗内显式【关闭】按钮） -->
    <ModelInstallDialog
      v-if="dialogModel"
      :category="dialogModel.category"
      :label="dialogModel.label"
      @close="dialogModel = null"
      @changed="onDialogChanged"
    />

  </div>
</template>

<style scoped>
.settings-grid {
  display: grid;
  grid-template-columns: 120px 1fr;
  gap: var(--space-3) var(--space-4);
  align-items: center;
}
.settings-key {
  font-size: var(--text-sm);
  color: var(--text-secondary);
  font-weight: 500;
}

/* Range slider styling */
input[type="range"] {
  height: 6px;
  appearance: none;
  background: var(--border);
  border-radius: 3px;
  outline: none;
}
input[type="range"]::-webkit-slider-thumb {
  appearance: none;
  width: 16px;
  height: 16px;
  background: var(--accent);
  border-radius: 50%;
  cursor: pointer;
}

.btn-danger {
  background: var(--danger, #ef4444);
  color: white;
  border-color: var(--danger, #ef4444);
}
.btn-danger:hover {
  opacity: 0.9;
}

/* Toggle switch */
.toggle-switch {
  display: inline-flex;
  align-items: center;
  gap: var(--space-2);
  cursor: pointer;
  position: relative;
}
.toggle-switch input {
  position: absolute;
  opacity: 0;
  width: 0;
  height: 0;
}
.toggle-slider {
  width: 36px;
  height: 20px;
  background: var(--border, #d1d5db);
  border-radius: 10px;
  position: relative;
  transition: background 0.2s;
  flex-shrink: 0;
}
.toggle-slider::after {
  content: '';
  position: absolute;
  width: 16px;
  height: 16px;
  background: white;
  border-radius: 50%;
  top: 2px;
  left: 2px;
  transition: transform 0.2s;
  box-shadow: 0 1px 3px rgba(0,0,0,0.15);
}
.toggle-switch input:checked + .toggle-slider {
  background: var(--accent, #3b82f6);
}
.toggle-switch input:checked + .toggle-slider::after {
  transform: translateX(16px);
}
.toggle-label {
  font-size: var(--text-sm);
  color: var(--text-secondary);
  user-select: none;
}
.toggle-switch input:disabled + .toggle-slider {
  opacity: 0.4;
  cursor: not-allowed;
}
.toggle-switch input:disabled ~ .toggle-label {
  opacity: 0.5;
}

/* AEC 进阶折叠区（跨两列，仅在 AEC 启用且库就绪时出现） */
.aec-advanced {
  grid-column: 1 / -1;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}
.aec-advanced-header {
  display: flex;
  align-items: center;
  gap: var(--space-2);
  padding: var(--space-2) var(--space-3);
  background: var(--bg-secondary);
  font-size: var(--text-sm);
  color: var(--text-secondary);
  cursor: pointer;
  user-select: none;
}
.aec-advanced-header:hover {
  color: var(--text);
}
.aec-caret {
  display: inline-block;
  width: 12px;
}
.aec-advanced-body {
  padding: var(--space-3);
  display: flex;
  flex-direction: column;
  gap: var(--space-3);
}
.aec-row {
  display: flex;
  align-items: center;
  gap: var(--space-3);
  flex-wrap: wrap;
}
.aec-row-key {
  min-width: 90px;
  font-size: var(--text-sm);
  color: var(--text-secondary);
  font-weight: 500;
}
.aec-room-group {
  display: inline-flex;
  border: 1px solid var(--border);
  border-radius: 6px;
  overflow: hidden;
}
.aec-room-btn {
  padding: var(--space-1) var(--space-3);
  border: none;
  border-right: 1px solid var(--border);
  background: transparent;
  color: var(--text-secondary);
  font-size: var(--text-sm);
  cursor: pointer;
  transition: background 0.15s, color 0.15s;
}
.aec-room-btn:last-child {
  border-right: none;
}
.aec-room-btn:hover {
  background: var(--surface-hover);
  color: var(--text);
}
.aec-room-btn.active {
  background: var(--accent);
  color: #fff;
}
.aec-hint {
  font-size: var(--text-sm);
  color: var(--text-secondary);
}
.aec-restart-hint {
  font-size: var(--text-sm);
  color: var(--warning);
}
</style>
