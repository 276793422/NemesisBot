import { mount } from '@vue/test-utils'
import { describe, it, expect, vi } from 'vitest'

vi.mock('../registry', () => ({
  parsePayload: (payload: string | null | undefined) => {
    try {
      return JSON.parse(payload || '{}') || {}
    } catch {
      return {}
    }
  },
}))

import PlanConfirmWorkbench from '../PlanConfirmWorkbench.vue'

function mountPlanConfirm(payload: Record<string, unknown>, pending = true) {
  return mount(PlanConfirmWorkbench, {
    props: {
      data: { touchpoint: { payload: JSON.stringify(payload) } },
      pending,
      canMute: true,
    },
  })
}

describe('PlanConfirmWorkbench（requirement-dev 方案确认强人工闸）', () => {
  it('展示强人工闸提示、方案结构、打包脚本，且不渲染静音按钮', () => {
    const w = mountPlanConfirm({
      project_id: 7,
      project_name: 'CLI 计算器',
      round: 1,
      reject_count: 0,
      summary: '两模块 Rust CLI',
      goals: ['支持加减乘除'],
      architecture: 'parser + eval',
      modules: ['parser 模块', 'eval 模块'],
      acceptance_criteria: ['cargo test 全绿', '2+3=5'],
      package_script: 'cargo build --release',
      risks: ['除零处理'],
      plan_markdown: '# 技术方案设计\n\n两模块 Rust CLI',
    })

    expect(w.find('[data-test="plan-confirm-strong-gate"]').text()).toContain('强人工闸')
    expect(w.find('[data-test="plan-confirm-summary"]').text()).toContain('两模块 Rust CLI')
    expect(w.find('[data-test="plan-confirm-architecture"]').text()).toContain('parser + eval')
    expect(w.text()).toContain('cargo build --release')
    // 强人工闸绝不渲染「别再问我」静音按钮。
    expect(w.text()).not.toContain('别再问我')
  })

  it('确认动作把编辑后的验收标准与方案正文一并 emit', async () => {
    const w = mountPlanConfirm({
      round: 1,
      reject_count: 0,
      acceptance_criteria: ['原标准'],
      plan_markdown: '# 原方案',
    })

    await w.find('[data-test="plan-confirm-ac-input"]').setValue('- 修改后的标准1\n- 修改后的标准2')
    await w.find('[data-test="plan-confirm-toggle-md"]').trigger('click')
    await w.find('[data-test="plan-confirm-md-input"]').setValue('# 人工修订方案')
    await w.find('[data-test="plan-confirm-approve"]').trigger('click')

    const emitted = w.emitted('respond')
    expect(emitted).toBeTruthy()
    expect(emitted![0][0]).toMatchObject({
      action: 'confirm',
      payload: {
        acceptance_criteria: '- 修改后的标准1\n- 修改后的标准2',
        plan_markdown: '# 人工修订方案',
      },
    })
  })

  it('BUG-20261226-020：编辑后切回预览再确认，修订正文不静默丢失（预览所见即所冻结）', async () => {
    const w = mountPlanConfirm({
      round: 1,
      reject_count: 0,
      acceptance_criteria: ['原标准'],
      plan_markdown: '# 原方案',
    })

    await w.find('[data-test="plan-confirm-ac-input"]').setValue('- 修改后的标准')
    // 进入编辑态修订正文 → 切回预览态（预览显示修订后文本）→ 确认。
    await w.find('[data-test="plan-confirm-toggle-md"]').trigger('click')
    await w.find('[data-test="plan-confirm-md-input"]').setValue('# 人工修订方案')
    await w.find('[data-test="plan-confirm-toggle-md"]').trigger('click')
    expect(w.find('.wb-md-preview').text()).toContain('# 人工修订方案')
    await w.find('[data-test="plan-confirm-approve"]').trigger('click')

    const emitted = w.emitted('respond')
    expect(emitted).toBeTruthy()
    expect(emitted![0][0]).toMatchObject({
      action: 'confirm',
      payload: {
        acceptance_criteria: '- 修改后的标准',
        plan_markdown: '# 人工修订方案',
      },
    })
  })

  it('按意见返工（reject）：空意见拒绝提交，带意见 emit reject', async () => {
    const w = mountPlanConfirm({
      round: 2,
      reject_count: 1,
      acceptance_criteria: ['AC1'],
    })

    await w.find('[data-test="plan-confirm-reject"]').trigger('click')
    // 空原因不允许提交（按意见返工必填）。
    await w.find('[data-test="plan-confirm-reject-submit"]').trigger('click')
    expect(w.emitted('respond')).toBeFalsy()

    await w.find('[data-test="plan-confirm-reject-reason"]').setValue('补充错误码规范')
    await w.find('[data-test="plan-confirm-reject-submit"]').trigger('click')
    expect(w.emitted('respond')![0][0]).toMatchObject({
      action: 'reject',
      payload: { reason: '补充错误码规范' },
    })
  })

  it('推倒重来（reject_scratch）：切换模式后空原因也放行，emit reject_scratch', async () => {
    const w = mountPlanConfirm({
      round: 1,
      reject_count: 0,
      acceptance_criteria: ['AC1'],
    })

    await w.find('[data-test="plan-confirm-reject"]').trigger('click')
    // 默认模式 = 按意见返工（reason 必填）。
    await w.find('[data-test="plan-confirm-reject-submit"]').trigger('click')
    expect(w.emitted('respond')).toBeFalsy()

    // 切到推倒重来：reason 可选，空也能提交。
    await w.find('[data-test="plan-confirm-mode-scratch"]').setValue(true)
    await w.find('[data-test="plan-confirm-reject-submit"]').trigger('click')
    const emitted = w.emitted('respond')!
    expect(emitted[emitted.length - 1][0]).toMatchObject({
      action: 'reject_scratch',
      payload: { reason: '' },
    })
  })

  it('打回不限次：高驳回计数不禁用按钮；确认与放弃恒可用', async () => {
    const many = mountPlanConfirm({
      round: 5,
      reject_count: 4,
      acceptance_criteria: ['AC1'],
    })
    const btn = many.find('[data-test="plan-confirm-reject"]').element as HTMLButtonElement
    expect(btn.disabled).toBe(false)
    await many.find('[data-test="plan-confirm-cancel"]').trigger('click')
    expect(many.emitted('respond')![0][0]).toMatchObject({ action: 'cancel' })
  })

  it('机器初评注记：三态随卡渲染并按结论分档；无注记诚实不渲染', () => {
    const pass = mountPlanConfirm({
      preliminary_review: '✅ 机器初评通过（仅预筛，人工确认仍是最终裁决）\n\n初评意见：\n- 覆盖全部需求',
    })
    const passCard = pass.find('[data-test="plan-confirm-preliminary"]')
    expect(passCard.exists()).toBe(true)
    expect(passCard.text()).toContain('机器初评通过')
    expect(passCard.text()).toContain('覆盖全部需求')
    expect(passCard.classes()).toContain('wb-prel-pass')

    const fail = mountPlanConfirm({
      preliminary_review: '❌ 机器初评未通过（自动重做预算已用尽，转人工裁决）\n\n差距：缺除法',
    })
    expect(fail.find('[data-test="plan-confirm-preliminary"]').classes()).toContain('wb-prel-fail')
    expect(fail.find('[data-test="plan-confirm-preliminary"]').text()).toContain('缺除法')

    const unsure = mountPlanConfirm({
      preliminary_review: '⚠️ 机器初评无法客观判定（UNSURE），请人工重点核对',
    })
    expect(unsure.find('[data-test="plan-confirm-preliminary"]').classes()).toContain('wb-prel-unsure')

    // 载荷无 preliminary_review（初评未执行/降级）= 卡不渲染，不造假象。
    const none = mountPlanConfirm({ summary: '仅摘要' })
    expect(none.find('[data-test="plan-confirm-preliminary"]').exists()).toBe(false)
  })
})
