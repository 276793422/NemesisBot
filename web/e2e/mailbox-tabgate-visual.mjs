// TAB 门控修复视觉自测（UI 视觉自测纪律）——对纯净环境（49020，loaded:false）截图。
// 断言：未装载态 = 空态卡在场 + 整组 TAB 与全部配置面板不在场（2026-12-16 用户裁决）；
// 勾选总闸开关热装载后 = TAB 出现 + 各面板可达；
// 景4 装载态关总闸 = 重启语义（native 插件不可热卸载），TAB 留存不闪空态卡。
// 用法：cd web && MAIL_E2E_BASE=http://127.0.0.1:49020 node e2e/mailbox-tabgate-visual.mjs
// 输出：test-results/mailbox-tabgate-visual/*.png（人工看图）
// ⚠ 跑完盘面 config.mail.json enabled:false + 插件保持装载——纯净环境复用须删
//   <home>/.nemesisbot/workspace/config/config.mail.json + 重启网关。
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49020'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-tabgate-visual')
fs.mkdirSync(OUT, { recursive: true })

const browser = await chromium.launch()
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
await ctx.addInitScript((t) => {
  localStorage.setItem('nemesisbot_auth_token', t)
}, TOKEN)
const page = await ctx.newPage()

await page.goto(`${BASE}/#/mailbox`)
await page.waitForSelector('.mailbox-page', { timeout: 15000 })
await page.waitForTimeout(1500)

// ---- 景 1：未装载态——空态卡在场，TAB/面板全不在场 ----
const emptyVisible = await page.locator('.mail-empty').isVisible()
const tabsGone = (await page.locator('.mail-tab').count()) === 0
const panelsGone = (await page.locator('.panel').count()) === 0
console.log(`景1 未装载: empty=${emptyVisible} tabsGone=${tabsGone} panelsGone=${panelsGone}`)
if (!emptyVisible || !tabsGone || !panelsGone) {
  console.error('FAIL: 未装载态门控不符')
  process.exitCode = 1
}
await page.screenshot({ path: path.join(OUT, '1-notloaded-empty.png'), fullPage: false })

// ---- 景 2：勾选总闸开关 → 热装载 → TAB 整组出现 ----
const sw = page.locator('.empty-switch-row input')
if (await sw.count()) {
  await sw.click()
  await page.waitForTimeout(2500)
  const emptyGone = (await page.locator('.mail-empty').count()) === 0
  const tabCount = await page.locator('.mail-tab').count()
  console.log(`景2 装载后: emptyGone=${emptyGone} tabCount=${tabCount}`)
  if (!emptyGone || tabCount !== 6) {
    console.error('FAIL: 装载后 TAB 未回归')
    process.exitCode = 1
  }
  await page.screenshot({ path: path.join(OUT, '2-loaded-tabs.png'), fullPage: false })

  // ---- 景 3：服务端 TAB 可达（装载后配置面恢复） ----
  await page.locator('.mail-tab', { hasText: '服务端' }).click()
  await page.waitForTimeout(800)
  const serverPanel = await page.locator('.server-panel').isVisible()
  console.log(`景3 服务端面板: visible=${serverPanel}`)
  if (!serverPanel) {
    console.error('FAIL: 装载后服务端面板不可达')
    process.exitCode = 1
  }
  await page.screenshot({ path: path.join(OUT, '3-loaded-server.png'), fullPage: false })

  // ---- 景 4：装载态关总闸 = 重启语义（native 插件不可热卸载）——TAB 留存 ----
  // 后端 config_set 关闸分支：loaded:true + note「停用需重启网关生效」；
  // 前端 loadAll 后 status.loaded 仍 true → 整组 TAB 必须留存（不闪空态卡）。
  const mainSwitch = page.locator('.server-panel .chk-row input').first()
  if (await mainSwitch.isChecked()) {
    await mainSwitch.click()
    await page.waitForTimeout(300)
    await page.locator('.server-panel .panel-actions .btn.primary').click()
    // :has-text 精确等待目标 note——裸 .toast first() 会抓到景2 残留的旧 toast
    await page.waitForSelector('.toast:has-text("重启网关")', { timeout: 5000 })
    const toastText = await page.locator('.toast', { hasText: '重启网关' }).first().innerText()
    await page.waitForTimeout(1200) // 等 saveConfig → loadAll 全链完成
    const tabAfterOff = await page.locator('.mail-tab').count()
    const emptyAfterOff = await page.locator('.mail-empty').count()
    const noteOk = toastText.includes('重启网关')
    console.log(`景4 装载态关闸: note重启语义=${noteOk} tabCount=${tabAfterOff} emptyGone=${emptyAfterOff === 0}`)
    if (!noteOk || tabAfterOff !== 6 || emptyAfterOff !== 0) {
      console.error('FAIL: 装载态关闸应保持装载（重启语义），TAB 留存')
      process.exitCode = 1
    }
    await page.screenshot({ path: path.join(OUT, '4-loaded-switch-off.png'), fullPage: false })
  } else {
    console.log('（总闸未勾选——跳过景4）')
  }
} else {
  console.log('（无总闸开关——可能已装载，跳过景2/3/4）')
}

await browser.close()
console.log('DONE', OUT)
