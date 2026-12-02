/**
 * off 档批三卡视觉自测（2026-12-02，UI 视觉自测纪律）。
 *
 * 截图页顶三卡（test-results/secov-level/shots/）人工看图：
 *   1. 安全总览页整页（档位卡 + 配置备份卡 + Agent 卡三卡 grid）
 *   2. 档位下拉展开态
 */
import { test } from './fixtures'
import path from 'node:path'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'secov-level', 'shots')

function shotPath(name: string): string {
  return path.join(SHOT_DIR, name)
}

test('off档批：安全总览页顶三卡截图', async ({ browser }) => {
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

  await gotoRoute(page, '/#/security-overview')
  // 等三卡渲染（档位下拉 + 导出按钮 + Agent 徽标）
  const levelCard = page.locator('[data-test="level-card"]')
  await levelCard.waitFor({ state: 'visible' })
  await page.locator('[data-test="level-select"]').waitFor({ state: 'visible' })
  await page.locator('[data-test="do-export"]').waitFor({ state: 'visible' })
  await page.locator('[data-test="agent-badge"]').waitFor({ state: 'visible' })
  await page.screenshot({ path: shotPath('1-overview-top-cards.png'), fullPage: true })

  // off 选中态（confirm 弹原生 dialog——accept 放行，隔离 home 真切生效；
  // 顺带验证 apply:true 真链路：管线关闭 chip + off 射程外声明行出现）
  page.on('dialog', (d) => d.accept())
  await page.locator('[data-test="level-select"]').selectOption('off')
  await page.locator('[data-test="level-effective"]').filter({ hasText: '管线关闭' }).waitFor({ timeout: 15000 })
  await page.locator('[data-test="level-off-scope"]').waitFor({ state: 'visible' })
  await page.screenshot({ path: shotPath('2-level-off-selected.png'), fullPage: false })

  // 切回 basic（恢复现场 + 验证回切臂）
  await page.locator('[data-test="level-select"]').selectOption('basic')
  await page.locator('[data-test="level-effective"]').filter({ hasText: '管线开启' }).waitFor({ timeout: 15000 })

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
