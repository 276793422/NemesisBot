import { mount } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach, afterEach } from 'vitest'

// ApprovalCard（M7 审批卡模态）：
// - 无 pending 时不渲染；
// - SSE 事件后渲染卡（操作/目标/理由/风险徽标/倒计时）；
// - 批准/拒绝按钮 → respondTo → WSAPI approval.respond；
// - respond 成功后卡片消失。

const sseHandlers = new Map<string, (data?: unknown) => void>()
const wsapiRequest = vi.fn()

vi.mock('../../composables/useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    sseHandlers.set(type, handler)
  }),
  off: vi.fn(),
}))

vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: wsapiRequest }),
}))

vi.mock('../../composables/useToast', () => ({
  useToast: () => ({
    toasts: [],
    info: vi.fn(),
    success: vi.fn(),
    warn: vi.fn(),
    error: vi.fn(),
    remove: vi.fn(),
  }),
}))

import { useApprovals, _resetApprovalsForTest } from '../../composables/useApprovals'
import ApprovalCard from '../ApprovalCard.vue'

function fireApproval(data: Record<string, unknown>) {
  sseHandlers.get('approval-requested')!(data)
}

function makePayload(requestId: string, overrides: Record<string, unknown> = {}) {
  return {
    request_id: requestId,
    operation: 'process_exec',
    target: 'cargo publish',
    risk_level: 'HIGH',
    reason: 'rule: exec-publish',
    timeout_secs: 60,
    age_secs: 0,
    ...overrides,
  }
}

beforeEach(() => {
  _resetApprovalsForTest()
  sseHandlers.clear()
  wsapiRequest.mockReset().mockResolvedValue({ delivered: true })
  vi.useFakeTimers()
})

afterEach(() => {
  vi.useRealTimers()
})

async function mounted() {
  const { initApprovals } = useApprovals()
  const w = mount(ApprovalCard)
  initApprovals()
  return w
}

