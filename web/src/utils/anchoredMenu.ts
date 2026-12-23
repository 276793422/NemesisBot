/**
 * 锚定菜单落点（纯函数，视口坐标）——挂在 body 上的固定定位菜单用（首个
 * 消费方：会话侧栏「⋯」菜单，2026-12-20）。
 *
 * 规则：
 *  · 横向：菜单右缘对齐锚点右缘，贴视口边距收口；
 *  · 纵向：默认贴锚点下缘向下展开；下方放不下时哪边空间大选哪边（上方更
 *    宽裕 → 贴锚点上缘向上翻），最后贴视口边距收口——菜单不高于「视口 −
 *    两侧边距」时必完整落在视口内；比视口还高（极矮窗口）时顶到上边距，
 *    余下的交给菜单自身的 max-height 内部滚动。
 *
 * 背景：旧菜单是滚动容器内行的子元素、固定向下展开——列表底部行的菜单被
 * 容器裁掉下半截点不到。浮层化后由本函数裁定落点。
 */

/** 锚点（触发钮所在行/组头）的视口矩形——只用到三条边。 */
export interface MenuAnchor {
  top: number
  bottom: number
  right: number
}

export interface MenuSize {
  width: number
  height: number
}

export interface ViewportSize {
  width: number
  height: number
}

/** 菜单距视口四边的最小留白。 */
export const MENU_MARGIN = 8

function clamp(v: number, lo: number, hi: number): number {
  return Math.max(lo, Math.min(v, hi))
}

export function placeAnchoredMenu(
  anchor: MenuAnchor,
  menu: MenuSize,
  viewport: ViewportSize,
): { left: number; top: number } {
  const left = clamp(anchor.right - menu.width, MENU_MARGIN, viewport.width - MENU_MARGIN - menu.width)

  const belowTop = anchor.bottom
  const spaceBelow = viewport.height - MENU_MARGIN - belowTop
  let top = belowTop
  if (menu.height > spaceBelow) {
    const spaceAbove = anchor.top - MENU_MARGIN
    if (spaceAbove > spaceBelow) top = anchor.top - menu.height
  }
  return { left, top: clamp(top, MENU_MARGIN, viewport.height - MENU_MARGIN - menu.height) }
}
