/**
 * #38 链式访问控制视觉自测（UI 视觉自测纪律）。
 *
 * 截图 ABAC 页新增「链条策略」段（test-results/abac-chains/shots/）人工看图：
 *   1. 空表关闭态占位
 *   2. 加一条链条 + 填四维输入态
 * fixture gateway 全真 HTTP/WSAPI（isolated home）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'abac-chains', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

test('#38：ABAC 链条策略段截图', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })
  const consoleErrs: string[] = []
  page.on('console', (m) => {
    if (m.type() === 'error') {
      consoleErrs.push(m.text().slice(0, 300))
      console.log('[console-err] ' + m.text().slice(0, 300))
    }
  })
  page.on('pageerror', (e) => {
    consoleErrs.push('PAGE-ERR: ' + String(e).slice(0, 400))
    console.log('[page-err] ' + String(e).slice(0, 400))
  })

  await gotoRoute(page, '/#/security/layer/abac')
  const card = page.locator('[data-test="abac-chains-card"]')
  await card.waitFor({ state: 'visible' })
  // 空表关闭态（出厂隔离 home 无 chains）。
  await page.locator('[data-test="abac-chain-add"]').waitFor({ state: 'visible' })
  await card.scrollIntoViewIfNeeded()
  await page.waitForTimeout(600)
  await page.screenshot({ path: shotPath('1-chains-card-empty-off.png'), fullPage: false })

  // 加一条链条 → 填四维 → 输入态截图。
  await page.locator('[data-test="abac-chain-add"]').click()
  const row = card.locator('tbody tr').last()
  await row.locator('[data-test="abac-chain-tool"]').fill('web_fetch')
  await row.locator('[data-test="abac-chain-resource"]').fill('mcp:github')
  await row.locator('[data-test="abac-chain-user"]').fill('human')
  await row.locator('[data-test="abac-chain-source"]').fill('web')
  await page.waitForTimeout(300)
  await page.screenshot({ path: shotPath('2-chains-row-filled.png'), fullPage: false })

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
