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

import DeliveryAcceptWorkbench from '../DeliveryAcceptWorkbench.vue'

function mountDeliveryAccept(payload: Record<string, unknown>, pending = true) {
  return mount(DeliveryAcceptWorkbench, {
    props: {
      data: { touchpoint: { payload: JSON.stringify(payload) } },
      pending,
      canMute: true,
    },
  })
}

describe('DeliveryAcceptWorkbench（requirement-dev 人工完整验收强人工闸）', () => {
  it('展示强人工闸提示、自动验收结论与冻结验收标准，且不渲染静音按钮', () => {
    const w = mountDeliveryAccept({
      project_id: 7,
      project_name: 'CLI 计算器',
      auto_review_note: '自动验收 PASS：构建与测试全部通过',
      acceptance_criteria: 'cargo test 全绿\n2+3=5',
      plan_doc_path: 'docs/plan.md',
    })

    expect(w.find('[data-test="delivery-accept-strong-gate"]').text()).toContain('强人工闸')
    expect(w.find('[data-test="delivery-accept-note"]').text()).toContain('自动验收 PASS')
    expect(w.find('[data-test="delivery-accept-ac"]').text()).toContain('2+3=5')
    // 强人工闸绝不渲染「别再问我」静音按钮。
    expect(w.text()).not.toContain('别再问我')
  })

  it('验收通过 emit confirm', async () => {
    const w = mountDeliveryAccept({ project_id: 7, project_name: 'CLI 计算器' })

    await w.find('[data-test="delivery-accept-approve"]').trigger('click')
    const emitted = w.emitted('respond')
    expect(emitted).toBeTruthy()
    expect(emitted![0][0]).toMatchObject({ action: 'confirm' })
  })

  it('打回重新开发（rework_dev）：空意见拒绝提交，带意见 emit', async () => {
    const w = mountDeliveryAccept({ project_id: 7, project_name: 'CLI 计算器' })

    await w.find('[data-test="delivery-accept-rework"]').trigger('click')
    // 空原因不允许提交（打回必填）。
    await w.find('[data-test="delivery-accept-rework-submit"]').trigger('click')
    expect(w.emitted('respond')).toBeFalsy()

    await w.find('[data-test="delivery-accept-rework-reason"]').setValue('除零场景仍崩溃')
    await w.find('[data-test="delivery-accept-rework-submit"]').trigger('click')
    expect(w.emitted('respond')![0][0]).toMatchObject({
      action: 'rework_dev',
      payload: { reason: '除零场景仍崩溃' },
    })
  })

  it('打回重新处理（rework_process）：切换模式后 emit', async () => {
    const w = mountDeliveryAccept({ project_id: 7, project_name: 'CLI 计算器' })

    await w.find('[data-test="delivery-accept-rework"]').trigger('click')
    // 默认模式 = 重新开发。
    await w.find('[data-test="delivery-accept-mode-rework-process"]').setValue(true)
    await w.find('[data-test="delivery-accept-rework-reason"]').setValue('缺运行说明')
    await w.find('[data-test="delivery-accept-rework-submit"]').trigger('click')
    expect(w.emitted('respond')![0][0]).toMatchObject({
      action: 'rework_process',
      payload: { reason: '缺运行说明' },
    })
  })

  it('放弃项目 emit cancel；非 pending 不渲染操作条', async () => {
    const w = mountDeliveryAccept({ project_id: 7, project_name: 'CLI 计算器' })
    await w.find('[data-test="delivery-accept-cancel"]').trigger('click')
    expect(w.emitted('respond')![0][0]).toMatchObject({ action: 'cancel' })

    const done = mountDeliveryAccept({ project_id: 7 }, false)
    expect(done.find('[data-test="delivery-accept-actions"]').exists()).toBe(false)
  })
})
