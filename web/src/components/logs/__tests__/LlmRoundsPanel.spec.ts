import { describe, it, expect, vi, beforeEach } from 'vitest'
import { mount, flushPromises } from '@vue/test-utils'

// v3 批次 3（B8）：LlmRoundsPanel —— 会话报文子页（sessions.llm_logs
// 直读快路径）。折叠拉取轮清单（带会话缓存）/ 杂务尾缀徽标 / 点轮拉
// 文件内容（首文件默认展开）/ 2MB 截断标记 / 未绑定键空清单提示。

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import LlmRoundsPanel from '../LlmRoundsPanel.vue'

function roundList(over: Partial<any> = {}) {
  return {
    rounds: [
      {
        name: '2026-11-28_12-00-00.000003_cc_subagent',
        is_aux: false,
        is_subagent: true,
        files: ['00.request.md'],
      },
      {
        name: '2026-11-28_11-00-00.000002_bb_aux',
        is_aux: true,
        is_subagent: false,
        files: ['00.request.md'],
      },
      {
        name: '2026-11-28_10-00-00.000001_aa',
        is_aux: false,
        is_subagent: false,
        files: ['00.request.md', '02.AI.Response.md'],
      },
    ],
    ...over,
  }
}

function roundDetail(over: Partial<any> = {}) {
  return {
    round: '2026-11-28_10-00-00.000001_aa',
    files: [
      { name: '00.request.md', content: 'user question', truncated: false },
      { name: '02.AI.Response.md', content: 'answer text', truncated: false },
    ],
    ...over,
  }
}

async function mountPanel(session = 's1') {
  const wrapper = mount(LlmRoundsPanel, { props: { session } })
  await flushPromises()
  return wrapper
}

beforeEach(() => {
  requestMock.mockReset()
})

describe('LlmRoundsPanel', () => {
  it('默认折叠不拉取；展开后拉轮清单并显示轮数', async () => {
    requestMock.mockResolvedValue(roundList())
    const wrapper = await mountPanel()

    expect(requestMock).not.toHaveBeenCalled()
    expect(wrapper.find('.panel-body').exists()).toBe(false)

    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('sessions', 'llm_logs', { session_id: 's1' })
    expect(wrapper.find('.toggle-count').text()).toContain('3 轮')

    // 会话缓存：折叠再展开不重复拉取
    await wrapper.find('.panel-toggle').trigger('click')
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    expect(requestMock).toHaveBeenCalledTimes(1)
    wrapper.unmount()
  })

  it('轮行渲染杂务/子代理徽标；点轮拉文件内容且首文件默认展开', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'llm_logs' && data?.dir) {
        expect(data).toEqual({ session_id: 's1', dir: '2026-11-28_10-00-00.000001_aa' })
        return Promise.resolve(roundDetail())
      }
      if (cmd === 'llm_logs') return Promise.resolve(roundList())
      return Promise.reject(new Error('unexpected ' + cmd))
    })
    const wrapper = await mountPanel()
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()

    const rows = wrapper.findAll('.round-row')
    expect(rows.length).toBe(3)
    expect(rows[0].text()).toContain('🧩 子代理')
    expect(rows[1].text()).toContain('🧹 压缩杂务')
    expect(rows[2].text()).toContain('2 个文件')

    await rows[2].find('.round-head').trigger('click')
    await flushPromises()
    const fileBlocks = wrapper.findAll('.file-block')
    expect(fileBlocks.length).toBe(2)
    // 首文件默认展开（内容可见），第二个折叠（pre 不渲染）。
    expect(fileBlocks[0].find('pre').text()).toContain('user question')
    expect(fileBlocks[1].find('pre').exists()).toBe(false)
    wrapper.unmount()
  })

  it('截断文件显示标记；无报文会话显示提示', async () => {
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'llm_logs' && data?.dir) {
        return Promise.resolve(
          roundDetail({
            files: [{ name: '01.AI.Request.raw.json', content: '', truncated: true }],
          }),
        )
      }
      if (cmd === 'llm_logs') return Promise.resolve(roundList())
      return Promise.reject(new Error('unexpected ' + cmd))
    })
    const wrapper = await mountPanel()
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    await wrapper.findAll('.round-row')[0].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.trunc-flag').exists()).toBe(true)
    wrapper.unmount()

    // 空清单会话：诚实提示。
    requestMock.mockResolvedValue(roundList({ rounds: [] }))
    const wrapper2 = await mountPanel()
    await wrapper2.find('.panel-toggle').trigger('click')
    await flushPromises()
    expect(wrapper2.find('.panel-hint').text()).toContain('无 LLM 报文记录')
    wrapper2.unmount()
  })

  it('切换会话清空快照并重新拉取', async () => {
    requestMock.mockResolvedValue(roundList())
    const wrapper = await mountPanel()
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    expect(wrapper.find('.toggle-count').text()).toContain('3 轮')

    requestMock.mockResolvedValue(roundList({ rounds: [] }))
    await wrapper.setProps({ session: 's2' })
    await flushPromises()
    expect(requestMock).toHaveBeenCalledWith('sessions', 'llm_logs', { session_id: 's2' })
    expect(wrapper.find('.toggle-count').exists()).toBe(false)
    wrapper.unmount()
  })
})

