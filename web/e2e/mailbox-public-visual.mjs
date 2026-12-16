// 公网发信（TAB5）/ 公网收信（TAB6）视觉自测——对运行中 gateway A（49002）截图。
// 前提：crates/nemesis-web/static 新构建已拷贝到 target/debug/static/（exe 旁优先）。
// 用法：cd web && node e2e/mailbox-public-visual.mjs
// 输出：test-results/mailbox-public-visual/*.png（人工看图）
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49002'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-public-visual')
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

// TAB 栏全景（6 TAB 齐）
await page.screenshot({ path: path.join(OUT, '1-tabbar.png') })
console.log('shot 1-tabbar')

// TAB5 公网发信：整页滚动两屏（配置块 + 指南）
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForSelector('.public-panel', { timeout: 5000 })
await page.waitForTimeout(600)
await page.screenshot({ path: path.join(OUT, '2-public-top.png') })
console.log('shot 2-public-top')
// 发信方式 radio 两态：默认直投（无账号/密码框）→ 切三方（账号/密码出现）
const modeRadios = page.locator('.public-panel input[type=radio]')
await modeRadios.nth(1).check()
await page.waitForTimeout(300)
await page.screenshot({ path: path.join(OUT, '2b-sendmode-relay.png') })
console.log('shot 2b-sendmode-relay（三方态：账号/授权码字段出现）')
await modeRadios.nth(0).check()
await page.waitForTimeout(300)
await page.screenshot({ path: path.join(OUT, '2c-sendmode-direct.png') })
console.log('shot 2c-sendmode-direct（直投态：三方字段消失）')
await page.locator('.public-panel').evaluate((el) => el.closest('.mailbox-page').scrollTo(0, 900))
await page.waitForTimeout(400)
await page.screenshot({ path: path.join(OUT, '3-public-guide.png') })
console.log('shot 3-public-guide')
await page.locator('.public-panel').evaluate((el) => el.closest('.mailbox-page').scrollTo(0, 1800))
await page.waitForTimeout(400)
await page.screenshot({ path: path.join(OUT, '4-public-guide2.png') })
console.log('shot 4-public-guide2')

// TAB6 公网收信：两屏
await page.locator('.mail-tab', { hasText: '公网收信' }).click()
await page.waitForSelector('.pubreceive-panel', { timeout: 5000 })
await page.waitForTimeout(600)
await page.screenshot({ path: path.join(OUT, '5-pubreceive-top.png') })
console.log('shot 5-pubreceive-top')
await page.locator('.pubreceive-panel').evaluate((el) => el.closest('.mailbox-page').scrollTo(0, 900))
await page.waitForTimeout(400)
await page.screenshot({ path: path.join(OUT, '6-pubreceive-guide.png') })
console.log('shot 6-pubreceive-guide')

// 亮色主题抽查（TAB5 一张）——theme token 跟随验证
await page.emulateMedia({ colorScheme: 'light' })
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForTimeout(600)
await page.screenshot({ path: path.join(OUT, '7-public-light.png') })
console.log('shot 7-public-light')

await browser.close()
console.log('DONE', OUT)
