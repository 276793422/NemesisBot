/**
 * 「⏳ 待送达」徽标 + 断线排队 toast 视觉自测（2027-01-01 半开连接吞消息修复）。
 *
 * 用户场景还原：LLM 上游连不上（错误气泡）后切走再切回，发「在么」——消息
 * 被半开僵尸 WS 吞掉，前端却乐观回显+busy，重连后误亮「正在恢复过程视图」
 * 骨架。修复两臂（全真实路径，零 mock UI）：
 *
 *   修复 1（发送结果诚实化，本 spec 视觉主体）：context.setOffline 断网 →
 *   WS 关闭/重连失败 → sendRaw 返 false（入队形态）→ 乐观行挂
 *   「⏳ 待送达」徽标 + toast「网络连接未就绪…」→ 恢复联网重连成功 →
 *   队列 flush 送达（回声盖章 seq）→ 徽标消失、回复正常到场。
 *
 *   修复 2（probe-first 骨架裁决）不在此复现（需后端 idle + 30s 保护窗
 *   超时，节奏与 vitest 契约测试覆盖一致：ChatPanel.pending-turn.spec）。
 *
 * 断线确定性：Chromium offline emulation 下既有 WS 快速关闭；本 spec 不赌
 * 时序——waitForEvent 等 `[NemesisAPI] WebSocket closed` console 日志（重连
 * 循环的断线检出点，最坏 heartbeat 两拍 ~60s）落地后再发送，保证 sendRaw
 * 走入队臂。
 *
 * 截图：test-results/pending-delivery/shots/
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, openSessionSidebar, sendChat, waitAssistantReply } from './helpers'

const SHOT_DIR = path.join('test-results', 'pending-delivery', 'shots')

test('断线发送入队：⏳ 待送达徽标 + 排队 toast；恢复后送达徽标消失', async ({ browser }) => {
  test.setTimeout(240_000)
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser, { viewport: { width: 1440, height: 1080 } })
  await expect(page.locator('.chat-input-area textarea')).toBeVisible({ timeout: 20_000 })

  // ── 种子：UI 建会话（断线前正常收发一轮，证明链路健康）──
  // disconnect-recovery.spec 同款纪律：会话必须经页面 UI 创建并选中；
  // 新页面 auto-select 可能落在前面 spec 留下的会话上，显式新建 + 等
  // active 行 data-session-id 变化（create() WS 往返 + reset 全落地）。
  await openSessionSidebar(page)
  const prevActive = await page
    .locator('.session-item.active')
    .getAttribute('data-session-id')
    .catch(() => null)
  await page.locator('.fn-new-chat').click()
  await expect(async () => {
    const row = page.locator('.session-item.active')
    await expect(row.first()).toBeVisible({ timeout: 2_000 })
    const id = await row.first().getAttribute('data-session-id', { timeout: 1_000 })
    expect(id, `active id 未变：${prevActive}`).not.toBe(prevActive)
  }).toPass({ timeout: 15_000 })

  await sendChat(page, `断线种子-${Date.now()}`)
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 45_000)

  // ── 断线：等断线检出落地（WebSocket closed 日志）再发送 ──
  // 不赌 emulation 拆连速度：最坏 heartbeat 半开臂两拍 ~60s，常态 ~1s。
  const closedLog = page.waitForEvent('console', {
    predicate: (msg) => msg.text().includes('[NemesisAPI] WebSocket closed'),
    timeout: 75_000,
  })
  await page.context().setOffline(true)
  await closedLog
  // 首轮重连尝试（1s 退避）在断网窗内失败——再留一拍让 ws 进入 null/
  // CONNECTING 态，保证 sendRaw 恒走入队臂。
  await page.waitForTimeout(2_000)

  // ── 断线发送：入队形态 → 乐观行 + ⏳ 待送达徽标 + 排队 toast ──
  const marker = `断线排队消息-${Date.now()}`
  await sendChat(page, marker)
  const bubble = page.locator('.message.user', { hasText: marker })
  const badge = bubble.locator('.pending-delivery-badge')
  await expect(badge).toBeVisible({ timeout: 10_000 })
  const badgeText = ((await badge.textContent()) ?? '').replace(/\s+/g, ' ').trim()
  console.log('[e2e] 徽标文本: ' + badgeText)
  const queuedToast = page.locator('.toast.warn', { hasText: '网络连接未就绪' })
  await expect(queuedToast).toBeVisible({ timeout: 10_000 })
  console.log('[e2e] toast 全文: ' + ((await queuedToast.textContent()) ?? '').replace(/\s+/g, ' ').trim())
  await page.screenshot({ path: path.join(SHOT_DIR, '1-queued-badge-toast.png') })
  await badge.screenshot({ path: path.join(SHOT_DIR, '1b-badge-closeup.png') })

  // ── 恢复：重连成功 → 队列 flush → 回声盖章 seq → 徽标消失 ──
  await page.context().setOffline(false)
  // 重连退避 1s→2s→4s…（断线窗内已烧掉前几拍），富余 60s。
  await expect(badge).toBeHidden({ timeout: 60_000 })
  // 送达效果面：assistant 回复正常到场（入队的消息真被处理了）。
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 60_000)
  // 消息本体保留（徽标消失 ≠ 行消失），且恰好一条（无重复渲染）。
  await expect(bubble).toHaveCount(1)
  await page.screenshot({ path: path.join(SHOT_DIR, '2-delivered-badge-gone.png') })

  await page.context().close()
})
