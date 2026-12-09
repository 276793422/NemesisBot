<script setup lang="ts">
/**
 * 知识库设置窗（天工系统 v1，2026-11-26）——knowledge.get/set 前端面。
 *
 * 程序不理解「知识库」：这里只编辑一份声明式配置（总开关 + code_root/
 * info_root 配对 + 注入模式），保存后后端机械执行（TIANGONG 存在性声明
 * 注入 + read/write/edit/multiedit 路径重定向），语义由 LLM 从声明与
 * TIANGONG 内容获得。
 *
 * 关窗校验（用户裁决）：总开关开着但没有任何有效配对 → 阻止关闭并提示
 * （必须关开关或配好至少一对才能退出）——防止「开了开关却空转」的静默
 * 无效态。
 *
 * 生效时机诚实声明：声明注入与路径重定向**写盘即热生效**（后端 mtime
 * 缓存）；配对目录（项目目录 + 知识库目录）的围栏放行（extra_roots）
 * **重启网关后生效**（Arc 注册期烧入）——与附加放行目录同口径。
 */
import { ref } from 'vue'
import { useWSAPI } from '../../composables/useWSAPI'
import { useToast } from '../../composables/useToast'
import {
  isPairValid,
  normalizePairRows,
  saveKnowledgeConfig,
  validatePairRows,
} from './knowledgeConfig'
import type { KnowledgeConfigFront, KnowledgePair } from './knowledgeConfig'

// 类型经本组件再导出（SessionResourcesPanel 等既有导入面兼容）。
export type { KnowledgeConfigFront, KnowledgePair }

const props = defineProps<{
  /** 会话 id（空 = 主对话）。 */
  sessionId?: string
  /** 配置落点（knowledge.get 返回的 config_path，展示用）。 */
  configPath: string
  /** 当前生效配置（knowledge.get 返回的 config）。 */
  config: KnowledgeConfigFront
  /** code_root 下拉候选（主 workspace + 项目目录盘点）。 */
  dirOptions?: string[]
}>()

const emit = defineEmits<{
  (e: 'close'): void
  (e: 'saved', config: KnowledgeConfigFront): void
}>()

const { request } = useWSAPI()
const toast = useToast()

const enabled = ref(props.config?.enabled ?? false)
const pairs = ref<KnowledgePair[]>(normalizePairRows(props.config?.pairs))
const inlineError = ref('')
const busy = ref(false)

/** 关窗校验（用户裁决）：开关开着但没有任何有效配对 → 阻止并提示。 */
function guardClose(): boolean {
  if (enabled.value && !pairs.value.some(isPairValid)) {
    inlineError.value = '知识库开关已开启，但尚未配置有效配对（项目目录 + 知识库目录）。请完成配对，或关闭总开关后再退出。'
    return false
  }
  return true
}

function addPair() {
  pairs.value.push({ code_root: '', info_root: '', tiangong_load: 'pointer' })
}

function removePair(i: number) {
  // 实配对删除 → confirm 提示孤儿备份出口（P5：配对删除不动历史备份，
  // 备份归属匹配失效成孤儿——清理出口在天工页「生成任务」TAB 备份区）。
  const p = pairs.value[i]
  if (p?.code_root && p?.info_root) {
    if (
      !window.confirm(
        '删除该配对后，此项目的历史知识库备份将成为孤儿（配对已删，无法恢复，可在天工页「生成任务」TAB 的历史备份区删除）。\n' +
          '确定移除该配对吗？（仍需点「保存」生效）',
      )
    ) {
      return
    }
  }
  pairs.value.splice(i, 1)
}

/** 取消 = 关窗校验同样生效（改过的开关态算数——与「关窗」同语义）。 */
function onCancel() {
  if (guardClose()) emit('close')
}

async function save() {
  inlineError.value = ''
  const preErr = validatePairRows(pairs.value)
  if (preErr) {
    inlineError.value = preErr
    return
  }
  if (!guardClose()) return
  if (busy.value) return
  busy.value = true
  try {
    // 共享保存逻辑：spread 既有配置透传其余键（tiangong 段等），knowledge.set
    // 是 typed 整档保存，回传缺键 = 静默抹段（逻辑单一真相源：knowledgeConfig.ts）。
    const merged = await saveKnowledgeConfig(request, props.sessionId || '', props.config, enabled.value, pairs.value)
    toast.success('知识库配置已保存（声明与重定向热生效；项目与知识库目录围栏放行重启网关后生效）')
    emit('saved', merged)
  } catch (e: unknown) {
    toast.error(typeof e === 'string' ? e : (e as Error)?.message || '保存失败')
  } finally {
    busy.value = false
  }
}

</script>

