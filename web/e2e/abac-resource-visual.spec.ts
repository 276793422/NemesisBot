/**
 * #37 实例级权限视觉自测（UI 视觉自测纪律）。
 *
 * 截图 ABAC 规则表新「资源实例」列（test-results/abac-resource/shots/）人工看图：
 *   1. file write 分节规则表（既有规则的 resource 输入框在列）
 *   2. 新增一行 + 填实例约束的输入态
 * fixture gateway 全真 HTTP/WSAPI（isolated home）。
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'abac-resource', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

test('#37：ABAC 规则表资源实例列截图', async ({ browser }) => {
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
  // 默认落第一个 family/bucket 分节（file read 或 write），等规则表渲染。
  const table = page.locator('[data-test="abac-rules-table"]')
  await table.waitFor({ state: 'visible' })
  // resource 列头存在（表头三个输入列：pattern/action/comment/resource）。
  await page.locator('[data-test="abac-rule-resource"]').first().waitFor({ state: 'visible' })
  await page.screenshot({ path: shotPath('1-abac-table-with-resource-col.png'), fullPage: true })

  // 加一行 → 填 pattern + resource 实例约束 → 输入态截图。
  const before = await table.locator('tbody tr').count()
  await page.locator('[data-test="abac-rule-add"]').click()
  await expect(table.locator('tbody tr')).toHaveCount(before + 1)
  const newRow = table.locator('tbody tr').last()
  await newRow.locator('input').nth(0).fill('**')
  await newRow.locator('[data-test="abac-rule-resource"]').fill('mcp:github')
  await page.screenshot({ path: shotPath('2-abac-new-row-resource-filled.png'), fullPage: false })

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
