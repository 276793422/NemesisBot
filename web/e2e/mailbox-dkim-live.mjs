// DKIM 一键密钥生成活体验证——对运行中 gateway A（49002）真点按钮。
// 前提：网关 A 已用新 DLL 重启（mail_dkim_keygen v2 契约）。
// 用法：cd web && node e2e/mailbox-dkim-live.mjs
// 断言：回显渲染（txt_host/分段）+ 私钥真落盘（PKCS#8 PEM）+ 覆盖护栏拒绝。
import { chromium } from 'playwright-core'
import path from 'node:path'
import fs from 'node:fs'

const BASE = process.env.MAIL_E2E_BASE || 'http://127.0.0.1:49002'
const TOKEN = process.env.MAIL_E2E_TOKEN || '276793422'
const OUT = path.join('test-results', 'mailbox-dkim-live')
fs.mkdirSync(OUT, { recursive: true })
const KEY_PATH = 'C:/AI/NB-rt/dkim-live-test/dkim.priv.pem'
if (fs.existsSync(KEY_PATH)) fs.rmSync(KEY_PATH)

const browser = await chromium.launch()
const ctx = await browser.newContext({ viewport: { width: 1440, height: 900 } })
await ctx.addInitScript((t) => {
  localStorage.setItem('nemesisbot_auth_token', t)
}, TOKEN)
const page = await ctx.newPage()

await page.goto(`${BASE}/#/mailbox`)
await page.waitForSelector('.mailbox-page', { timeout: 15000 })
await page.locator('.mail-tab', { hasText: '公网发信' }).click()
await page.waitForSelector('.public-panel', { timeout: 5000 })
await page.waitForTimeout(800)

// 表单三格现填（placeholder 定位）
await page.locator('.public-panel input[placeholder="your.domain"]').fill('corp.example')
await page.locator('.public-panel input[placeholder="nb"]').fill('nblive')
await page.locator('.public-panel input[placeholder="keys/dkim.priv.pem"]').fill(KEY_PATH)

// 按钮初始态截图（滚动到指南第 3 步）
const btn = page.locator('.public-panel button', { hasText: '一键生成密钥对' })
await btn.scrollIntoViewIfNeeded()
await page.waitForTimeout(300)
await page.screenshot({ path: path.join(OUT, '1-keygen-row.png') })
console.log('shot 1-keygen-row（按钮初始态）')

// 真点 → dkim_keygen 全链路（WSAPI → 插件 → 协议 crate）
await btn.click()
await page.waitForSelector('.dkim-result', { timeout: 30000 })
await page.waitForTimeout(400)
await page.screenshot({ path: path.join(OUT, '2-keygen-result.png') })
console.log('shot 2-keygen-result（生成回显态）')

const resText = await page.locator('.dkim-result').textContent()
if (!resText.includes('nblive._domainkey.corp.example')) {
  throw new Error(`TXT 主机名未回显: ${resText.slice(0, 200)}`)
}
if (!resText.includes('2048')) throw new Error(`模长未回显: ${resText.slice(0, 200)}`)
if (!resText.includes('255')) throw new Error(`分段说明未回显: ${resText.slice(0, 200)}`)
const segCount = await page.locator('.dkim-result .seg-row').count()
if (segCount !== 2) throw new Error(`TXT 分段数=${segCount}，期望 2（2048 位超 255 走多段）`)
console.log('回显 OK：txt_host= nblive._domainkey.corp.example / 2048 位 / 2 段')

// 落盘断言：PKCS#8 PEM 真文件
if (!fs.existsSync(KEY_PATH)) throw new Error(`私钥未落盘: ${KEY_PATH}`)
const pem = fs.readFileSync(KEY_PATH, 'utf8')
if (!pem.startsWith('-----BEGIN PRIVATE KEY-----')) throw new Error('落盘内容非 PKCS#8 PEM')
console.log(`落盘 OK：${KEY_PATH}（${pem.length} 字节，PKCS#8）`)

// 覆盖护栏：再点一次应拒绝（toast 错误），旧文件不被触碰
const before = fs.readFileSync(KEY_PATH)
await btn.click()
await page.waitForTimeout(1200)
await page.screenshot({ path: path.join(OUT, '3-keygen-overwrite-denied.png') })
console.log('shot 3-keygen-overwrite-denied（覆盖拒绝 toast）')
const after = fs.readFileSync(KEY_PATH)
if (!before.equals(after)) throw new Error('覆盖护栏失效：旧文件被改写')
console.log('覆盖护栏 OK：拒绝 + 旧文件字节不变')

// 一键启用并保存：回显卡内按钮直发 config_set（dkim.enabled=true + 表单现值）
const enableBtn = page.locator('.dkim-result button', { hasText: '启用 DKIM 签名并保存' })
if ((await enableBtn.count()) !== 1) throw new Error('「启用 DKIM 签名并保存」按钮未出现')
await enableBtn.scrollIntoViewIfNeeded()
await page.waitForTimeout(300)
await enableBtn.click()
await page.waitForSelector('.dkim-enabled-note', { timeout: 15000 })
await page.waitForTimeout(600)
await page.screenshot({ path: path.join(OUT, '4-keygen-enabled-saved.png') })
console.log('shot 4-keygen-enabled-saved（一键启用并生效态）')
const noteText = await page.locator('.dkim-enabled-note').textContent()
if (!noteText.includes('已启用并生效')) throw new Error(`启用态文案异常: ${noteText}`)
console.log('一键启用 OK：按钮退位为「已启用并生效」')

// 配置真落盘断言（A 实例 config.mail.json 的 client.dkim 段）
const mailCfg = JSON.parse(fs.readFileSync('C:/AI/NB-rt/mail-interop-a/.nemesisbot/workspace/config/config.mail.json', 'utf8'))
const d = mailCfg.client?.dkim ?? {}
if (d.enabled !== true) throw new Error(`config.mail.json client.dkim.enabled=${d.enabled}，期望 true`)
if (d.domain !== 'corp.example' || d.selector !== 'nblive' || d.key_path !== KEY_PATH) {
  throw new Error(`config.mail.json client.dkim 参数不符: ${JSON.stringify(d)}`)
}
console.log(`配置落盘 OK：client.dkim = enabled:true / ${d.domain} / ${d.selector} / ${d.key_path}`)

// 手工折叠在场
if (await page.locator('.public-panel .manual-way').count() !== 1) throw new Error('openssl 手工折叠块缺失')
console.log('手工折叠块 OK')

await browser.close()
console.log('DONE', OUT)
