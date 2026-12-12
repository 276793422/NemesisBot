/**
 * 会话列表实时状态显示（2026-12-10）视觉自测 + 事件链路验收（UI 视觉自测纪律）。
 *
 * 走真实 gateway + mock LLM 慢速臂（E2E_SLOW_TOOL：8s 应答延迟 + sleep 3s
 * 工具 + 直答，turn 全程 ~12s+，断言窗口充足）：
 *   1. 空闲基线：侧栏无 .busy-dot + sessions.status 快照 false
 *   2. 发慢 turn → 当前窗口 .busy-dot（呼吸绿点）+ sessions.status true
 *      + 跨窗口一致：同 context 第二页侧栏同会话行也出现 .busy-dot
 *      （计划验收 §六-1：A 窗口发任务 B 窗口可见）
 *   3. 刷新存续：当前窗口 reload → .busy-dot 仍在（快照重播种）
 *      （计划验收 §六-2：刷新页面进行中的会话仍 🟢）
 *   4. turn 收尾（E2E_MOCK_TEXT_REPLY）→ 两窗口 .busy-dot 消失 + 快照回 false
 *      （计划验收 §六-4 完成分支；estop/停止分支由 admission 单测覆盖）
 *
 * 链路 = admission 转移函数发 SessionBusyChanged → web pump SSE
 * `session_busy` → chat store serverBusyBySid → 侧栏徽标；快照走
 * `sessions.status`（基线重播种面）。项目会话（§六-3）由 resolve_session_loop
 * 路由单测覆盖（三 loop 共享同一 agent_event_tx），e2e 不重复架桥。
 */
import { test, expect } from './fixtures'
import fs from 'node:fs'
import path from 'node:path'
import type { Page } from '@playwright/test'
import {
  newAuthedPage,
  gotoRoute,
  wsapi,
  sendChat,
  waitAssistantReply,
  openSessionSidebar,
} from './helpers'

const SHOT_DIR = path.join('test-results', 'session-busy-visual', 'shots')

function shot(page: Page, name: string): Promise<string> {
  const file = path.join(SHOT_DIR, name)
  return page.screenshot({ path: file, fullPage: false, animations: 'disabled' }).then(() => file)
}

test('侧栏会话进行中徽标：慢 turn 期间出现、跨窗口一致、刷新存续、收尾消失', async ({
  browser,
}) => {
  test.setTimeout(240_000)
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser, { viewport: { width: 1440, height: 900 } })
  await gotoRoute(page, '/#/')
  await openSessionSidebar(page)
  // —— 景 0：播种会话（全新 e2e home 无会话，先发一条快答消息建会话）——
  await sendChat(page, '会话播种')
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 60_000)
  await expect(page.locator('.session-item').first()).toBeVisible({ timeout: 20_000 })

  const sid = await page.locator('.session-item.active').first().getAttribute('data-session-id')
  expect(sid, '当前会话行带 data-session-id').toBeTruthy()
  const row = page.locator(`.session-item[data-session-id="${sid}"]`)

  // —— 景 1：空闲基线（无徽标 + 快照 false）——
  // 先等徽标退场（busy=false 事件已落地=release 已发生），再查快照，消竞态。
  await expect(row.locator('.busy-dot')).toHaveCount(0, { timeout: 10_000 })
  const snap0 = await wsapi(page, 'sessions', 'status', { session_ids: [sid] })
  expect(snap0.ok, `sessions.status ok: ${snap0.error}`).toBe(true)
  expect((snap0.data as any).statuses[sid!]).toBe(false)
  await shot(page, '01-idle.png')

  // —— 景 2：慢 turn 进行中（徽标出现 + 快照 true + 跨窗口一致）——
  await sendChat(page, 'E2E_SLOW_TOOL 慢速跑一轮')
  await expect(row.locator('.busy-dot')).toBeVisible({ timeout: 20_000 })
  const snap1 = await wsapi(page, 'sessions', 'status', { session_ids: [sid] })
  expect((snap1.data as any).statuses[sid!]).toBe(true)
  await shot(page, '02-busy.png')

  // 跨窗口：同 context 第二页（B 窗口语义）侧栏同会话行也应 🟢——
  // SSE 全局广播 + 挂载时 sessions.status 快照重播种双保险，任一生效即可见。
  const page2 = await page.context().newPage()
  await page2.setViewportSize({ width: 1440, height: 900 })
  await gotoRoute(page2, '/#/')
  await openSessionSidebar(page2)
  const row2 = page2.locator(`.session-item[data-session-id="${sid}"]`)
  await expect(row2).toBeVisible({ timeout: 20_000 })
  await expect(row2.locator('.busy-dot')).toBeVisible({ timeout: 15_000 })
  await shot(page2, '02b-busy-second-window.png')

  // —— 景 3：刷新存续（reload → 快照重播种，徽标不丢）——
  await page.reload()
  await openSessionSidebar(page)
  const rowAfterReload = page.locator(`.session-item[data-session-id="${sid}"]`)
  await expect(rowAfterReload).toBeVisible({ timeout: 20_000 })
  await expect(rowAfterReload.locator('.busy-dot')).toBeVisible({ timeout: 15_000 })

  // —— 景 4：turn 收尾（两窗口徽标退场 + 快照回 false）——
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 90_000)
  await expect(rowAfterReload.locator('.busy-dot')).toHaveCount(0, { timeout: 10_000 })
  await expect(row2.locator('.busy-dot')).toHaveCount(0, { timeout: 10_000 })
  const snap2 = await wsapi(page, 'sessions', 'status', { session_ids: [sid] })
  expect((snap2.data as any).statuses[sid!]).toBe(false)
  await shot(page, '03-idle-after.png')
  await shot(page2, '03b-idle-after-second-window.png')
})