describe('ApprovalCard', () => {
  it('无 pending 时不渲染模态', async () => {
    const w = await mounted()
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  it('SSE 事件后渲染卡：操作/目标/理由/风险徽标齐全', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-view'))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('.approval-backdrop').exists()).toBe(true)
    expect(w.find('.approval-card').classes()).toContain('high')
    expect(w.text()).toContain('process_exec')
    expect(w.text()).toContain('cargo publish')
    expect(w.text()).toContain('rule: exec-publish')
    expect(w.find('.badge-error').exists()).toBe(true)
    w.unmount()
  })

  it('倒计时显示剩余秒数并逐秒递减', async () => {
    const w = await mounted()
    // now ref 初值是模块收集时刻的真实时钟；先走一跳 interval 对齐 fake 时钟。
    vi.advanceTimersByTime(1000)
    await w.vm.$nextTick()
    fireApproval(makePayload('r-cd', { timeout_secs: 30 }))
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-countdown').text()).toContain('30s')

    vi.advanceTimersByTime(5000)
    await w.vm.$nextTick()
    expect(w.find('.approval-countdown').text()).toContain('25s')
    w.unmount()
  })

  it('CRITICAL 风险走 critical 边框 + 错误徽标', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-crit', { risk_level: 'CRITICAL' }))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('.approval-card').classes()).toContain('critical')
    expect(w.text()).toContain('严重')
    w.unmount()
  })

  it('点批准 → WSAPI respond approved=true → 卡片消失', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-btn', { pattern: 'cargo publish *' }))
    await vi.advanceTimersByTimeAsync(0)

    const buttons = w.findAll('button')
    const approve = buttons.find(b => b.text() === '批准')!
    const deny = buttons.find(b => b.text() === '拒绝')!
    expect(approve).toBeTruthy()
    expect(deny).toBeTruthy()

    await approve.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-btn',
      approved: true,
      always: false,
    })
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  it('点拒绝 → WSAPI respond approved=false', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-deny'))
    await vi.advanceTimersByTimeAsync(0)

    const deny = w.findAll('button').find(b => b.text() === '拒绝')!
    await deny.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-deny',
      approved: false,
      always: false,
    })
    w.unmount()
  })

  // ---- F3（总是允许：pattern 回显 + 层级安全门 UX 镜像）----

  it('F3: exec + pattern → 「总是允许」可见，回显 pattern，点击 respond always=true', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-always', { pattern: 'cargo publish *' }))
    await vi.advanceTimersByTimeAsync(0)

    // 确认串回显：用户看到的就是将写入规则的 pattern。
    expect(w.find('.approval-always-scope').text()).toContain('cargo publish *')
    const always = w.findAll('button').find(b => b.text() === '总是允许')
    expect(always).toBeTruthy()

    await always!.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-always',
      approved: true,
      always: true,
    })
    w.unmount()
  })

  it('F3: CRITICAL 非 exec → 「总是允许」隐藏（层级安全门）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-crit-w', {
        operation: 'file_write',
        target: '/etc/passwd',
        risk_level: 'CRITICAL',
        pattern: '/etc/passwd',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(
      w.findAll('button').find(b => b.text() === '总是允许'),
    ).toBeUndefined()
    expect(w.find('.approval-always-scope').exists()).toBe(false)
    w.unmount()
  })

  it('F3: CRITICAL exec → 「总是允许」可见（exec 豁免）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-crit-exec', { risk_level: 'CRITICAL', pattern: 'cargo build *' }),
    )
    await vi.advanceTimersByTimeAsync(0)
    expect(
      w.findAll('button').find(b => b.text() === '总是允许'),
    ).toBeTruthy()
    w.unmount()
  })

  it('F3: 无 pattern（空/缺省）→ 「总是允许」隐藏', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-nopat'))
    await vi.advanceTimersByTimeAsync(0)
    expect(
      w.findAll('button').find(b => b.text() === '总是允许'),
    ).toBeUndefined()
    expect(w.find('.approval-always-scope').exists()).toBe(false)
    w.unmount()
  })

  it('F3: credential_use 凭据卡 → 「总是允许」隐藏（死信收敛：合成 op 无消费者，免卡走 vault 开关/域绑定）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-cred', {
        operation: 'credential_use',
        target: 'exec',
        risk_level: 'HIGH',
        pattern: 'exec',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)
    expect(
      w.findAll('button').find(b => b.text() === '总是允许'),
    ).toBeUndefined()
    expect(w.find('.approval-always-scope').exists()).toBe(false)
    w.unmount()
  })

  // ---- F6（拒绝备注：输入框 + deny 携带 note + 竞速摘卡）----

  it('F6: 备注输入后点拒绝 → respond 带 note；无输入 → 不带 note 键', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-note', { target: 'kubectl delete pod x' }))
    await vi.advanceTimersByTimeAsync(0)

    const input = w.find('.approval-note-input')
    expect(input.exists()).toBe(true)
    await input.setValue('这是生产集群，用 staging 试')

    const deny = w.findAll('button').find(b => b.text() === '拒绝')!
    await deny.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-note',
      approved: false,
      always: false,
      note: '这是生产集群，用 staging 试',
    })

    // 第二张卡：不填备注直接拒绝 → payload 无 note 键。
    fireApproval(makePayload('r-nonote'))
    await vi.advanceTimersByTimeAsync(0)
    const deny2 = w.findAll('button').find(b => b.text() === '拒绝')!
    await deny2.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenLastCalledWith('approval', 'respond', {
      request_id: 'r-nonote',
      approved: false,
      always: false,
    })
    w.unmount()
  })

  it('F6: 点批准不携带备注（note 仅拒绝语义）', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-appr'))
    await vi.advanceTimersByTimeAsync(0)
    await w.find('.approval-note-input').setValue('随手批的')

    const approve = w.findAll('button').find(b => b.text() === '批准')!
    await approve.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-appr',
      approved: true,
      always: false,
    })
    w.unmount()
  })

  it('F6: approval-resolved 广播 → 卡片静默摘除（竞速败方无感关闭）', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-loser'))
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-backdrop').exists()).toBe(true)

    sseHandlers.get('approval-resolved')!({ request_id: 'r-loser', decision: 'denied' })
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  // ---- M5（2026-10-10 集群无人值守硬化：远程审批分区）----

  function fireRemoteApproval(data: Record<string, unknown>) {
    sseHandlers.get('approval-remote-requested')!(data)
  }

  function makeRemotePayload(requestId: string, overrides: Record<string, unknown> = {}) {
    return {
      request_id: requestId,
      short_id: requestId.slice(0, 8),
      worker: 'node-b',
      operation: 'process_exec',
      target: 'rm -rf build/',
      risk_level: 'CRITICAL',
      reason: '看板 #7 子任务执行',
      issue_number: 7,
      timeout_secs: 300,
      age_secs: 0,
      ...overrides,
    }
  }

  it('M5: SSE approval-remote-requested → 远程卡渲染（节点徽标/短号/单号），无「总是允许」', async () => {
    const w = await mounted()
    fireRemoteApproval(makeRemotePayload('11111111-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('.approval-backdrop').exists()).toBe(true)
    expect(w.find('.approval-card.remote').exists()).toBe(true)
    expect(w.text()).toContain('远程审批')
    expect(w.text()).toContain('节点：node-b')
    expect(w.text()).toContain('11111111')
    expect(w.text()).toContain('看板 #7')
    expect(w.text()).toContain('rm -rf build/')
    expect(w.find('.badge-error').exists()).toBe(true)
    // 远程批复永远不记忆规则：无 pattern 回显、无「总是允许」按钮。
    expect(w.find('.approval-always-scope').exists()).toBe(false)
    expect(
      w.findAll('button').find(b => b.text() === '总是允许'),
    ).toBeUndefined()
    w.unmount()
  })

  it('M5: 点批准 → WSAPI approval.remote_respond approved=true → 卡片消失', async () => {
    const w = await mounted()
    fireRemoteApproval(makeRemotePayload('22222222-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)

    const approve = w.findAll('button').find(b => b.text() === '批准')!
    await approve.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'remote_respond', {
      request_id: '22222222-aaaa-bbbb-cccc-dddddddddddd',
      approved: true,
    })
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  it('M5: 远程拒绝带备注 → remote_respond 携带 note', async () => {
    const w = await mounted()
    fireRemoteApproval(makeRemotePayload('33333333-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)

    await w.find('.approval-note-input').setValue('目标路径不对，先确认')
    const deny = w.findAll('button').find(b => b.text() === '拒绝')!
    await deny.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'remote_respond', {
      request_id: '33333333-aaaa-bbbb-cccc-dddddddddddd',
      approved: false,
      note: '目标路径不对，先确认',
    })
    w.unmount()
  })

  it('M5: approval-remote-resolved 广播 → 远程卡静默摘除', async () => {
    const w = await mounted()
    fireRemoteApproval(makeRemotePayload('44444444-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-backdrop').exists()).toBe(true)

    sseHandlers.get('approval-remote-resolved')!({
      request_id: '44444444-aaaa-bbbb-cccc-dddddddddddd',
      decision: 'approved',
      source: 'board_comment',
    })
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  it('M5: initApprovals 拉 approval.remote_list 兜底补齐断线漏掉的卡', async () => {
    wsapiRequest.mockImplementation((_mod: string, cmd: string) =>
      cmd === 'remote_list'
        ? Promise.resolve({
            pending: [makeRemotePayload('55555555-aaaa-bbbb-cccc-dddddddddddd')],
          })
        : Promise.resolve({}),
    )
    const w = await mounted()
    await vi.advanceTimersByTimeAsync(0)

    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'remote_list', {}, 5000)
    expect(w.find('.approval-card.remote').exists()).toBe(true)
    expect(w.text()).toContain('55555555')
    w.unmount()
  })

  it('M5: 本地卡与远程卡并存（同一模态两张卡）', async () => {
    const w = await mounted()
    fireApproval(makePayload('local-1', { pattern: 'cargo publish *' }))
    fireRemoteApproval(makeRemotePayload('66666666-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.findAll('.approval-card').length).toBe(2)
    expect(w.find('.approval-card.remote').exists()).toBe(true)
    // 本地卡有「总是允许」资格、远程卡没有——按钮只出现在本地卡。
    expect(
      w.findAll('button').filter(b => b.text() === '总是允许').length,
    ).toBe(1)
    w.unmount()
  })

  // ---- BUG-20261031-254（授权卡自解释三字段）----
  // 后端 approval_card_fields（web_approval.rs 单一真相源）派生
  // why/impact/reject_note，SSE approval-requested（server.rs 展平）与
  // approval.pending（entry_json）两路载荷都携带；IM 通道审批卡同源三行
  // 已渲染，Web 卡此前接口/转换/渲染全链丢弃——「授权卡自解释」在
  // Dashboard 落空。BE 真实形状：reason 非空时 why == reason（回落文案
  // 只在 reason 空时出现），impact 按 op_type 推导，reject_note 固定口径。

  it('BUG-254: 载荷带三字段 → 卡片渲染「影响/拒绝后果」，why 与理由重复时不显示', async () => {
    const w = await mounted()
    // reason 非空的真实形状：why == reason 原文。
    fireApproval(
      makePayload('r-254a', {
        impact: '将在本机执行命令/进程：cargo publish',
        reject_note: '拒绝后本动作不执行、不产生任何效果；agent 会收到拒绝通知并继续对话。',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(w.text()).toContain('将在本机执行命令/进程：cargo publish')
    expect(w.text()).toContain('拒绝后本动作不执行、不产生任何效果')
    expect(w.find('.approval-reject-note').exists()).toBe(true)
    // why == reason → 「理由」行已承载同文，为什么行不渲染（防重复）。
    expect(w.text()).not.toContain('为什么')
    w.unmount()
  })

  it('BUG-254: reason 空时 why 为风险级回落文案 → 「为什么」行显示', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-254b', {
        reason: '',
        why: 'HIGH 级操作按安全策略需要人工确认',
        impact: '将发起网络访问：https://example.com',
        reject_note: '拒绝后本动作不执行、不产生任何效果；agent 会收到拒绝通知并继续对话。',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(w.text()).toContain('为什么')
    expect(w.text()).toContain('HIGH 级操作按安全策略需要人工确认')
    expect(w.text()).toContain('将发起网络访问：https://example.com')
    w.unmount()
  })

  it('BUG-254: 旧条目（无三字段）照常渲染，无空行残留', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-254c'))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('.approval-reject-note').exists()).toBe(false)
    expect(w.text()).not.toContain('为什么')
    expect(w.text()).not.toContain('拒绝后果')
    expect(w.text()).toContain('rule: exec-publish')
    w.unmount()
  })
  // ---- L07（2026-11-01：操作预览区——diff 染色 / 命令现场 / 无预览）----

  it('L07: diff 预览渲染 + 行首染色（+增/-删/文件头 meta），无预览键时无预览区', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-pv-diff', {
        operation: 'file_write',
        target: 'C:/proj/config.toml',
        preview: '--- a/C:/proj/config.toml\n+++ b/C:/proj/config.toml\n@@ -1,2 +1,2 @@\n keep\n-old = 1\n+new = 2\n',
        preview_format: 'diff',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    const pv = w.find('.approval-preview')
    expect(pv.exists()).toBe(true)
    expect(pv.text()).toContain('变更预览')

    const lines = pv.findAll('.approval-preview-body div')
    expect(lines[0].classes()).toContain('pv-meta') // --- 文件头
    expect(lines[1].classes()).toContain('pv-meta') // +++ 文件头
    expect(lines[2].classes()).toContain('pv-hunk') // @@
    expect(lines[3].classes()).toContain('pv-plain') // 上下文
    expect(lines[4].classes()).toContain('pv-del') // -old = 1
    expect(lines[5].classes()).toContain('pv-add') // +new = 2

    // 无 preview 的卡不渲染预览区。
    fireApproval(makePayload('r-pv-none'))
    await vi.advanceTimersByTimeAsync(0)
    const cards = w.findAll('.approval-card')
    expect(cards.length).toBe(2)
    expect(cards[1].find('.approval-preview').exists()).toBe(false)
    w.unmount()
  })

  it('L07: text 预览（命令现场）渲染为纯文本 pv-plain + 「操作预览」标题', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-pv-text', {
        preview: '将执行命令：\n```\nrm -rf build/\n```\n工作目录：C:/proj',
        preview_format: 'text',
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    const pv = w.find('.approval-preview')
    expect(pv.exists()).toBe(true)
    expect(pv.text()).toContain('操作预览')
    expect(pv.text()).toContain('rm -rf build/')
    // text 形态全行不染色（避免命令行首 `+` 误判为 diff 增行）。
    for (const line of pv.findAll('.approval-preview-body div')) {
      expect(line.classes()).toContain('pv-plain')
    }
    w.unmount()
  })

  // ---- 并行批审批聚合（BUG-A 第三层，2026-11-05）----
  // 同批 N 卡前端聚成一张批卡（全部批准/全部拒绝/全部总是允许，一次裁决
  // 整批走 WSAPI approval.respond_batch）；无批号卡保持原单卡渲染。分组
  // 是纯派生——任一成员被摘除后组自动收缩，全空组消亡。

  it('批聚合: 同批两卡聚成一张批卡（N 项清单 + 全部批准/全部拒绝），单卡并存', async () => {
    const w = await mounted()
    fireApproval(makePayload('bt-1', { batch_id: 'batch-r', target: 'target-one' }))
    fireApproval(
      makePayload('bt-2', { batch_id: 'batch-r', target: 'target-two', reason: 'rule: deploy' }),
    )
    fireApproval(makePayload('solo-beside', { target: 'echo stay' }))
    await vi.advanceTimersByTimeAsync(0)

    // 三张 pending → 两张卡（一张批卡 + 一张无批号单卡）。
    const cards = w.findAll('.approval-card')
    expect(cards).toHaveLength(2)
    const batch = w.find('.approval-card.batch')
    expect(batch.exists()).toBe(true)
    expect(batch.text()).toContain('并行批 · 2 项')
    expect(batch.text()).toContain('target-one')
    expect(batch.text()).toContain('target-two')
    expect(batch.text()).toContain('rule: deploy')
    expect(
      w.findAll('button').find(b => b.text() === '全部批准'),
    ).toBeTruthy()
    expect(
      w.findAll('button').find(b => b.text() === '全部拒绝'),
    ).toBeTruthy()
    w.unmount()
  })

  it('批聚合: 全部批准 → WSAPI approval.respond_batch → 整组摘卡（单卡保留）', async () => {
    wsapiRequest.mockResolvedValue({ responded: 2, skipped: 0 })
    const w = await mounted()
    fireApproval(makePayload('ba-1', { batch_id: 'batch-a', target: 'target-one' }))
    fireApproval(makePayload('ba-2', { batch_id: 'batch-a', target: 'target-two' }))
    fireApproval(makePayload('solo-stay', { target: 'echo stay' }))
    await vi.advanceTimersByTimeAsync(0)

    const approveAll = w.findAll('button').find(b => b.text() === '全部批准')!
    await approveAll.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-a',
      approved: true,
      always: false,
    })
    // 整组摘卡：批内两卡消失，无批号单卡不受影响。
    expect(w.find('.approval-card.batch').exists()).toBe(false)
    expect(w.text()).toContain('echo stay')
    expect(w.text()).not.toContain('target-one')
    w.unmount()
  })

  it('批聚合: 批内全部可记规则 → 全部总是允许可见（always 透传）；任一不可记则隐藏', async () => {
    const w = await mounted()
    fireApproval(makePayload('bw-1', { batch_id: 'batch-w', pattern: 'cargo publish *' }))
    fireApproval(
      makePayload('bw-2', { batch_id: 'batch-w', target: 'kubectl apply', pattern: 'kubectl apply *' }),
    )
    await vi.advanceTimersByTimeAsync(0)

    // 回显 = 批内 pattern 去重清单；按钮在 → 点击透传 always=true。
    const batch = w.find('.approval-card.batch')
    expect(batch.find('.approval-always-scope').text()).toContain('cargo publish *')
    expect(batch.find('.approval-always-scope').text()).toContain('kubectl apply *')
    const alwaysAll = w.findAll('button').find(b => b.text() === '全部总是允许')!
    await alwaysAll.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-w',
      approved: true,
      always: true,
    })

    // 新批：一项无 pattern（不可记规则）→ 按钮与「记住」行都不渲染。
    fireApproval(makePayload('bw-3', { batch_id: 'batch-np', target: 'target-x' }))
    await vi.advanceTimersByTimeAsync(0)
    const batchNp = w.find('.approval-card.batch')
    expect(batchNp.exists()).toBe(true)
    expect(
      w.findAll('button').find(b => b.text() === '全部总是允许'),
    ).toBeUndefined()
    expect(batchNp.find('.approval-always-scope').exists()).toBe(false)
    w.unmount()
  })

  it('批聚合: 风险徽标取批内最高 + 倒计时取最早到期 + 整批拒绝带备注', async () => {
    const w = await mounted()
    // now ref 与 fake 时钟对齐（ticker 先跳一拍）。
    vi.advanceTimersByTime(1000)
    fireApproval(makePayload('bm-1', { batch_id: 'batch-m', risk_level: 'HIGH' }))
    fireApproval(
      makePayload('bm-2', {
        batch_id: 'batch-m',
        target: 'rm -rf /',
        risk_level: 'CRITICAL',
        timeout_secs: 10,
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    const batch = w.find('.approval-card.batch')
    // 风险徽标 = 批内最高（CRITICAL 压过 HIGH）：critical 边框 + 严重徽标。
    expect(batch.classes()).toContain('critical')
    expect(batch.text()).toContain('严重')
    // 倒计时 = 批内最早到期（10s 项先自动拒绝）。
    expect(batch.find('.approval-countdown').text()).toContain('10s')

    await batch.find('.approval-note-input').setValue('整批先停')
    const denyAll = w.findAll('button').find(b => b.text() === '全部拒绝')!
    await denyAll.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-m',
      approved: false,
      always: false,
      note: '整批先停',
    })
    w.unmount()
  })

  it('批聚合: approval-resolved 摘除一名成员 → 批组收缩为 1 项仍批卡', async () => {
    const w = await mounted()
    fireApproval(makePayload('bs-1', { batch_id: 'batch-s', target: 'target-one' }))
    fireApproval(makePayload('bs-2', { batch_id: 'batch-s', target: 'target-two' }))
    await vi.advanceTimersByTimeAsync(0)
    expect(w.find('.approval-card.batch').text()).toContain('并行批 · 2 项')

    // 另一窗口裁决了 bs-1 → 广播到达 → 组收缩（剩 1 项仍是批卡，同批只剩
    // 一项语义一致，不降级成单卡）。
    sseHandlers.get('approval-resolved')!({ request_id: 'bs-1', decision: 'approved' })
    await vi.advanceTimersByTimeAsync(0)
    const batch = w.find('.approval-card.batch')
    expect(batch.exists()).toBe(true)
    expect(batch.text()).toContain('并行批 · 1 项')
    expect(batch.text()).toContain('target-two')
    expect(batch.text()).not.toContain('target-one')
    w.unmount()
  })

  // ---- #40 任务粒度授权（2026-12-05：「🧷 本任务内允许」= always + task_scope）----
  // 任务内规则挂在卡自身的会话键上：闸 = 「总是允许」闸（canAlways）+ 卡带
  // 会话键。无会话键的卡后端会降级成全局规则——不给入口（防「以为只对
  // 本任务生效却写成全局」的误导）。

  const SESSION_40 = 'agent:main:session:s-task-40'

  it('#40: 带会话键 + pattern → 「本任务内允许」可见 + 作用域说明行；点击 → always+task_scope 双旗标', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-task-1', { pattern: 'cargo test *', session_key: SESSION_40 }))
    await vi.advanceTimersByTimeAsync(0)

    const btn = w.find('[data-test="approval-allow-in-task"]')
    expect(btn.exists()).toBe(true)
    expect(btn.text()).toContain('本任务内允许')
    // 两枚记忆钮并存 → 作用域说明行在场（点明全局 vs 任务内差别）。
    const hint = w.find('.approval-scope-hint')
    expect(hint.exists()).toBe(true)
    expect(hint.text()).toContain('全局规则')
    expect(hint.text()).toContain('任务结束自动清除')
    // 「总是允许」照常在场（两钮并存，非替换）。
    expect(w.findAll('button').find(b => b.text() === '总是允许')).toBeTruthy()

    await btn.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond', {
      request_id: 'r-task-1',
      approved: true,
      always: true,
      task_scope: true,
    })
    expect(w.find('.approval-backdrop').exists()).toBe(false)
    w.unmount()
  })

  it('#40: 无会话键 → 「本任务内允许」隐藏（后端会降级成全局规则），「总是允许」照常', async () => {
    const w = await mounted()
    fireApproval(makePayload('r-task-2', { pattern: 'cargo test *' }))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('[data-test="approval-allow-in-task"]').exists()).toBe(false)
    expect(w.find('.approval-scope-hint').exists()).toBe(false)
    expect(w.findAll('button').find(b => b.text() === '总是允许')).toBeTruthy()
    w.unmount()
  })

  it('#40: CRITICAL 非 exec（「总是允许」闸不过）→ 「本任务内允许」同样隐藏（闸同源）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-task-3', {
        operation: 'file_write',
        target: '/etc/passwd',
        risk_level: 'CRITICAL',
        pattern: '/etc/passwd',
        session_key: SESSION_40,
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('[data-test="approval-allow-in-task"]').exists()).toBe(false)
    w.unmount()
  })

  it('#40: CRITICAL exec + 会话键 → 「本任务内允许」可见（exec 豁免同样适用）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-task-4', { risk_level: 'CRITICAL', pattern: 'cargo build *', session_key: SESSION_40 }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('[data-test="approval-allow-in-task"]').exists()).toBe(true)
    w.unmount()
  })

  it('#40: credential_use 凭据卡 → 「本任务内允许」隐藏（死信收敛闸同源）', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('r-task-5', {
        operation: 'credential_use',
        target: 'exec',
        risk_level: 'HIGH',
        pattern: 'exec',
        session_key: SESSION_40,
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('[data-test="approval-allow-in-task"]').exists()).toBe(false)
    w.unmount()
  })

  it('#40: 批卡——批内每项都带会话键 + pattern → 「全部本任务内允许」→ respond_batch always+task_scope', async () => {
    wsapiRequest.mockResolvedValue({ responded: 2, skipped: 0 })
    const w = await mounted()
    fireApproval(
      makePayload('tb-1', { batch_id: 'batch-t', pattern: 'cargo test *', session_key: SESSION_40 }),
    )
    fireApproval(
      makePayload('tb-2', {
        batch_id: 'batch-t',
        target: 'kubectl apply',
        pattern: 'kubectl apply *',
        session_key: SESSION_40,
      }),
    )
    await vi.advanceTimersByTimeAsync(0)

    const batch = w.find('.approval-card.batch')
    expect(batch.find('.approval-scope-hint').exists()).toBe(true)
    const btn = batch.find('[data-test="approval-batch-allow-in-task"]')
    expect(btn.exists()).toBe(true)
    expect(btn.text()).toContain('本任务内允许')

    await btn.trigger('click')
    await vi.advanceTimersByTimeAsync(0)
    expect(wsapiRequest).toHaveBeenCalledWith('approval', 'respond_batch', {
      batch_id: 'batch-t',
      approved: true,
      always: true,
      task_scope: true,
    })
    expect(w.find('.approval-card.batch').exists()).toBe(false)
    w.unmount()
  })

  it('#40: 批卡——任一项无会话键 → 「全部本任务内允许」隐藏，「全部总是允许」照常', async () => {
    const w = await mounted()
    fireApproval(
      makePayload('tb-3', { batch_id: 'batch-t2', pattern: 'cargo test *', session_key: SESSION_40 }),
    )
    fireApproval(makePayload('tb-4', { batch_id: 'batch-t2', pattern: 'cargo build *' }))
    await vi.advanceTimersByTimeAsync(0)

    const batch = w.find('.approval-card.batch')
    expect(batch.find('[data-test="approval-batch-allow-in-task"]').exists()).toBe(false)
    expect(batch.find('.approval-scope-hint').exists()).toBe(false)
    expect(w.findAll('button').find(b => b.text() === '全部总是允许')).toBeTruthy()
    w.unmount()
  })

  it('#40: 远程审批卡无「本任务内允许」（M5 下行批复不记忆规则，含任务内）', async () => {
    const w = await mounted()
    fireRemoteApproval(makeRemotePayload('77777777-aaaa-bbbb-cccc-dddddddddddd'))
    await vi.advanceTimersByTimeAsync(0)

    expect(w.find('[data-test="approval-allow-in-task"]').exists()).toBe(false)
    expect(
      w.findAll('button').filter(b => b.text().includes('本任务内允许')).length,
    ).toBe(0)
    w.unmount()
  })
})
