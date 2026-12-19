// SessionSidebar「⋯」菜单测试抓手（2026-12-20 菜单 Teleport 到 body 后，菜单
// 不在 wrapper.element 子树内——从真 document 取）。写法对齐先例
// ChatPanel.msgmenu-fork.spec.ts：原生元素 + dispatchEvent，不经 VueWrapper。
import { flushPromises } from '@vue/test-utils'
import { expect } from 'vitest'

/** 当前挂载的侧栏菜单根。Teleport 把菜单追加到 body 末尾 → 取最后一个：
 * 同文件内未 unmount 的残留（或未关的旧菜单）排在前面，不影响。 */
export function openMenu(): HTMLElement | null {
  const all = document.body.querySelectorAll('.session-menu')
  return (all[all.length - 1] as HTMLElement | undefined) ?? null
}

/** 当前菜单的全部菜单项（原生元素，文档序）。 */
export function menuItems(): HTMLElement[] {
  return Array.from(openMenu()?.querySelectorAll<HTMLElement>('.session-menu-item') ?? [])
}

/** 全部菜单项文案（文档序）。 */
export function menuItemTexts(): string[] {
  return menuItems().map(el => (el.textContent || '').trim())
}

/** 按文案找菜单项（包含匹配——与旧 spec 的 text().includes 同口径）。 */
export function findMenuItem(text: string): HTMLElement | undefined {
  return menuItems().find(el => (el.textContent || '').includes(text))
}

/** 点菜单项并等一拍（动作内的 await 落定）。找不到 → 断言失败并指名。 */
export async function clickMenuItem(text: string): Promise<void> {
  const item = findMenuItem(text)
  expect(item, `menu item "${text}" must exist`).toBeTruthy()
  ;(item as HTMLElement).dispatchEvent(new MouseEvent('click', { bubbles: true }))
  await flushPromises()
}
