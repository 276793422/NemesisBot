<script setup lang="ts">
import { ref, computed, onMounted } from 'vue'
import { useWSAPI } from '../../composables/useWSAPI'
import { useToast } from '../../composables/useToast'
import { useLoadError } from '../../composables/useLoadError'
import LoadNotice from '../LoadNotice.vue'

const { request } = useWSAPI()
const toast = useToast()

const loading = ref(true)
const saving = ref(false)

// BUG-20261218-006：读失败 = 显式错误态 + 编辑面停用（读不到现状就不许改）。
const { error: filesLoadError, failed: filesBlocked, run: runFiles } = useLoadError()

const files = ref<Record<string, string>>({})
const activeFile = ref('IDENTITY.md')

const allFiles = ['IDENTITY.md', 'SOUL.md']
const fileLabels: Record<string, string> = {
  'IDENTITY.md': '身份',
  'SOUL.md': '灵魂',
}

const currentContent = computed(() => files.value[activeFile.value] ?? '')

async function loadFiles() {
  loading.value = true
  const data = await runFiles(() => request('cluster', 'identity.get_files'))
  if (!filesBlocked.value && data) {
    files.value = {
      'IDENTITY.md': data.identity ?? '',
      'SOUL.md': data.soul ?? '',
    }
  }
  loading.value = false
}

async function saveFile() {
  if (filesBlocked.value) {
    toast.error('人格文件读取失败，暂不可保存——请先重试读取')
    return
  }
  saving.value = true
  try {
    await request('cluster', 'identity.save_file', {
      file: activeFile.value,
      content: currentContent.value,
    })
    toast.success(`${activeFile.value} 已保存`)
  } catch (e: any) {
    toast.error('保存失败: ' + (e.message || e))
  }
  saving.value = false
}

onMounted(loadFiles)
</script>

<template>
  <div class="cluster-persona">
    <div v-if="loading" style="display:flex;align-items:center;justify-content:center;padding:var(--space-10)">
      <div class="spinner" style="width:32px;height:32px;"></div>
    </div>
    <template v-else>
      <LoadNotice
        v-if="filesBlocked"
        label="人格文件读取失败（cluster.identity.get_files）"
        :error="filesLoadError"
        test-id="cluster-persona-load-error"
        @retry="loadFiles"
      />
      <div v-else class="card">
        <div class="card-header">
          <h3>集群人格文件</h3>
          <div style="display:flex;gap:var(--space-1)">
            <button
              v-for="f in allFiles" :key="f"
              class="btn btn-sm"
              :class="{ 'btn-primary': activeFile === f }"
              @click="activeFile = f"
            >{{ fileLabels[f] || f }}</button>
          </div>
        </div>
        <div class="card-body" style="display:flex;flex-direction:column;gap:var(--space-3);">
          <div style="display:flex;align-items:center;justify-content:space-between;">
            <span style="font-size:var(--text-sm);color:var(--text-muted);">{{ activeFile }}</span>
            <button class="btn btn-primary btn-sm" :disabled="saving" @click="saveFile">
              {{ saving ? '保存中...' : '保存' }}
            </button>
          </div>
          <textarea
            class="form-textarea persona-editor"
            v-model="files[activeFile]"
            :placeholder="`${activeFile} 内容为空，点击此处开始编辑...`"
          ></textarea>
        </div>
      </div>
    </template>
  </div>
</template>

<style scoped>
.cluster-persona {
  display: flex;
  flex-direction: column;
  gap: var(--space-4);
}

.persona-editor {
  width: 100%;
  min-height: 60vh;
  padding: var(--space-4);
  border: 1px solid var(--border);
  border-radius: var(--radius-md);
  background: var(--surface-alt);
  color: var(--text);
  font-family: var(--font-mono);
  font-size: var(--text-sm);
  line-height: 1.6;
  resize: vertical;
  outline: none;
  tab-size: 2;
}

.persona-editor:focus {
  border-color: var(--accent);
}
</style>
