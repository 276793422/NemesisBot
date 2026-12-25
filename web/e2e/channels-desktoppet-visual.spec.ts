/**
 * 桌宠通道批视觉自测（2026-12-25，UI 视觉自测纪律）。
 *
 * 截图到 test-results/channels-desktoppet/shots/ 人工看图：
 *   1. 本地通道 TAB：桌宠卡片与 web/websocket 同组 + toggle 滑块在场
 *   2. toggle 切停 → toast 转述「重启网关后生效」+ config.json enabled 落盘
 *   3. 云端通道 TAB：桌宠不再出现（归组修正的证据面）
 * 状态自恢复：测试收尾把 desktoppet.enabled 切回初始值。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute } from './helpers'
import { CONFIG_PATH } from './env'

const SHOT_DIR = path.join('test-results', 'channels-desktoppet', 'shots')

function readDesktoppetEnabled(): boolean {
  const cfg = JSON.parse(fs.readFileSync(CONFIG_PATH, 'utf-8'))
  return cfg.channels?.desktoppet?.enabled === true
}

test('桌宠通道：本地归组 + toggle + 云端不在场', async ({ browser }) => {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
  const initialEnabled = readDesktoppetEnabled()
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  await gotoRoute(page, '/#/channels')
  // 本地通道卡片网格渲染（默认 TAB = local）
  const petCard = page.locator('.card', { hasText: '桌宠' }).first()
  await petCard.waitFor({ state: 'visible' })
  // 桌宠卡片带 toggle 滑块 + 初始徽标
  await expect(petCard.locator('.ch-toggle')).toBeVisible()
  await expect(petCard.locator('.badge')).toContainText(initialEnabled ? '已启用' : '未启用')
  // 同 TAB 里 web 卡片在场（同属本地组）
  await expect(page.locator('.card', { hasText: 'Web' }).first()).toBeVisible()
  await page.screenshot({ path: path.join(SHOT_DIR, '1-local-tab-desktoppet.png'), fullPage: true })

  // toggle 切停：toast 转述重启语义 + config.json enabled 落盘 false
  await petCard.locator('.ch-toggle').click()
  await page.locator('.toast').filter({ hasText: '已停用' }).waitFor({ timeout: 15_000 })
  await expect.poll(() => readDesktoppetEnabled()).toBe(false)
  // DOM 探针：label class 与徽标必须一致（on 类已摘）
  const labelCls = await petCard.locator('.ch-toggle').getAttribute('class')
  const badgeTxt = await petCard.locator('.badge').textContent()
  console.log('[probe] label class =', JSON.stringify(labelCls), '| badge =', JSON.stringify(badgeTxt?.trim()))
  await expect(petCard.locator('.ch-toggle.on')).toHaveCount(0)
  // animations:'disabled' 强制 transition 瞬时完成——排掉 Chromium 过渡绘制残留
  await page.screenshot({ path: path.join(SHOT_DIR, '2-toggle-off-toast.png'), fullPage: false, animations: 'disabled' })
  // 徽标翻未启用
  await expect(petCard.locator('.badge')).toContainText('未启用')

  // 云端通道 TAB：桌宠不在场（归组修正证据面）
  await page.locator('.ch-tab', { hasText: '云端通道' }).click()
  await expect(page.locator('.card', { hasText: 'Telegram' }).first()).toBeVisible()
  await expect(page.locator('.card', { hasText: '桌宠' })).toHaveCount(0)
  await page.screenshot({ path: path.join(SHOT_DIR, '3-cloud-tab-no-desktoppet.png'), fullPage: true })

  // 状态自恢复：切回初始值
  await page.locator('.ch-tab', { hasText: '本地通道' }).click()
  await petCard.locator('.ch-toggle').click()
  await page.locator('.toast').filter({ hasText: initialEnabled ? '已启用' : '已停用' }).waitFor({ timeout: 15_000 })
  await expect.poll(() => readDesktoppetEnabled()).toBe(initialEnabled)

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
