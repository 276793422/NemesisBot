// 邮箱 TAB 化改造视觉自测（UI 视觉自测纪律）——对运行中 gateway A（49002）截图。
// 用法：cd web && node e2e/mailbox-tabs-visual.mjs
// 输出：test-results/mailbox-tabs-visual/*.png（人工看图）
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49002'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-tabs-visual')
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

const tabs = ['收件箱', '收信地址', '服务端', '发信客户端']
const names = ['1-inbox', '2-addresses', '3-server', '4-client']
for (let i = 0; i < tabs.length; i++) {
  await page.locator('.mail-tab', { hasText: tabs[i] }).click()
  await page.waitForTimeout(800)
  await page.screenshot({ path: path.join(OUT, `${names[i]}.png`), fullPage: false })
  console.log(`shot ${names[i]}`)
}

// 域名联动警示景：收信地址 TAB 输入一个不在 local_domains 的地址
await page.locator('.mail-tab', { hasText: '收信地址' }).click()
await page.waitForTimeout(600)
const input = page.locator('.addr-panel .addr-input')
if (await input.count()) {
  await input.fill('someone@not-registered.example')
  await page.waitForTimeout(400)
  await page.screenshot({ path: path.join(OUT, '5-domain-warn.png') })
  console.log('shot 5-domain-warn')
}

// 未装载空态景（TAB1 + 空态卡）——直接截当前（gateway A 已装载，看 TAB1 即可）
await page.locator('.mail-tab', { hasText: '收件箱' }).click()
await page.waitForTimeout(600)
await page.screenshot({ path: path.join(OUT, '6-inbox-final.png') })
console.log('shot 6-inbox-final')

await browser.close()
console.log('DONE', OUT)
