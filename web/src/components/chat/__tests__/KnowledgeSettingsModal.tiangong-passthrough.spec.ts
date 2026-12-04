// KnowledgeSettingsModal 抹键修复回归（天工系统 B2，2026-12-03）：
// 弹窗只编辑 enabled/pairs 两键，保存必须 spread 既有 config 回传——
// knowledge.set 走 typed 整档保存，回传缺键 = config 的 tiangong 段被
// 静默抹除（typed save round-trip 只保留载荷里出现的键）。本规格钉住
// 「保存载荷与 saved 事件载荷都携带既有 tiangong 键」。
import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../../composables/useToast'

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import KnowledgeSettingsModal from '../KnowledgeSettingsModal.vue'

const TIANGONG_SECTION = {
  max_files_per_run: 2000,
  concurrency: 4,
  file_retry: 2,
  single_file_read_cap_bytes: 524288,
}

function baseProps(over: Record<string, unknown> = {}) {
  return {
    sessionId: '',
    configPath: 'C:\\ws\\config\\config.knowledge.json',
    config: {
      enabled: true,
      pairs: [{ code_root: 'C:\\proj-a', info_root: 'C:\\kb-a', tiangong_load: 'pointer' }],
      tiangong: TIANGONG_SECTION,
      ...over,
    },
  }
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  requestMock.mockResolvedValue({})
})

function setPayload(): any {
  const call = requestMock.mock.calls.find(([m, c]: any[]) => m === 'knowledge' && c === 'set')
  return call?.[2] ?? null
}

describe('KnowledgeSettingsModal · tiangong 键透传（抹键修复回归）', () => {
  it('保存载荷携带既有 tiangong 键（enabled/pairs 为编辑值，其余原样）', async () => {
    const w = mount(KnowledgeSettingsModal, { props: baseProps() })
    await flushPromises()
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()

    const payload = setPayload()
    expect(payload).not.toBeNull()
    expect(payload.session_id).toBe('')
    expect(payload.config.enabled).toBe(true)
    expect(payload.config.pairs).toEqual([
      { code_root: 'C:\\proj-a', info_root: 'C:\\kb-a', tiangong_load: 'pointer' },
    ])
    // 回归锁：tiangong 键必须在载荷里（缺键 = typed save 静默抹段）。
    expect(payload.config.tiangong).toEqual(TIANGONG_SECTION)
    w.unmount()
  })

  it('saved 事件载荷同样携带 tiangong 键（父组件原位刷新不丢面）', async () => {
    const w = mount(KnowledgeSettingsModal, { props: baseProps() })
    await flushPromises()
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()

    const saved = w.emitted('saved')
    expect(saved).toBeTruthy()
    const merged = saved![0][0] as Record<string, unknown>
    expect(merged.enabled).toBe(true)
    expect(merged.tiangong).toEqual(TIANGONG_SECTION)
    w.unmount()
  })

  it('config 无 tiangong 键（旧网关）→ 保存不虚构该键', async () => {
    const props = baseProps()
    delete (props.config as Record<string, unknown>).tiangong
    const w = mount(KnowledgeSettingsModal, { props })
    await flushPromises()
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()

    const payload = setPayload()
    expect('tiangong' in payload.config).toBe(false)
    w.unmount()
  })

  it('编辑配对后保存：pairs 更新且 tiangong 键仍透传', async () => {
    const w = mount(KnowledgeSettingsModal, { props: baseProps() })
    await flushPromises()
    const inputs = w.findAll('input.form-input')
    await inputs[0].setValue('C:\\proj-b')
    await inputs[1].setValue('C:\\kb-b')
    await w.find('[data-test="kb-save"]').trigger('click')
    await flushPromises()

    const payload = setPayload()
    expect(payload.config.pairs).toEqual([
      { code_root: 'C:\\proj-b', info_root: 'C:\\kb-b', tiangong_load: 'pointer' },
    ])
    expect(payload.config.tiangong).toEqual(TIANGONG_SECTION)
    w.unmount()
  })
})
