/**
 * e2e/history-picker-visual.spec.ts — 历史重发浮层活体自测。
 *
 * 真实链路：UI 发两轮消息（mock LLM 确定性回复）→ 资源窗「🕘 历史重发」打开
 * 浮层（sessions.messages 分页 + history_search FTS；浏览列表 role:'user'
 * 后端过滤，AI 行不出现）→ 浏览/填入/重发三景 + 截图人工看图。
 * UI 视觉自测纪律：改动必须截图自己看。
 */
import { expect, test } from './fixtures'
import path from 'node:path'
import { newAuthedPage, openSessionSidebar, sendChat, waitAssistantReply } from './helpers'

const SHOT_DIR = path.join('test-results', 'history-picker-visual', 'shots')

test('历史浮层：两轮往返 → 打开浮层 → 填入覆盖 → FTS 检索 → 直接重发', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

  // 独立新会话（避免前序 spec 遗留会话假绿，chat.spec 同款纪律）。
  await openSessionSidebar(page)
  await page.locator('.fn-new-chat').click()
  await expect(page.locator('.message.user')).toHaveCount(0, { timeout: 15_000 })

  // 两轮真实往返 → 会话落 4 行（user/assistant ×2），浮层只显示 2 条 user 行。
  await sendChat(page, '历史消息甲：请记住独角兽指标')
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 45_000)
  await sendChat(page, '历史消息乙：请确认喷气背包参数')
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 45_000)

  // 打开资源窗 → 点「🕘 历史重发」按钮（资源窗「会话工具」分节，主入口）。
  await page.locator('.toolbar-toggle[title="打开资源窗"]').click()
  const historyBtn = page.locator('.srp-tool-btn', { hasText: '🕘 历史重发' })
  await expect(historyBtn).toBeVisible({ timeout: 10_000 })
  await historyBtn.click()

  const panel = page.locator('.hp-panel')
  await expect(panel).toBeVisible({ timeout: 10_000 })
  // 新到旧 2 行（role:'user' 后端过滤——AI 行不出现）；行内含两轮用户原文。
  const bodies = panel.locator('.hp-row .hp-row-body')
  await expect(bodies).toHaveCount(2)
  await expect(bodies.nth(1)).toContainText('历史消息甲')
  await expect(bodies.nth(0)).toContainText('历史消息乙')
  await expect(panel.locator('.hp-meta')).toContainText('2 条')

  await page.screenshot({ path: path.join(SHOT_DIR, 'picker-browse.png'), fullPage: false })

  // 填入：点最早的用户行「填入」→ 浮层关 + 输入框被覆盖为该原文。
  const firstRow = panel.locator('.hp-row', { hasText: '历史消息甲' }).first()
  await firstRow.hover()
  await firstRow.locator('.hp-act', { hasText: '填入' }).click()
  await expect(panel).not.toBeVisible()
  await expect(page.locator('.chat-input-area textarea')).toHaveValue('历史消息甲：请记住独角兽指标')

  // 再开 → FTS 检索「喷气背包」→ 命中列表 → 查看上下文回浏览态。
  // （资源窗在填入后仍开着——toggle 按钮 title 已变「收起资源窗」，直接点历史键。）
  await page.locator('.srp-tool-btn', { hasText: '🕘 历史重发' }).click()
  await expect(panel).toBeVisible({ timeout: 10_000 })
  await panel.locator('.hp-search').fill('喷气背包')
  await panel.locator('.hp-search').press('Enter')
  const hitRow = panel.locator('.hp-search-list .hp-row', { hasText: '喷气背包' })
  await expect(hitRow).toHaveCount(1, { timeout: 10_000 })
  await page.screenshot({ path: path.join(SHOT_DIR, 'picker-search.png'), fullPage: false })
  await hitRow.locator('.hp-act', { hasText: '查看上下文' }).click()
  // 上下文窗口不带 role 过滤（raw 坐标）：命中行（乙 user）置顶，AI 回复
  // 在场只读（无动作按钮）。
  await expect(panel.locator('.hp-row .hp-row-body').first()).toContainText('喷气背包')
  const aiWinRow = panel.locator('.hp-row', { hasText: 'E2E_MOCK_TEXT_REPLY' }).first()
  await expect(aiWinRow).toBeVisible()
  await expect(aiWinRow.locator('.hp-act')).toHaveCount(0)

  // 直接重发：重开浮层点「历史消息甲」行「重发」→ 新 assistant 回复落地。
  await panel.locator('.hp-close').click()
  await page.locator('.srp-tool-btn', { hasText: '🕘 历史重发' }).click()
  await expect(panel).toBeVisible({ timeout: 10_000 })
  const repliesBefore = await page.locator('.message.assistant').count()
  const resendRow = panel.locator('.hp-row', { hasText: '历史消息甲' }).first()
  await resendRow.hover()
  await resendRow.locator('.hp-act', { hasText: '重发' }).click()
  await expect(panel).not.toBeVisible()
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 45_000)
  // 气泡数 +1（本会话新回复，非切换会话假绿）。
  await expect(page.locator('.message.assistant')).toHaveCount(repliesBefore + 1)
  // 发出的原文以用户气泡回显。
  await expect(page.locator('.message.user').last()).toContainText('历史消息甲')

  await page.screenshot({ path: path.join(SHOT_DIR, 'picker-resend.png'), fullPage: false })
  await page.context().close()
})
