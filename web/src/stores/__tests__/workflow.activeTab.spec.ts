import { describe, it, expect, vi, beforeEach } from 'vitest'
import { setActivePinia, createPinia } from 'pinia'

// BUG-20261215-007 回归锁：activeTab 写路径收敛——tabs rail 是 v-model 直写
// （WorkflowView:39 storeToRefs 解构），旧形态 setActiveTab 的草稿预览清理
// 守卫对主导航路径是死代码：预览中经 rail 切走再回 canvas = 幽灵预览残留
// （画布只读锁 draftMode 卡死，palette/交互全没——守卫注释描述的原始回归
// 类，只在程序化路径生效）。修复 = activeTab 改 writable computed，唯一写
// 入口统一跑守卫；'settings' 补进联合（rail 六键之一，旧 setActiveTab 类
// 型漏）。

const requestMock = vi.fn()
vi.mock('../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
  initWSAPI: vi.fn(),
}))

import { useWorkflowStore } from '../../stores/workflow'

beforeEach(() => {
  setActivePinia(createPinia())
  requestMock.mockReset()
})

describe('workflow store activeTab 写路径统一守卫（BUG-20261215-007）', () => {
  it('v-model 直写（rail 形态）切走画布必须清草稿预览——回 canvas 不再幽灵只读', () => {
    const store = useWorkflowStore()
    // 进入草稿预览（agentGen → canvas，既有程序化路径）。
    store.enterDraftPreview(
      {
        name: 'draft-1',
        content: { name: 'draft-1', version: '1.0.0', triggers: [], nodes: [], edges: [], variables: {} },
        mtime_ms: 0,
      } as any,
      null,
    )
    expect(store.activeTab).toBe('canvas')
    expect(store.draftPreview).not.toBeNull()

    // 模拟 tabs rail 的 v-model 直写（storeToRefs ref 赋值——主导航路径）。
    store.activeTab = 'history' as any
    expect(store.draftPreview, 'rail 直写切走必须清预览（旧形态守卫被绕过=幽灵残留）').toBeNull()
    expect(store.draftPreviewDiff).toBeNull()

    // 回 canvas = 正常编辑态（不再是只读预览）。
    store.activeTab = 'canvas' as any
    expect(store.draftPreview).toBeNull()
  })

  it('settings 键可经同一写入口设置（rail 六键之一）', () => {
    const store = useWorkflowStore()
    store.activeTab = 'settings' as any
    expect(store.activeTab).toBe('settings')
    store.setActiveTab('list')
    expect(store.activeTab).toBe('list')
  })

  it('setActiveTab 程序化路径守卫照常（既有调用方零回归）', () => {
    const store = useWorkflowStore()
    store.enterDraftPreview(
      {
        name: 'draft-2',
        content: { name: 'draft-2', version: '1.0.0', triggers: [], nodes: [], edges: [], variables: {} },
        mtime_ms: 0,
      } as any,
      null,
    )
    store.setActiveTab('yaml')
    expect(store.draftPreview).toBeNull()
    expect(store.activeTab).toBe('yaml')
  })
})
