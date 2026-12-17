import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'
import { useToast } from '../../../composables/useToast'

// BUG-20261218-006 回归锁：集群人格文件 identity.get_files 失败 = 显式错误态 +
// 编辑面不渲染。identity.save_file 是整文件原子覆盖——旧形态读失败只弹一条
// 瞬时 toast、files 留 {}，编辑器以空白示人；在空白上敲几个字（或不敲直接保存）
// 即把真实 IDENTITY.md / SOUL.md 整文件覆盖。

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import ClusterPersona from '../ClusterPersona.vue'

const FAIL = 'connection lost: websocket disconnected'

function mockWith(failGet: boolean) {
  requestMock.mockImplementation((_m: string, cmd: string) => {
    if (cmd === 'identity.get_files') {
      return failGet ? Promise.reject(FAIL) : Promise.resolve({ identity: '# 真实身份', soul: '# 真实灵魂' })
    }
    return Promise.resolve({ saved: true })
  })
}

async function mountView() {
  const w = mount(ClusterPersona)
  await flushPromises()
  return w
}

beforeEach(() => {
  requestMock.mockReset()
  useToast().toasts.splice(0)
})

describe('ClusterPersona 读失败错误态（BUG-20261218-006）', () => {
  it('identity.get_files 失败 → 错误行 + 编辑器不渲染 + saveFile 函数级拦截 + 重试恢复', async () => {
    mockWith(true)
    const w = await mountView()
    const notice = w.find('[data-test="cluster-persona-load-error"]')
    expect(notice.exists()).toBe(true)
    expect(notice.text()).toContain(FAIL)
    expect(w.find('textarea').exists()).toBe(false)

    // 函数级闸：空白基底上的内容不得整文件写回
    const vm = w.vm as any
    vm.files = { 'IDENTITY.md': '在空白上敲的字' }
    requestMock.mockClear()
    await vm.saveFile()
    await flushPromises()
    expect(requestMock.mock.calls.filter(c => c[1] === 'identity.save_file')).toHaveLength(0)

    // 重试成功 → 编辑器恢复且反映真实内容
    mockWith(false)
    await w.find('[data-test="cluster-persona-load-error-retry"]').trigger('click')
    await flushPromises()
    expect(w.find('[data-test="cluster-persona-load-error"]').exists()).toBe(false)
    const ta = w.find('textarea')
    expect(ta.exists()).toBe(true)
    expect((ta.element as HTMLTextAreaElement).value).toBe('# 真实身份')

    // 阳性对照：读取恢复后同一写路径放行
    requestMock.mockClear()
    vm.files = { 'IDENTITY.md': '# 改后的身份' }
    await vm.saveFile()
    await flushPromises()
    const saves = requestMock.mock.calls.filter(c => c[1] === 'identity.save_file')
    expect(saves).toHaveLength(1)
    expect(saves[0][2]).toEqual({ file: 'IDENTITY.md', content: '# 改后的身份' })
    w.unmount()
  })

  it('读取全成功 → 无错误行、编辑器可用（回归护栏）', async () => {
    mockWith(false)
    const w = await mountView()
    expect(w.findAll('.load-notice')).toHaveLength(0)
    expect((w.find('textarea').element as HTMLTextAreaElement).value).toBe('# 真实身份')
    w.unmount()
  })
})
