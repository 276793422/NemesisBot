// LoopsView 循环管理面回归锁（BUG-20270101-009）：
// pause/resume WSAPI 回执的 warning 字段必须消费（toast.warn）——
// BUG-20261215-006 补了后端字段但 Dashboard 此前整包丢弃响应体（僵尸
// active 零感知）。两形态：带 warning → success + warn 双 toast；
// 不带 warning → 仅 success（不误报）。
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: requestMock, connected: { value: true } }),
}))
const toastMocks = vi.hoisted(() => ({
  success: vi.fn(),
  warn: vi.fn(),
  error: vi.fn(),
}))
vi.mock('../../composables/useToast', () => ({
  useToast: () => toastMocks,
}))

import LoopsView from '../LoopsView.vue'

const ROW = {
  id: 'L1',
  goal: '每日检查',
  status: 'parked',
  created_by: 'user',
  session_key: 'main',
  budget: {},
  spent: {},
}

beforeEach(() => {
  requestMock.mockReset()
  toastMocks.success.mockReset()
  toastMocks.warn.mockReset()
  toastMocks.error.mockReset()
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'list') return Promise.resolve({ loops: [ROW] })
    if (cmd === 'get') return Promise.resolve({ ...ROW })
    return Promise.resolve({})
  })
})

async function mountWithRow() {
  const w = mount(LoopsView)
  await flushPromises()
  expect(w.find('[data-testid="loop-row-0"]').exists()).toBe(true)
  return w
}

describe('LoopsView pause/resume warning 消费（BUG-20270101-009）', () => {
  it('resume 回执带 warning → success toast 后补发 warn toast（原文透传）', async () => {
    const WARNING = '恢复后无排程（一次性排程已消费且无 cron）——agent loops(action=wakeup) 重排前不会被唤醒'
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'list') return Promise.resolve({ loops: [ROW] })
      if (cmd === 'get') return Promise.resolve({ ...ROW })
      if (cmd === 'resume') return Promise.resolve({ status: 'active', warning: WARNING })
      return Promise.resolve({})
    })
    const w = await mountWithRow()
    await w.find('[data-testid="resume-0"]').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('loops', 'resume', { id: 'L1' })
    expect(toastMocks.success).toHaveBeenCalledWith('Loop L1 已恢复')
    expect(toastMocks.warn).toHaveBeenCalledTimes(1)
    expect(toastMocks.warn).toHaveBeenCalledWith(WARNING)
    expect(toastMocks.error).not.toHaveBeenCalled()
    w.unmount()
  })

  it('resume 回执无 warning → 仅 success，不误发 warn', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'list') return Promise.resolve({ loops: [ROW] })
      if (cmd === 'get') return Promise.resolve({ ...ROW })
      if (cmd === 'resume') return Promise.resolve({ status: 'active' })
      return Promise.resolve({})
    })
    const w = await mountWithRow()
    await w.find('[data-testid="resume-0"]').trigger('click')
    await flushPromises()
    expect(toastMocks.success).toHaveBeenCalledWith('Loop L1 已恢复')
    expect(toastMocks.warn).not.toHaveBeenCalled()
    expect(toastMocks.error).not.toHaveBeenCalled()
    w.unmount()
  })

  it('pause 正常回执 → 仅 success（后端 pause 无 warning 形态）', async () => {
    requestMock.mockImplementation((_m: string, cmd: string) => {
      if (cmd === 'list') return Promise.resolve({ loops: [{ ...ROW, status: 'active' }] })
      if (cmd === 'get') return Promise.resolve({ ...ROW, status: 'active' })
      if (cmd === 'pause') return Promise.resolve({ status: 'paused' })
      return Promise.resolve({})
    })
    const w = await mountWithRow()
    await w.find('[data-testid="pause-0"]').trigger('click')
    await flushPromises()
    expect(toastMocks.success).toHaveBeenCalledWith('Loop L1 已暂停')
    expect(toastMocks.warn).not.toHaveBeenCalled()
    expect(toastMocks.error).not.toHaveBeenCalled()
    w.unmount()
  })
})
