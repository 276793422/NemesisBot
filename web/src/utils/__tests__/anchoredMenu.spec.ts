// 「⋯」浮层菜单落点纯函数测试（2026-12-20 会话侧栏菜单改造）。
// 覆盖：下方够放贴下缘 / 底部行向上翻 / 两侧都紧时贴边收口 / 横向收口 /
// 菜单比视口还高 / 网格扫描不越视口。
import { describe, it, expect } from 'vitest'
import { placeAnchoredMenu, MENU_MARGIN } from '../anchoredMenu'

// 取证环境：1440×900 视口、侧栏 260px；行菜单 10 项 128×308。
const VP = { width: 1440, height: 900 }
const MENU = { width: 128, height: 308 }

describe('placeAnchoredMenu 落点', () => {
  it('下方放得下：贴锚点下缘向下展开，右缘对齐锚点右缘', () => {
    const anchor = { top: 250, bottom: 300, right: 254 }
    expect(placeAnchoredMenu(anchor, MENU, VP)).toEqual({ left: 254 - 128, top: 300 })
  })

  it('列表底部行：下方放不下 → 贴锚点上缘向上翻，不越视口底', () => {
    // 行下缘 830：下方只剩 900-8-830=62px（改造前这里被窗口底边裁掉 246px）
    const anchor = { top: 770, bottom: 830, right: 254 }
    const pos = placeAnchoredMenu(anchor, MENU, VP)
    expect(pos.top).toBe(770 - 308)
    expect(pos.top + MENU.height).toBeLessThanOrEqual(VP.height - MENU_MARGIN)
    expect(pos.top).toBeGreaterThanOrEqual(MENU_MARGIN)
    expect(pos.left).toBe(254 - 128)
  })

  it('两侧都放不下：留在相对宽裕的一侧，再贴边收口（下方略宽）', () => {
    const big = { width: 128, height: 600 }
    // 上 372 / 下 472 → 下方宽裕 → 仍向下，但顶到视口可容纳的位置
    const pos = placeAnchoredMenu({ top: 380, bottom: 420, right: 254 }, big, VP)
    expect(pos.top).toBe(VP.height - MENU_MARGIN - 600)
    expect(pos.top + 600).toBeLessThanOrEqual(VP.height - MENU_MARGIN)
  })

  it('两侧都放不下：留在相对宽裕的一侧，再贴边收口（上方略宽）', () => {
    const big = { width: 128, height: 600 }
    // 上 462 / 下 382 → 上方宽裕 → 向上翻出负坐标 → 收口到上边距
    const pos = placeAnchoredMenu({ top: 470, bottom: 510, right: 254 }, big, VP)
    expect(pos.top).toBe(MENU_MARGIN)
  })

  it('恰好卡在门槛上（下方可用空间 == 菜单高）不算放不下', () => {
    // 行下缘 584：下方 900-8-584=308 == 菜单高 → 向下
    expect(placeAnchoredMenu({ top: 524, bottom: 584, right: 254 }, MENU, VP).top).toBe(584)
    // 再低 1px → 放不下 → 向上翻
    expect(placeAnchoredMenu({ top: 525, bottom: 585, right: 254 }, MENU, VP).top).toBe(525 - 308)
  })

  it('横向：菜单比锚点右缘还宽 → 贴左边距（不出现负坐标）', () => {
    const pos = placeAnchoredMenu({ top: 100, bottom: 140, right: 100 }, MENU, VP)
    expect(pos.left).toBe(MENU_MARGIN)
  })

  it('菜单比视口还高（极矮窗口）：顶到上边距，余下交给菜单自身 max-height 滚动', () => {
    const tiny = { width: 1440, height: 300 }
    expect(placeAnchoredMenu({ top: 150, bottom: 200, right: 254 }, MENU, tiny)).toEqual({
      left: 254 - 128,
      top: MENU_MARGIN,
    })
  })

  it('网格扫描：锚点在视口内任意位置、菜单不大于可用区时，菜单矩形完整落在视口内', () => {
    for (let bottom = 0; bottom <= VP.height; bottom += 37) {
      for (let right = 0; right <= VP.width; right += 53) {
        for (const h of [60, 200, 308, 500, VP.height - 2 * MENU_MARGIN]) {
          const pos = placeAnchoredMenu({ top: bottom - 60, bottom, right }, { width: 128, height: h }, VP)
          expect(pos.top).toBeGreaterThanOrEqual(MENU_MARGIN)
          expect(pos.top + h).toBeLessThanOrEqual(VP.height - MENU_MARGIN)
          expect(pos.left).toBeGreaterThanOrEqual(MENU_MARGIN)
          // 右缘对齐锚点右缘；锚点太靠左（右缘 < 菜单宽 + 边距）时让位给左边距
          expect(pos.left + 128).toBeLessThanOrEqual(Math.max(right, MENU_MARGIN + 128))
        }
      }
    }
  })
})
