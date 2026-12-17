import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../composables/useToast'

// BUG-20261218-006 回归锁：profile.manual_get 读失败 = 显式错误态 +
// manual_save 停用。旧形态 catch 静默、draft 留 ''；manual_save 是
// {scope, lines} 整体替换语义，以空草稿保存 = 抹掉全部手动习惯。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: () => {},
}))

import ProfileView from '../ProfileView.vue'

const FAIL = 'db locked: database is busy'

function mockWith(failDialogue: boolean) {
  requestMock.mockImplementation(async (_m: string, cmd: string, data?: any) => {
    if (cmd === 'list') return { enabled: true, enabled_at: '2026-12-01T08:00:00+08:00', ui_telemetry: true, habits: [] }
    if (cmd === 'manual_get') {
      if (data?.scope === 'dialogue') return failDialogue ? Promise.reject(FAIL) : { scope: 'dialogue', lines: ['回复保持简短'] }
      return { scope: 'project', lines: [] }
    }
    if (cmd === 'preview') {
      if (data?.scope === 'dialogue') return failDialogue ? Promise.reject(FAIL) : { scope: 'dialogue', preview: '- [风格] 简短', manual_count: 1 }
      return { scope: 'project', preview: '', manual_count: 0 }
    }
    return {}
  })
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
  mockWith(false)
})

describe('ProfileView 读失败错误态（BUG-20261218-006）', () => {
  it('对话侧 manual_get 失败 → 卡内错误行替身编辑器 + manual_save 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = mount(ProfileView)
    await flushPromises()
    const card = w.find('[data-testid="inject-card-dialogue"]')
    const notice = card.find('[data-test="profile-inject-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain('读取失败')
    expect(notice.text()).toContain(FAIL)
    // 项目侧读取正常：无错误行、编辑器在
    expect(w.find('[data-testid="inject-card-project"] [data-test="profile-inject-load-error"]').exists()).toBe(false)
    // 对话侧编辑器与保存被替身
    expect(w.find('[data-testid="manual-editor-dialogue"]').exists()).toBe(false)
    expect(w.find('[data-testid="manual-save-dialogue"]').exists()).toBe(false)

    // 函数级闸：绕过停用面直接 saveManual 不发送整体替换
    const vm = w.vm as any
    requestMock.mockClear()
    vm.saveManual('dialogue')
    await flushPromises()
    expect(requestMock.mock.calls.filter(c => c[1] === 'manual_save')).toHaveLength(0)
    expect(useToast().toasts.some(t => t.message.includes('暂不可保存'))).toBe(true)

    // 重试成功 → 错误行消失、草稿回显现状、保存恢复（lines 整体替换载荷）
    mockWith(false)
    await notice.find('button').trigger('click')
    await flushPromises()
    expect(card.find('[data-test="profile-inject-load-error"]').exists()).toBe(false)
    const editor = w.find('[data-testid="manual-editor-dialogue"]')
    expect((editor.element as HTMLTextAreaElement).value).toBe('回复保持简短')
    await editor.setValue('手写一条')
    requestMock.mockClear()
    await w.find('[data-testid="manual-save-dialogue"]').trigger('click')
    await flushPromises()
    const saves = requestMock.mock.calls.filter(c => c[1] === 'manual_save')
    expect(saves).toHaveLength(1)
    expect(saves[0][2]).toEqual({ scope: 'dialogue', lines: ['手写一条'] })
    w.unmount()
  })

  it('读取成功 → 无错误行、草稿回显现状（回归护栏）', async () => {
    const w = mount(ProfileView)
    await flushPromises()
    expect(w.findAll('[data-test="profile-inject-load-error"]')).toHaveLength(0)
    expect((w.find('[data-testid="manual-editor-dialogue"]').element as HTMLTextAreaElement).value).toBe('回复保持简短')
    w.unmount()
  })
})
