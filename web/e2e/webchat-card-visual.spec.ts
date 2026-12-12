/**
 * 模型页【启动web通道】卡片视觉自测（M1.5 webchat 进程内通道批，2026-12-11，
 * UI 视觉自测纪律——截图人工看图 test-results/webchat-card-visual/shots/）。
 *
 * - 卡片渲染（webchat 引擎装配的构建里出现）；e2e home 全新安装 =
 *   M1 默认 config 预置 deepseek enabled=true 但 model_list 无条目 →
 *   动作面应显示【启用 DeepSeek】而非「设为默认/停用」（in_model_list 派生）。
 * - 零 console error。
 */
import { test } from './fixtures'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'webchat-card-visual', 'shots')

test('模型页 webchat 卡片：全新安装显示启用按钮', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') consoleErrs.push(m.text().slice(0, 300))
  })
  page.on('pageerror', (e) => consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400)))

  await gotoRoute(page, '/#/models')
  const card = page.locator('.wc-card')
  await card.waitFor({ state: 'visible', timeout: 15_000 })
  // 全新安装：动作面 = 启用按钮（不是设为默认/停用）。
  await card.locator('button', { hasText: '启用 DeepSeek' }).waitFor({ state: 'visible' })
  await page.screenshot({ path: path.join(SHOT_DIR, '1-models-webchat-card-fresh.png'), fullPage: true })
  if (consoleErrs.length > 0) {
    throw new Error('console errors: ' + consoleErrs.join(' | '))
  }
})