// BUG-20261228-105：同会话快速连点两轮 + 切会话的乱序响应守卫。WSAPI
// 逐请求并发派发（websocket_handler tokio::spawn），响应到达顺序不保证。
// 回归锁：旧轮晚到响应只进缓存不覆写新轮展示；代次独占熄灯 + 缓存命中
// 熄灯 + 切会话重置——detailLoading 不得卡死成永久「加载中」。
describe('LlmRoundsPanel 乱序响应守卫（BUG-20261228-105）', () => {
  /** ra/rb 两轮；各自详情响应由门闸放行（releaseRa/releaseRb），可造任意
   *  到达顺序。清单响应立即返回。 */
  function installGatedMock() {
    let releaseRa: () => void = () => {}
    let releaseRb: () => void = () => {}
    const gateRa = new Promise<void>(r => { releaseRa = r })
    const gateRb = new Promise<void>(r => { releaseRb = r })
    requestMock.mockImplementation((_m: string, cmd: string, data?: any) => {
      if (cmd === 'llm_logs' && data?.dir === 'ra') {
        return gateRa.then(() =>
          roundDetail({ round: 'ra', files: [{ name: '00.request.md', content: 'CONTENT-A', truncated: false }] }),
        )
      }
      if (cmd === 'llm_logs' && data?.dir === 'rb') {
        return gateRb.then(() =>
          roundDetail({ round: 'rb', files: [{ name: '00.request.md', content: 'CONTENT-B', truncated: false }] }),
        )
      }
      if (cmd === 'llm_logs')
        return Promise.resolve(
          roundList({
            rounds: [
              { name: 'ra', is_aux: false, is_subagent: false, files: ['00.request.md'] },
              { name: 'rb', is_aux: false, is_subagent: false, files: ['00.request.md'] },
            ],
          }),
        )
      return Promise.reject(new Error('unexpected ' + cmd))
    })
    return { releaseRa, releaseRb }
  }

  it('同会话连点两轮：旧轮晚到响应只进缓存，不覆写新轮展示', async () => {
    const g = installGatedMock()
    const wrapper = await mountPanel()
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    let rows = wrapper.findAll('.round-row')
    // 点 ra（在途挂起）→ 连点 rb（也在途）。
    await rows[0].find('.round-head').trigger('click')
    await rows[1].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.round-detail .panel-hint').text()).toContain('加载中')
    // rb 先回 → 展示 B。
    g.releaseRb()
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-B')
    // ra 此刻才晚到——过期代次不得覆写（缺陷形态：A 的内容挂在 rb 标题下）。
    g.releaseRa()
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-B')
    expect(wrapper.find('.round-detail').text()).not.toContain('CONTENT-A')
    // 回点 ra：A 的响应已入库（缓存按轮名键控），命中直出、不再发请求。
    rows = wrapper.findAll('.round-row')
    await rows[0].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-A')
    expect(wrapper.find('.round-detail').text()).not.toContain('CONTENT-B')
    expect(wrapper.find('.round-detail .panel-hint').exists()).toBe(false)
    const detailCalls = requestMock.mock.calls.filter((c: any[]) => c[2]?.dir)
    expect(detailCalls.length).toBe(2)
    wrapper.unmount()
  })

  it('在途期间连点缓存轮 + 切会话回切：loading 不卡死，缓存直出', async () => {
    const g = installGatedMock()
    const wrapper = await mountPanel()
    await wrapper.find('.panel-toggle').trigger('click')
    await flushPromises()
    let rows = wrapper.findAll('.round-row')
    // rb 先点先回 → 进缓存。
    await rows[1].find('.round-head').trigger('click')
    g.releaseRb()
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-B')
    // ra 发出后不放行（在途挂起，loading=true）→ 连点缓存轮 rb：必须立即
    // 熄灯直出（缓存命中熄灯回归锁；缺陷形态：loading 卡死 → 永远「加载中」，
    // 缓存内容永不渲染）。
    rows = wrapper.findAll('.round-row')
    await rows[0].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.round-detail .panel-hint').text()).toContain('加载中')
    rows = wrapper.findAll('.round-row')
    await rows[1].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-B')
    expect(wrapper.find('.round-detail .panel-hint').exists()).toBe(false)
    // 切会话再回切：在途 ra 仍挂着，缓存命中路径依旧直出（切会话重置加载态）。
    await wrapper.setProps({ session: 's2' })
    await flushPromises()
    await wrapper.setProps({ session: 's1' })
    await flushPromises()
    rows = wrapper.findAll('.round-row')
    await rows[1].find('.round-head').trigger('click')
    await flushPromises()
    expect(wrapper.find('.round-detail').text()).toContain('CONTENT-B')
    expect(wrapper.find('.round-detail .panel-hint').exists()).toBe(false)
    wrapper.unmount()
    g.releaseRa() // 收尾放行，避免句柄悬挂
  })
})
