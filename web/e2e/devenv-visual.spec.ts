/**
 * 开发环境盘点（CodingView TAB 1）视觉自测（2026-12-13，UI 视觉自测纪律）。
 *
 * 截图八处 UI 人工看图（test-results/devenv-visual/shots/）：
 *   1. 种子态未扫描（尚未扫描徽标 + 用户备注/失效自定义红行/有效自定义绿行）
 *   2. 真实扫描后（本机真工具链就绪徽标 + 失效覆盖被扫描修复 ⚙ 留痕）
 *   3. 内置工具覆盖编辑弹窗（自动探测结果 + 预填备注/激活脚本）
 *   4. Agent 视图预览弹窗（rendered_preview 直显）
 *   5. 自定义工具添加弹窗（空表单）
 *   6. TAB 2（原六卡 + 重启按钮工具条）
 *   7. 深色主题 TAB 1
 *   8. 深色主题 Agent 预览弹窗
 *
 * 数据种子：直写盘上真相源 config/config.dev_env.json（handler 每请求重读盘）。
 * 注意 gateway 启动自检（verify_and_repair_on_startup）会在 home 首启时全量扫描
 * 落盘基线——spec 先等该文件出现再种子化，串行化避免并发写竞态。
 * spec 结束删除种子恢复现场（e2e home 本就一次性）。
 */
import { test, expect } from './fixtures'
import type { Page } from '@playwright/test'
import path from 'node:path'
import fs from 'node:fs'
import { newAuthedPage, gotoRoute } from './helpers'
import { WORKSPACE_DIR } from './env'

const SHOT_DIR = path.join('test-results', 'devenv-visual', 'shots')

/** 截图前转场稳定等待（「TAB 截图转场伪影」教训）：断言 visible 在 opacity:0
 *  即通过，模态淡入 / TAB 高亮 color/border transition 未完成时截图会拍到
 *  半透明 ghost 或旧 active 残留——每处 screenshot 前统一 settle。 */
async function settle(page: Page, ms = 450): Promise<void> {
  await page.waitForTimeout(ms)
}
const DEV_ENV_CONFIG = path.join(WORKSPACE_DIR, 'config', 'config.dev_env.json')
const SEED_DIR = path.join(WORKSPACE_DIR, 'dev-env-seed')
const SEED_FLASH_TOOL = path.join(SEED_DIR, 'flash-tool.exe')

/** 等启动自检的首次全量扫描落盘（gateway 启动后台任务），串行化后续种子写。 */
async function waitForStartupScanSettled(): Promise<void> {
  const deadline = Date.now() + 90_000
  while (Date.now() < deadline) {
    if (fs.existsSync(DEV_ENV_CONFIG)) return
    await new Promise((r) => setTimeout(r, 500))
  }
  // 超时不判败：KEEP_HOME 复用旧 home 时启动自检走锚点校验分支不重写文件。
  // 但文件必须存在才能种子化（否则 load 失败）——这里兜底创建一个空配置。
  fs.mkdirSync(path.dirname(DEV_ENV_CONFIG), { recursive: true })
  fs.writeFileSync(DEV_ENV_CONFIG, JSON.stringify({ version: 1, inject_enabled: true }))
}

/** 种子：rust 备注（视觉徽标）+ msvc 失效路径覆盖（红行 + 需激活脚本徽标）+
 *  自定义一红（盘上不存在的路径）一绿（真实存在的种子文件）。刻意不含
 *  last_scan——视图由盘上配置决定，「尚未扫描」态可确定性复现。 */
