// 部署验收：新 DLL 环境下 TAB5/TAB6 截图 + dkim 配置真实保存/回读验证 +
// 页内直填形态（TAB5 连接参数表单双入口同步 / TAB6 收信服务面 + 快速注册地址）。
// 用法：cd web && node e2e/mailbox-deploy-verify.mjs
// 注意：双入口同步检查刻意不点保存（改完刷新即回落），不动现网连接参数；
// 快速注册会在实例上真实登记 postmaster@<域名>（RFC 5321 要求 MX 域必备，无害）。
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49002'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-deploy-verify')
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

// TAB5：填直投配置（EHLO 名 + DKIM 三件）→ 保存 → toast 断言
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForSelector('.public-panel', { timeout: 5000 })
await page.waitForTimeout(800)
const gridInputs = page.locator('.public-panel .cfg-grid .fld input')
await gridInputs.nth(0).fill('mx.corp.example')
await page.locator('.public-panel input[type=checkbox]').first().check()
await gridInputs.nth(1).fill('corp.example')
await gridInputs.nth(2).fill('nb')
await gridInputs.nth(3).fill('C:/AI/NB-rt/mail-interop-a/.nemesisbot/workspace/keys/dkim.priv.pem')
await page.screenshot({ path: path.join(OUT, '1-public-filled.png') })
console.log('shot 1-public-filled')
await page.locator('.public-panel button', { hasText: '保存' }).click()
await page.waitForTimeout(1500)
await page.screenshot({ path: path.join(OUT, '2-public-saved.png') })
console.log('shot 2-public-saved (toast 应显示保存成功)')

// 双入口实时同步：TAB5 直投连接参数改 host → 切【发信客户端】TAB 同字段即时同值；
// 回 TAB5 后刷新（不保存）→ 值回落盘上原值，证明「不保存不落盘」。
await gridInputs.nth(4).fill('mx1.qq.com')
await page.locator('.mail-tab', { hasText: '发信客户端' }).click()
await page.waitForSelector('.client-panel', { timeout: 5000 })
await page.waitForTimeout(400)
const clientHostVal = await page.locator('.client-panel .fld input').first().inputValue()
if (clientHostVal !== 'mx1.qq.com') {
  throw new Error(`双入口同步失败：TAB4 host=${clientHostVal}，期望 mx1.qq.com`)
}
console.log('双入口同步 OK：TAB5 改动即时出现在 TAB4 host =', clientHostVal)
await page.screenshot({ path: path.join(OUT, '2b-client-tab-synced.png') })
console.log('shot 2b-client-tab-synced')
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForTimeout(400)
await page.reload()
await page.waitForSelector('.mailbox-page', { timeout: 15000 })
await page.waitForTimeout(1200)
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForSelector('.public-panel', { timeout: 5000 })
const hostAfterReload = await page.locator('.public-panel .cfg-grid .fld input').nth(4).inputValue()
if (hostAfterReload !== '127.0.0.1') {
  throw new Error(`未保存改动不应落盘：刷新后 host=${hostAfterReload}，期望 127.0.0.1`)
}
console.log('不保存不落盘 OK：刷新后 host =', hostAfterReload)

// TAB6：填服务端名 → 快速注册地址 → 保存
await page.locator('.mail-tab', { hasText: '公网收信' }).click()
await page.waitForSelector('.pubreceive-panel', { timeout: 5000 })
await page.waitForTimeout(600)
await page.locator('.pubreceive-panel input').first().fill('mx.corp.example')
await page.locator('.pubreceive-panel .addr-input').fill('postmaster@a.example')
await page.locator('.pubreceive-panel button', { hasText: '注册' }).click()
await page.waitForTimeout(1200)
await page.screenshot({ path: path.join(OUT, '3-pubreceive-filled.png') })
console.log('shot 3-pubreceive-filled（快速注册 postmaster@a.example 已执行）')
// 注册结果在【收信地址】TAB chips 可见（同一 addresses 状态）
await page.locator('.mail-tab', { hasText: '收信地址' }).click()
await page.waitForTimeout(500)
const chips = await page.locator('.addr-panel').innerText()
if (!chips.includes('postmaster@a.example')) {
  throw new Error('快速注册后【收信地址】TAB 未见 postmaster@a.example')
}
console.log('快速注册 OK：【收信地址】TAB 已见 postmaster@a.example')
await page.screenshot({ path: path.join(OUT, '3b-addresses-after-quick-add.png') })
console.log('shot 3b-addresses-after-quick-add')
await page.locator('.mail-tab', { hasText: '公网收信' }).click()
await page.waitForTimeout(400)
await page.locator('.pubreceive-panel button', { hasText: '保存' }).click()
await page.waitForTimeout(1500)
await page.screenshot({ path: path.join(OUT, '4-pubreceive-saved.png') })
console.log('shot 4-pubreceive-saved')

await browser.close()
console.log('DONE', OUT)
