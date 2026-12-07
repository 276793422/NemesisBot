/**
 * mid-reply-visual.spec.ts — message 工具中途回复 GUI 自测（2026-12-07 接线批）。
 *
 * 截图人工看图（test-results/mid-reply-visual/shots/）：
 *   1. mid-reply-live：live 时间线绿色「💬 中途回复」段 + 头部 💬 徽标
 *      （工具行同场；jsonl system 注记行整行隐藏不露）；
 *   2. final-landed：非空终局落地——终局气泡独立文本，落地时间线折叠头
 *      💬 徽标，展开即见绿色段（中途回复与终局各归各载体）；
 *   3. empty-final-adopted：EMPTY 变体——工具结果回来后 mock 回空正文终答，
 *      空终局收作终局（最后一条中途回复直接成为正式终局气泡，不 nudge），
 *      落地时间线同样有 💬 徽标 + 绿色段（时间线=过程面，气泡=答案面）；
 *   4. history-reload：刷新后 work 键重放中途回复段（落盘语义）。
 *
 * 真链路：E2E_TOOL_MESSAGE（mock message 工具调用）→ 接线点三连（Work
 * 时间线段 + jsonl 注记行 + 实时帧）→ role=tool 轮按变体收尾。前提：
 * e2e home config tools.message.enabled=true（global-setup patchMainConfig）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import { newAuthedPage, openSessionSidebar, sendChat } from './helpers'

const SHOT_DIR = path.join('test-results', 'mid-reply-visual', 'shots')

test.describe('message 中途回复视觉', () => {
  test('live 绿色段 → 非空终局各归各载体 → 空终局收作终局 → 刷新保留', async ({ browser }) => {
    test.setTimeout(180_000)
    const page = await newAuthedPage(browser)
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
    await openSessionSidebar(page)
    await page.locator('.fn-new-chat').click()
    await page.waitForTimeout(1_500)

    // ── 场景 A：非空终局（普通变体）──
    await sendChat(page, 'E2E_TOOL_MESSAGE 长任务：请发阶段快报后继续收尾')
    // live 时间线绿色中途回复段（💬 中途回复标签 + 内容透传）。
    const liveSeg = page.locator('.wt-block.live .wt-body .wt-mid-reply')
    await expect(liveSeg).toBeVisible({ timeout: 30_000 })
    await expect(liveSeg).toContainText('💬 中途回复')
    await expect(liveSeg).toContainText('E2E_MID_REPLY_TEXT')
    // live 头部 💬 计数徽标。
    await expect(page.locator('.wt-block.live .wt-header .wt-mid-reply')).toContainText('💬')
    // jsonl system 注记行整行隐藏（v-show）——页面正文不应出现以注记行
    // 身份渲染的第二份文本（可见面只有时间线绿色段一份）。
    await page.screenshot({ path: path.join(SHOT_DIR, '1-mid-reply-live.png'), fullPage: true })

    // 非空终局落地（E2E_MESSAGE_MAIN_DONE）：live 块卸载、终局气泡独立。
    await expect(page.locator('.message.assistant .message-bubble').last()).toContainText(
      'E2E_MESSAGE_MAIN_DONE',
      { timeout: 30_000 },
    )
    await expect(page.locator('.wt-block.live')).toHaveCount(0)
    // 落地时间线折叠头 💬 徽标 → 展开见绿色段（回看面同一落点）。
    const landedHeader = page.locator('button.wt-header').last()
    await expect(landedHeader.locator('.wt-mid-reply')).toContainText('💬')
    await landedHeader.click()
    const landedSeg = page.locator('.wt-block:not(.live) .wt-body .wt-mid-reply')
    await expect(landedSeg).toBeVisible()
    await expect(landedSeg).toContainText('E2E_MID_REPLY_TEXT')
    await page.screenshot({ path: path.join(SHOT_DIR, '2-final-landed.png'), fullPage: true })

    // ── 场景 B：空终局收作终局（EMPTY 变体，新会话）──
    await page.locator('.fn-new-chat').click()
    await page.waitForTimeout(1_000)
    await sendChat(page, 'E2E_TOOL_MESSAGE_EMPTY 长任务：发完阶段快报就收工')
    // 空正文终答 → 最后一条中途回复直接成为正式终局气泡（收作终局拍板）。
    await expect(page.locator('.message.assistant .message-bubble').last()).toContainText(
      'E2E_MID_REPLY_TEXT',
      { timeout: 30_000 },
    )
    // 落地时间线仍带 💬 徽标 + 绿色段（时间线=过程面、气泡=答案面，各归
    // 各载体）。
    const headerB = page.locator('button.wt-header').last()
    await expect(headerB.locator('.wt-mid-reply')).toContainText('💬')
    await headerB.click()
    await expect(page.locator('.wt-block:not(.live) .wt-body .wt-mid-reply').last()).toContainText(
      'E2E_MID_REPLY_TEXT',
    )
    await page.screenshot({ path: path.join(SHOT_DIR, '3-empty-final-adopted.png'), fullPage: true })

    // ── 刷新恢复：work 键重放（落盘语义）──
    await page.reload()
    await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })
    const headerR = page.locator('button.wt-header').last()
    await expect(headerR.locator('.wt-mid-reply')).toContainText('💬')
    await headerR.click()
    await expect(page.locator('.wt-block:not(.live) .wt-body .wt-mid-reply').last()).toContainText(
      'E2E_MID_REPLY_TEXT',
    )
    await page.screenshot({ path: path.join(SHOT_DIR, '4-history-reload.png'), fullPage: true })
  })
})
