/**
 * off 档批三卡视觉自测（2026-12-02，UI 视觉自测纪律）。
 *
 * 截图页顶三卡（test-results/secov-level/shots/）人工看图：
 *   1. 安全总览页整页（档位卡 + 配置备份卡 + Agent 卡三卡 grid）
 *   2. 档位下拉展开态
 * 2026-12-03 后补：配置备份传输面（zip 上传 + 导出下载）——
 *   3. 备份卡含传输面控件（下载按钮 + 文件选择器）
 *   4. 导出→下载→上传→导入 真闭环（fixture gateway 全真 HTTP/WSAPI）
 */
import { test, expect } from './fixtures'
import path from 'node:path'
import fs from 'node:fs'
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

test('off档批：配置备份传输面真闭环（导出→下载→上传→导入）', async ({ browser }) => {
  fs.mkdirSync(SHOT_DIR, { recursive: true })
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
  await page.locator('[data-test="backup-card"]').waitFor({ state: 'visible' })
  // 传输面三件套在场：下载按钮（初始禁用）+ zip 文件选择器 + 路径备选输入
  const dlBtn = page.locator('[data-test="do-download"]')
  await dlBtn.waitFor({ state: 'visible' })
  await page.locator('[data-test="import-file"]').waitFor({ state: 'visible' })
  await page.locator('[data-test="import-path"]').waitFor({ state: 'visible' })
  // 备份卡特写（控件布局人工看图）
  await page.locator('[data-test="backup-card"]').screenshot({ path: shotPath('3-backup-card.png') })

  // 1) 导出：真 zip 落 fixture home 的 config_exports → last-export 路径显示
  await page.locator('[data-test="do-export"]').click()
  await page.locator('[data-test="last-export"]').waitFor({ state: 'visible', timeout: 20000 })
  // 导出完成后下载按钮解锁
  await expect(dlBtn).toBeEnabled({ timeout: 5000 })

  // 2) 下载到本机：blob → a[download] 触发 playwright download 事件，字节落盘
  const [download] = await Promise.all([
    page.waitForEvent('download', { timeout: 15000 }),
    dlBtn.click(),
  ])
  const dlPath = path.join('test-results', 'secov-level', 'downloaded-export.zip')
  await download.saveAs(dlPath)
  const dlBytes = fs.readFileSync(dlPath)
  expect(dlBytes.length).toBeGreaterThan(0)
  // zip magic（PK\x03\x04）——下载到的确是 zip 而非错误页
  expect(dlBytes[0]).toBe(0x50)
  expect(dlBytes[1]).toBe(0x4b)

  // 3) 上传刚下载的包走完整导入闭环（confirm accept；自覆盖 + 写前备份，
  //    fixture home 配置内容不变——导出什么导回什么）
  page.on('dialog', (d) => d.accept())
  await page.locator('[data-test="import-file"]').setInputFiles(dlPath)
  await page.locator('.toast').filter({ hasText: '导入完成' }).waitFor({ timeout: 20000 })
  await page.screenshot({ path: shotPath('4-import-roundtrip-toast.png'), fullPage: false })

  if (consoleErrs.length > 0) {
    throw new Error(`console errors: ${consoleErrs.slice(0, 5).join(' | ')}`)
  }
})
