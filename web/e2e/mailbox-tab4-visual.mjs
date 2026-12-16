// 发信客户端（TAB4）直投/三方 radio 两态视觉自测——与 mailbox-public-visual.mjs 同配。
// 用法：cd web && node e2e/mailbox-tab4-visual.mjs
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49002'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-public-visual')
fs.mkdirSync(OUT, { recursive: true })

const browser = await chromium.launch()
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
await ctx.addInitScript((t) => localStorage.setItem('nemesisbot_auth_token', t), TOKEN)
const page = await ctx.newPage()
await page.goto(`${BASE}/#/mailbox`)
await page.waitForSelector('.mailbox-page', { timeout: 15000 })
await page.waitForTimeout(1200)
await page.locator('.mail-tab', { hasText: '发信客户端' }).click()
await page.waitForSelector('.client-panel', { timeout: 5000 })
await page.waitForTimeout(500)
await page.screenshot({ path: path.join(OUT, '8-tab4-direct.png') })
console.log('shot 8-tab4-direct（直投态：账号/密码/CA 隐藏）')
await page.locator('.client-panel input[type=radio]').nth(1).check()
await page.waitForTimeout(300)
await page.screenshot({ path: path.join(OUT, '9-tab4-relay.png') })
console.log('shot 9-tab4-relay（三方态：账号/授权码/CA 出现）')
await browser.close()
console.log('DONE', OUT)
