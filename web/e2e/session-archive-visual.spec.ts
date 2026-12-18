/**
 * B38 会话归档灰组视觉自测（2026-12-18，UI 视觉自测纪律）。
 *
 * 后端 sessions.list 纯读盘投影 `archived`（lastTime 距今 > 14 天），
 * 前端对话区拆「归档」灰组（复用孤儿组样式，默认折叠置底可展开）。
 * 本 spec 直写 e2e workspace session_logs：一条活跃会话 + 一条 20 天前
 * lastTime 的归档会话（列表每次现扫磁盘，无需重启 gateway）。
 * 截图人工看图（test-results/session-archive-visual/shots/）。
 */
import { test } from './fixtures'
import fs from 'node:fs'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'
import { WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'session-archive-visual', 'shots')

function writeSession(id: string, ageDays: number, content: string): void {
  const dir = path.join(WORKSPACE_DIR, 'logs', 'session_logs')
  fs.mkdirSync(dir, { recursive: true })
  const ts = new Date(Date.now() - ageDays * 24 * 60 * 60 * 1000).toISOString()
  // chat_log 行形状：{role, content, timestamp}（scan_session_logs 消费
  // 首行 content + 末行 timestamp；RFC3339 带 offset 任何 ISO 形态均可解析）。
  const line = JSON.stringify({ role: 'user', content, timestamp: ts })
  fs.writeFileSync(path.join(dir, `agent_main_session_${id}.jsonl`), line + '\n')
}

test('归档灰组：默认折叠置底、展开可见、orphan 弱化样式', async ({ browser }) => {
  // 夹具直写（列表读盘真相）：活跃 + 归档（20 天前）。
  writeSession('archive_fresh', 0, 'fresh session for archive visual')
  writeSession('archive_old', 20, 'ancient session for archive visual')

  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })

  await gotoRoute(page, '/#/')
  const toggle = page.locator('.toolbar-toggle').first()
  await toggle.waitFor({ state: 'visible' })
  await toggle.click()
  const sidebar = page.locator('.session-sidebar')
  await sidebar.waitFor({ state: 'visible' })

  // 归档组头在（垫底）；默认折叠 = 归档行不渲染。
  const header = sidebar.locator('.group-header', { hasText: '归档' })
  await header.waitFor({ state: 'visible' })
  const caretText = (await header.locator('.caret').textContent())?.trim()
  if (caretText !== '▸') throw new Error(`归档组应默认折叠（▸），实际「${caretText}」`)
  const oldVisible = await sidebar.locator('.session-item[data-session-id="archive_old"]').count()
  if (oldVisible !== 0) throw new Error('折叠态归档行不应渲染')

  // 活跃会话在对话组可见（归档拆分没有误伤活跃行）。
  await sidebar.locator('.session-item[data-session-id="archive_fresh"]').waitFor({ state: 'visible' })
  await sidebar.screenshot({ path: path.join(SHOT_DIR, 'archive-collapsed.png') })

  // 展开：caret 点击 → 行出现，带 orphaned 弱化类。
  await header.locator('.caret').click()
  const oldRow = sidebar.locator('.session-item[data-session-id="archive_old"]')
  await oldRow.waitFor({ state: 'visible' })
  const rowClass = await oldRow.getAttribute('class')
  if (!rowClass?.includes('orphaned')) throw new Error(`归档行应有 orphaned 弱化类，实际「${rowClass}」`)
  await sidebar.screenshot({ path: path.join(SHOT_DIR, 'archive-expanded.png') })
  await page.screenshot({ path: path.join(SHOT_DIR, 'full-page.png') })
})
