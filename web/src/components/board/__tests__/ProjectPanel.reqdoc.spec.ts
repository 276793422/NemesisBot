import { mount, flushPromises } from '@vue/test-utils'
import { describe, it, expect, vi, beforeEach } from 'vitest'

// BUG-A（2026-12-17 首单四缺陷）：需求文档本地文件选择器。
// - 选择 .md/.txt/.markdown → 按「## 需求文档：<文件名>」分节**追加**进
//   文本域（不覆盖已粘贴内容，可混合编辑）；
// - 提交前总量校验 ≤3.5MB（WS 4MB 消息上限留 envelope 余量），超限诚实
//   拒绝（不发 project.create）；后端另有 4MB 硬闸双保险（见 nemesis-web
//   handlers/board tests.rs）。

const handlers = new Map<string, ((data?: unknown) => void)[]>()

vi.mock('../../../composables/useSSE', () => ({
  on: vi.fn((type: string, handler: (data?: unknown) => void) => {
    const arr = handlers.get(type) || []
    arr.push(handler)
    handlers.set(type, arr)
  }),
  off: vi.fn(),
}))

const requestMock = vi.fn()
vi.mock('../../../composables/useWSAPI', () => ({
  useWSAPI: () => ({ request: (...args: any[]) => requestMock(...args) }),
}))

import ProjectPanel from '../ProjectPanel.vue'
import { useToast } from '../../../composables/useToast'

beforeEach(() => {
  handlers.clear()
  requestMock.mockReset()
  requestMock.mockImplementation((_m: string, cmd: string, _d: any) => {
    if (cmd === 'project.list') return Promise.resolve({ projects: [] })
    if (cmd === 'project.progress') return Promise.resolve({ projects: [] })
    if (cmd === 'issue.list') return Promise.resolve({ issues: [], total: 0 })
    return Promise.resolve({})
  })
})

async function mountPanel() {
  const w = mount(ProjectPanel)
  await flushPromises()
  return w
}

/** 打开创建模态并切「需求开发」类型（需求文档 field 仅该类型渲染）。 */
async function openReqdevCreateModal(w: any) {
  const newBtn = w.findAll('button').find((b: any) => b.text().includes('新建项目'))
  expect(newBtn, '「+ 新建项目」按钮必须存在').toBeTruthy()
  await newBtn!.trigger('click')
  await flushPromises()
  await w.find('select[data-test="project-type-select"]').setValue('requirement-dev')
  await flushPromises()
}

/** 已落入文本域的「## 需求文档：」分节数。 */
function sectionCount(w: any): number {
  return textareaValue(w).split('## 需求文档：').length - 1
}

async function chooseFiles(w: any, files: File[]) {
  const before = sectionCount(w)
  const input = w.find('input[data-test="requirement-doc-file"]')
  Object.defineProperty(input.element, 'files', { value: files, configurable: true })
  await input.trigger('change')
  // FileReader onload 是异步事件，且组件是**全部读完才一次性追加**
  // （onReqDocFilesChosen）——按条件等待（分节数相对增加 files.length），
  // 不定拍等待：固定 tick 在满负载机器上会早于读取完成就断言
  // （2026-12-18 并行编译下实录 flake：零分节落地即断言）。
  await vi.waitFor(() => expect(sectionCount(w)).toBe(before + files.length))
}

function textareaValue(w: any): string {
  return (w.find('textarea[data-test="requirement-doc-input"]').element as HTMLTextAreaElement).value
}

describe('ProjectPanel 需求文档文件选择（BUG-A）', () => {
  it('选择单文件 → 按「## 需求文档：<文件名>」分节填充文本域', async () => {
    const w = await mountPanel()
    await openReqdevCreateModal(w)
    const file = new File(['# PRD 首段\n\n核心诉求：能算数。'], 'PRD.md', { type: 'text/markdown' })
    await chooseFiles(w, [file])
    const val = textareaValue(w)
    expect(val).toContain('## 需求文档：PRD.md')
    expect(val).toContain('核心诉求：能算数。')
    w.unmount()
  })

  it('多文件按选择顺序分节；已有粘贴内容 → 追加不覆盖', async () => {
    const w = await mountPanel()
    await openReqdevCreateModal(w)
    // 先粘贴既有内容
    await w.find('textarea[data-test="requirement-doc-input"]').setValue('用户手写补充。')
    const f1 = new File(['约束清单内容'], 'constraints.md')
    const f2 = new File(['原型说明内容'], 'prototype.txt')
    await chooseFiles(w, [f1, f2])
    const val = textareaValue(w)
    expect(val).toContain('用户手写补充。')
    expect(val.indexOf('用户手写补充。')).toBeLessThan(val.indexOf('## 需求文档：constraints.md'))
    expect(val.indexOf('## 需求文档：constraints.md')).toBeLessThan(val.indexOf('## 需求文档：prototype.txt'))
    expect(val).toContain('约束清单内容')
    expect(val).toContain('原型说明内容')
    w.unmount()
  })

  it('重复选择同一文件可再次触发（change 后清空 files）', async () => {
    const w = await mountPanel()
    await openReqdevCreateModal(w)
    const file = new File(['内容一'], 'a.md')
    await chooseFiles(w, [file])
    await chooseFiles(w, [file])
    // 两次选择都生效（第二次 change 不被 input.value 残留吞掉）
    expect(textareaValue(w).split('## 需求文档：a.md').length - 1).toBe(2)
    w.unmount()
  })

  it('超 3.5MB 提交 → 诚实拒绝，不发 project.create', async () => {
    const w = await mountPanel()
    await openReqdevCreateModal(w)
    // 文本域塞入 >3.5MB 内容（提交链校验的是拼接总量，粘贴或文件选择同源）
    const big = 'a'.repeat(3.5 * 1024 * 1024 + 100)
    await w.find('input[placeholder="项目名（唯一）"]').setValue('超大文档项目')
    await w.find('textarea[data-test="requirement-doc-input"]').setValue(big)
    const createBtn = w.findAll('button').find((b: any) => b.text().trim() === '创建')
    expect(createBtn, '创建按钮必须存在').toBeTruthy()
    await createBtn!.trigger('click')
    await flushPromises()
    const cmds = requestMock.mock.calls.map((c: any[]) => c[1])
    expect(cmds).not.toContain('project.create')
    const { toasts } = useToast()
    expect(
      toasts.some((t) => t.type === 'error' && t.message.includes('3.5MB')),
      `应有超限 error toast，实际: ${toasts.map((t) => `${t.type}:${t.message}`).join(' | ')}`,
    ).toBe(true)
    w.unmount()
  })
})
