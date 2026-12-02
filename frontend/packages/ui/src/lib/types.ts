import type { Component } from 'vue'

export interface SelectOption {
  value: string
  label: string
}

export interface NavItem {
  title: string
  to: string
  icon?: Component
  /** Extra route names that should highlight this item. */
  match?: string[]
  /** A count shown on the right, e.g. unread notifications (0 hides it). */
  badge?: number
}

export interface NavGroup {
  label?: string
  items: NavItem[]
}

export interface Column {
  key: string
  label: string
  class?: string
  align?: 'left' | 'right' | 'center'
}

export interface ChartSeries {
  key: string
  label: string
  /** A CSS color, e.g. "var(--chart-1)". */
  color: string
}