function writeSeed(): void {
  fs.mkdirSync(SEED_DIR, { recursive: true })
  fs.writeFileSync(SEED_FLASH_TOOL, 'seed payload\n')
  const cfg = {
    version: 1,
    inject_enabled: true,
    overrides: {
      rust: { note: '本机主工具链，优先用 stable 工具链编译', enabled: true },
      msvc: {
        path: 'C:\\__definitely_missing_msvc__\\bin\\cl.exe',
        init_script: 'C:\\Program Files\\Microsoft Visual Studio\\2022\\Community\\VC\\Auxiliary\\Build\\vcvars64.bat',
        enabled: true,
      },
    },
    custom: [
      {
        id: 'keil-mdk',
        name: 'Keil MDK',
        category: 'other',
        path: 'C:\\__definitely_missing_keil__\\UV4\\UV4.exe',
        version: 'V5.38',
        note: '命令行编译用 UV4 -b 工程名.uvprojx',
        enabled: true,
      },
      {
        id: 'flash-tool',
        name: '种子烧录器',
        category: 'debug_sys',
        path: SEED_FLASH_TOOL.replace(/\//g, '\\'),
        version: '1.0',
        enabled: true,
      },
    ],
  }
  fs.mkdirSync(path.dirname(DEV_ENV_CONFIG), { recursive: true })
  fs.writeFileSync(DEV_ENV_CONFIG, JSON.stringify(cfg, null, 2))
}

function cleanupSeed(): void {
  try {
    fs.rmSync(DEV_ENV_CONFIG, { force: true })
  } catch {
    /* ignore */
  }
  try {
    fs.rmSync(SEED_DIR, { recursive: true, force: true })
  } catch {
    /* ignore */
  }
}

test('dev env 视觉自测：种子未扫描/真实扫描/覆盖弹窗/Agent 预览/自定义弹窗/TAB2/深色', async ({ browser }) => {
  // 真实扫描（29+ 项并发探测）+ 启动扫描等待都在本条预算内，放宽单条超时。
  test.setTimeout(240_000)
  const page = await newAuthedPage(browser)
  // 高视口：AppLayout 主区是内层滚动容器，fullPage 撑不开（同 goals-visual 实测）。
  await page.setViewportSize({ width: 1440, height: 2200 })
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

  await waitForStartupScanSettled()
  writeSeed()

  // —— 1. 种子态未扫描 ——
  await gotoRoute(page, '/#/coding')
  await page.locator('[data-test="dev-env-item-rust"]').waitFor({ state: 'visible' })
  await expect(page.locator('[data-test="dev-env-ready-badge"]')).toContainText('可注入')
  await expect(page.getByText('尚未扫描——点「重新扫描」盘点本机工具链')).toBeVisible()
  // rust 行：用户备注徽标可见（备注正文在行内）
  await expect(page.locator('[data-test="dev-env-item-rust"]')).toContainText('备注：本机主工具链')
  // msvc 行：路径失效红行 + 需激活脚本徽标
  const msvcRow = page.locator('[data-test="dev-env-item-msvc"]')
  await expect(msvcRow).toHaveClass(/tool-row-invalid/)
  await expect(msvcRow).toContainText('路径失效')
  await expect(msvcRow).toContainText('需激活脚本')
  // 自定义一红一绿
  const keilRow = page.locator('[data-test="dev-env-item-keil-mdk"]')
  await expect(keilRow).toHaveClass(/tool-row-invalid/)
  await expect(page.locator('[data-test="dev-env-item-flash-tool"]')).toContainText('就绪')
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '1-devenv-seeded-unscanned.png'), fullPage: true })

  // —— 2. 真实扫描（本机真工具链；含 msvc 失效覆盖的定向修复）——
  await page.locator('[data-test="dev-env-scan"]').click()
  await page.getByText('上次扫描：').waitFor({ state: 'visible', timeout: 150_000 })
  // 扫描完成后 msvc 覆盖应被修复（探测命中 → 清失效路径 + ⚙ 留痕），
  // 或本机无 VS 时保留失效态——两种形态都合法，只断言扫描时间徽标与就绪数非零。
  const readyText = await page.locator('[data-test="dev-env-ready-badge"]').innerText()
  const readyCount = Number(readyText.split('/')[0])
  expect(readyCount).toBeGreaterThan(0)
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '2-devenv-scanned.png'), fullPage: true })

  // —— 3. 内置工具覆盖编辑弹窗（rust，扫描后应带自动探测结果）——
  await page.locator('[data-test="dev-env-edit-rust"]').click()
  await expect(page.getByText('编辑覆盖 — Rust (rustc / cargo)')).toBeVisible()
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '3-devenv-override-modal.png'), fullPage: false })
  await page.getByRole('button', { name: '取消', exact: true }).click()

  // —— 4. Agent 视图预览弹窗 ——
  await page.locator('[data-test="dev-env-preview"]').click()
  const pre = page.locator('[data-test="dev-env-preview-pre"]')
  await expect(pre).toContainText('Local Dev Environment')
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '4-devenv-agent-preview.png'), fullPage: false })
  await page.getByRole('button', { name: '关闭', exact: true }).click()

  // —— 5. 自定义工具添加弹窗（空表单）——
  await page.locator('[data-test="dev-env-add-custom"]').click()
  await expect(page.getByText('添加自定义工具', { exact: true })).toBeVisible()
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '5-devenv-custom-modal.png'), fullPage: false })
  await page.getByRole('button', { name: '取消', exact: true }).click()

  // —— 6. TAB 2（原六卡 + 重启按钮工具条）——
  await page.locator('[data-test="coding-tab-tools"]').click()
  await page.locator('[data-test="lsp-card"]').waitFor({ state: 'visible' })
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '6-devenv-tools-tab.png'), fullPage: true })

  // —— 7/8. 深色主题 TAB 1 + 预览弹窗 ——
  await page.evaluate(() => {
    localStorage.setItem('nemesisbot_theme', 'dark')
    document.documentElement.setAttribute('data-theme', 'dark')
  })
  await page.locator('[data-test="coding-tab-env"]').click()
  await page.locator('[data-test="dev-env-item-rust"]').waitFor({ state: 'visible' })
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '7-devenv-dark.png'), fullPage: true })
  await page.locator('[data-test="dev-env-preview"]').click()
  await expect(page.locator('[data-test="dev-env-preview-pre"]')).toBeVisible()
  await settle(page)
  await page.screenshot({ path: path.join(SHOT_DIR, '8-devenv-dark-preview.png'), fullPage: false })

  cleanupSeed()
  if (consoleErrs.length > 0) {
    console.log('CONSOLE ERRORS:\n' + consoleErrs.join('\n'))
  }
  expect(consoleErrs).toEqual([])
})
