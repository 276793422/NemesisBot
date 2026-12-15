/**
 * 【启动web通道】卡片摘除回归锁（2026-12-15）。
 *
 * 用户拍板：web 通道卡片必须跟随插件化要求——插件在/使用中/可初始化才可弹。
 * 插件批已归档（PluginBack/webchat-2026-12-12），主仓无插件 = 卡片恒隐。
 * M1.5 批遗留的进程内形态卡片（ModelsView 挂载 WebChatCard）已摘除：
 * ModelsView 不再挂载、组件与组件 spec 已删。本锁钉死「模型页不得再出现
 * 该卡片」。未来插件化恢复批回装卡片时（插件四态门控），同步更新本锁。
 */
import { expect } from '@playwright/test'
import path from 'node:path'
import { test } from './fixtures'
import { newAuthedPage, gotoRoute } from './helpers'

const SHOT_DIR = path.join('test-results', 'models-webchat-card-absent', 'shots')

test('模型页不再出现【启动web通道】卡片', async ({ browser }) => {
  const page = await newAuthedPage(browser)
  await page.setViewportSize({ width: 1440, height: 900 })
  await gotoRoute(page, '/#/models')
  // 页面正常渲染（添加模型按钮在场）
  await page.locator('button', { hasText: '+ 添加模型' }).waitFor({ state: 'visible' })
  // 回归锁：正文任何位置不得出现该卡片
  await expect(page.locator('body')).not.toContainText('启动web通道')
  await page.screenshot({
    path: path.join(SHOT_DIR, 'models-no-webchat-card.png'),
    fullPage: true,
  })
})