<template>
  <div class="modal-backdrop" @click.self="onCancel">
    <div class="modal">
      <div class="modal-header">
        <h3>知识库设置</h3>
        <button class="close-btn" title="关闭" @click="onCancel">×</button>
      </div>
      <div class="modal-body">
        <p class="hint">
          知识库 = 项目引导文件（AGENTS.md / CLAUDE.md / TIANGONG.md）的知识库镜像。<strong>以知识库为主</strong>：
          镜像里已有的文件，AI 读写的都是镜像副本（本地旧副本不再被读取）；镜像里没有的文件，AI 读仍走本地，
          首次写入（write_file）会在镜像侧创建，编辑已有本地副本（edit_file）需先用 write_file 写入镜像侧。
          AI 会在上下文里看到「本项目存在天工引导文件」的提示并按需自行阅读。
          这里编辑的是当前会话所属作用域的配置；各项目的独立配置请到天工页「配对」TAB 按作用域维护。
        </p>
        <label class="form-switch">
          <input v-model="enabled" type="checkbox" data-test="kb-enabled" />
          <span>启用知识库重定向（总开关，默认关闭）</span>
        </label>

        <div v-if="pairs.length" class="pair-list">
          <div v-for="(p, i) in pairs" :key="i" class="pair-row" data-test="kb-pair">
            <div class="pair-fields">
              <div class="form-group">
                <label class="form-label">项目目录（代码根）</label>
                <input
                  v-model="p.code_root"
                  class="form-input"
                  list="kb-dir-options"
                  placeholder="如 C:\works\proj（绝对路径）"
                />
              </div>
              <div class="form-group">
                <label class="form-label">知识库目录（信息根）</label>
                <input
                  v-model="p.info_root"
                  class="form-input"
                  placeholder="镜像引导文件的存放目录（绝对路径）"
                />
              </div>
              <div class="form-group">
                <label class="form-label">TIANGONG 注入模式</label>
                <select v-model="p.tiangong_load" class="form-input">
                  <option value="pointer">指针声明（只提示存在，AI 按需读）</option>
                  <option value="full">全文注入（根层生效时全文进上下文）</option>
                </select>
              </div>
            </div>
            <button class="pair-remove" type="button" title="删除该配对" @click="removePair(i)">✕</button>
          </div>
        </div>
        <p v-else class="hint muted-hint">尚未配置任何配对。</p>
        <datalist id="kb-dir-options">
          <option v-for="d in props.dirOptions ?? []" :key="d" :value="d" />
        </datalist>
        <button class="btn add-pair-btn" type="button" data-test="kb-add-pair" @click="addPair">＋ 添加配对</button>

        <div class="notes">
          <p>· 声明扫描粒度：项目根目录 + 一级子目录（更深层级请写进 TIANGONG 内容引导 AI）。</p>
          <p>· 声明注入与路径重定向：保存后热生效，无需重启。</p>
          <p>· 配对目录（项目目录 + 知识库目录）的围栏放行：重启网关后生效。</p>
          <p class="kb-config-path" :title="configPath">配置文件：{{ configPath }}</p>
        </div>
        <div v-if="inlineError" class="inline-error" data-test="kb-error">{{ inlineError }}</div>
      </div>
      <div class="modal-footer">
        <button class="btn" data-test="kb-cancel" @click="onCancel">取消</button>
        <button class="btn primary" :disabled="busy" data-test="kb-save" @click="save">
          {{ busy ? '保存中…' : '保存' }}
        </button>
      </div>
    </div>
  </div>
</template>

<style scoped>
.form-switch {
  display: flex;
  align-items: center;
  gap: 8px;
  font-size: 13px;
  margin: 8px 0 12px;
  cursor: pointer;
}
.pair-list {
  display: flex;
  flex-direction: column;
  gap: 10px;
  margin-bottom: 10px;
}
.pair-row {
  display: flex;
  align-items: flex-start;
  gap: 8px;
  padding: 10px;
  border: 1px solid var(--border);
  border-radius: 6px;
  background: var(--bg-primary);
}
.pair-fields {
  flex: 1;
  display: flex;
  flex-direction: column;
  gap: 6px;
}
.pair-fields .form-group {
  margin-bottom: 0;
}
.pair-remove {
  background: none;
  border: 1px solid var(--border);
  border-radius: 4px;
  color: var(--text-muted);
  cursor: pointer;
  padding: 2px 8px;
}
.pair-remove:hover {
  color: var(--danger, #e05252);
  border-color: var(--danger, #e05252);
}
.add-pair-btn {
  margin-bottom: 12px;
}
.muted-hint {
  margin-bottom: 8px;
}
.notes {
  font-size: 11px;
  color: var(--text-muted);
  line-height: 1.7;
  border-top: 1px dashed var(--border);
  padding-top: 8px;
}
.notes p {
  margin: 0;
}
.kb-config-path {
  word-break: break-all;
}
</style>
