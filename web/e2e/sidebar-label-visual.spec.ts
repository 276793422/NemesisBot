/**
 * 侧栏 Forge→自学习 标签更名视觉自测（2026-12-31）：navModel.ts label 单点
 * 改名后，Dashboard 侧栏「自进化」组按钮文案应为「自学习」且 id/路由不变
 * （点击仍落 /forge）。UI 视觉自测纪律截图留档。
 *
 * 截图：test-results/sidebar-label/shots/
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage } from './helpers'

const SHOT_DIR = path.join('test-results', 'sidebar-label', 'shots')

test('侧栏 Forge 按钮更名为自学习', async ({ browser }) => {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const page = await newAuthedPage(browser, { viewport: { width: 1440, height: 1080 } })

  // ── 1. 文案面：侧栏出现「自学习」条目，旧的「Forge」条目消失 ──
  const sidebar = page.locator('aside.sidebar')
  const selfLearn = sidebar.locator('.nav-item .nav-label', { hasText: '自学习' })
  await expect(selfLearn).toBeVisible({ timeout: 15_000 })
  await expect(sidebar.locator('.nav-item .nav-label', { hasText: /^Forge$/ })).toHaveCount(0)

  // ── 2. 行为面：id/路由不动——点击仍落 /forge（ForgeView 页头）──
  await selfLearn.click()
  await expect(page).toHaveURL(/\/forge/)
  await expect(page.locator('h2', { hasText: 'Forge' }).first()).toBeVisible({ timeout: 15_000 })

  // ── 3. 截图人工看图（UI 视觉自测纪律）──
  await page.screenshot({ path: path.join(SHOT_DIR, 'sidebar-selflearn.png'), fullPage: false })
  console.log('[e2e] 截图: ' + path.join(SHOT_DIR, 'sidebar-selflearn.png'))
})
