import type { RouteLocationNormalizedLoaded } from 'vue-router'
import type { NavItem } from '../../lib/types'

/** Is this nav item the current page (or a page under it)? */
export function isActive(item: NavItem, route: RouteLocationNormalizedLoaded): boolean {
  if (item.match?.includes(String(route.name))) return true
  if (item.to === '/') return route.path === '/'
  return route.path === item.to || route.path.startsWith(`${item.to}/`)
}
