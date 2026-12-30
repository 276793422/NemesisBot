/**
 * rewind 回执 toast 视觉自测（2026-12-30）：验证 Dashboard「撤销此问」回退后
 * 绿色 toast 的逐文件计数（「文件回滚：写 X / 删 Y」）真实存在——用户问句：
 * 「回滚的时候，是否真的回滚了，我如何能明确知道」。
 *
 * 链路（全真实路径，零 mock UI）：
 *   1. mock write_file 臂（E2E_TOOL_WRITE，verify-mock-llm.mjs）→ agent 经
 *      真实 gateway 链路调 write_file 写工作区文件（checkpoint 声明面 +
 *      JSON 快照全链路）；
 *   2. 悬停 user 消息 →「⋯」菜单 →「撤销此问」（ChatPanel rewindToTurnStart，
 *      mode=before 截断 + 文件回滚）；
 *   3. 断言 toast：已回退 + 文件回滚计数（写 0 / 删 1——本轮新建文件，
 *      回退到提问前 = 删除臂）；
 *   4. 效果面：文件已从盘上消失；
 *   5. 截图人工看图（UI 视觉自测纪律）。
 *
 * 截图：test-results/rewind-toast/shots/
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, openSessionSidebar, sendChat, waitAssistantReply } from './helpers'
import { WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'rewind-toast', 'shots')
const TARGET = 'e2e-rewind-target.txt'

test('撤销此问回退 toast 逐文件计数截图', async ({ browser }) => {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser, { viewport: { width: 1440, height: 1080 } })
  // 兜底：确认框（非末轮回退才弹）出现即接受——本场景回退最后一轮不应弹，
  // 弹了也照常走，避免 playwright 默认 dismiss 把回退静默取消。
  page.on('dialog', (d) => {
    console.log('[dialog] ' + d.type() + ': ' + d.message().slice(0, 200))
    void d.accept()
  })

  await openSessionSidebar(page)

  // ── 1. 让 agent 真写一个文件（mock write_file 臂 → gateway 真执行）──
  await sendChat(page, 'E2E_TOOL_WRITE 请创建文件并确认')
  await waitAssistantReply(page, 'E2E_MOCK_TEXT_REPLY', 45_000)
  const targetPath = path.join(WORKSPACE_DIR, TARGET)
  await expect
    .poll(() => fs.existsSync(targetPath), { timeout: 10_000 })
    .toBe(true)
  console.log('[e2e] 目标文件已落盘: ' + targetPath)

  // ── 2. 悬停 user 消息 →「⋯」→「撤销此问」──
  const userMsg = page.locator('.message.user').last()
  await userMsg.hover()
  const trigger = userMsg.locator('.msg-menu-trigger')
  await trigger.click()
  await page.locator('.msg-menu-item', { hasText: '撤销此问' }).click()

  // ── 3. toast：逐文件计数（写 0 / 删 1 = 新建文件回退到不存在态）──
  const toast = page.locator('.toast.success', { hasText: '已回退' })
  await expect(toast).toBeVisible({ timeout: 15_000 })
  const toastText = (await toast.textContent()) ?? ''
  console.log('[e2e] toast 全文: ' + toastText.replace(/\s+/g, ' ').trim())
  await expect(toast).toContainText(/文件回滚：写 \d+ \/ 删 \d+/)
  await expect(toast).toContainText('写 0 / 删 1')
  await page.screenshot({ path: path.join(SHOT_DIR, '1-rewind-toast.png') })
  await toast.screenshot({ path: path.join(SHOT_DIR, '1b-rewind-toast-closeup.png') })

  // ── 4. 效果面：回退到提问前 = 文件从盘上消失 ──
  await expect
    .poll(() => fs.existsSync(targetPath), { timeout: 10_000 })
    .toBe(false)
  console.log('[e2e] 效果面核验：目标文件已被回滚删除')

  // ── 5. 对话面：本轮消息已被截断（user 提问行不再可见）──
  await expect(page.locator('.message.user', { hasText: 'E2E_TOOL_WRITE' })).toHaveCount(0, {
    timeout: 15_000,
  })

  // ── 6. 常显注记条（2026-12-31 方案 A 批）：toast 消亡后时间线常驻
  // .rewind-note 绿条——「已回退：撤掉 2 条消息；文件回滚：写 0 / 删 1」
  // + 逐文件明细「· 删除 e2e-rewind-target.txt」。持久性证明 = 等 toast
  // 消失后再断言+截图（注记行是会话账内 system 行，刷新/重开一致）。
  const note = page.locator('.rewind-note').last()
  await expect(note).toBeVisible({ timeout: 10_000 })
  const noteText = ((await note.textContent()) ?? '').replace(/\s+/g, ' ').trim()
  console.log('[e2e] 注记条全文: ' + noteText)
  await expect(note).toContainText('已回退：撤掉 2 条消息')
  await expect(note).toContainText('文件回滚：写 0 / 删 1')
  await expect(note).toContainText('· 删除')
  await expect(note).toContainText(TARGET)
  // toast 消亡（默认几秒自动收）后注记条仍在 = 持久可见。
  await expect(toast).toBeHidden({ timeout: 20_000 })
  await expect(note).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '2-rewind-note-persistent.png') })
  await note.screenshot({ path: path.join(SHOT_DIR, '2b-rewind-note-closeup.png') })
})
