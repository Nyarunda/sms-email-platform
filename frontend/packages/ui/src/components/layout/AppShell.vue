<script setup lang="ts">
import { useStorage } from '@vueuse/core'
import { ChevronsUpDown, LogOut, Menu, PanelLeft, X } from 'lucide-vue-next'
import { DropdownMenuRoot, DropdownMenuTrigger } from 'reka-ui'
import { ref, watch } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { cn } from '../../lib/utils'
import type { NavGroup, NavItem } from '../../lib/types'
import Avatar from '../ui/Avatar.vue'
import Button from '../ui/Button.vue'
import DropdownMenuContent from '../ui/DropdownMenuContent.vue'
import DropdownMenuItem from '../ui/DropdownMenuItem.vue'
import DropdownMenuLabel from '../ui/DropdownMenuLabel.vue'
import DropdownMenuSeparator from '../ui/DropdownMenuSeparator.vue'
import Separator from '../ui/Separator.vue'
import ConfirmDialog from '../data/ConfirmDialog.vue'
import ThemeToggle from './ThemeToggle.vue'

/**
 * The page frame from the Studio Admin template: a collapsible sidebar on
 * the left, and the page in a rounded "inset" panel with a header on top.
 */
const props = defineProps<{
  brand: string
  brandSubtitle?: string
  nav: NavGroup[]
  userName: string
  userDetail?: string
}>()
const emit = defineEmits<{ signOut: [] }>()

const collapsed = useStorage('stemic-sidebar-collapsed', false)
const mobileOpen = ref(false)
const route = useRoute()
watch(() => route.fullPath, () => (mobileOpen.value = false))

function active(item: NavItem): boolean {
  if (item.match?.includes(String(route.name))) return true
  if (item.to === '/') return route.path === '/'
  return route.path === item.to || route.path.startsWith(`${item.to}/`)
}
</script>

<template>
  <div class="bg-sidebar text-sidebar-foreground flex min-h-svh">
    <!-- Mobile: the sidebar slides over the page. -->
    <div v-if="mobileOpen" class="fixed inset-0 z-40 bg-black/50 md:hidden" aria-hidden="true" @click="mobileOpen = false" />
    <aside
      :class="
        cn(
          'bg-sidebar border-sidebar-border fixed inset-y-0 left-0 z-50 flex w-64 flex-col border-r transition-[width,transform] duration-200 md:sticky md:top-0 md:h-svh md:translate-x-0 md:border-r-0',
          mobileOpen ? 'translate-x-0' : '-translate-x-full',
          collapsed ? 'md:w-14' : 'md:w-64',
        )
      "
      aria-label="Main navigation"
    >
      <div class="flex h-14 items-center gap-2 px-3">
        <div class="bg-sidebar-primary text-sidebar-primary-foreground flex size-8 shrink-0 items-center justify-center rounded-lg text-sm font-bold">
          {{ props.brand.slice(0, 1) }}
        </div>
        <div v-if="!collapsed" class="grid min-w-0 leading-tight">
          <span class="truncate font-semibold">{{ props.brand }}</span>
          <span v-if="props.brandSubtitle" class="text-muted-foreground truncate text-xs">{{ props.brandSubtitle }}</span>
        </div>
        <Button variant="ghost" size="icon" class="ml-auto md:hidden" aria-label="Close menu" @click="mobileOpen = false">
          <X />
        </Button>
      </div>

      <nav class="flex-1 overflow-y-auto px-2 py-2">
        <div v-for="(group, gi) in props.nav" :key="gi" class="mb-3">
          <div v-if="group.label && !collapsed" class="text-muted-foreground px-2 pb-1 text-xs font-medium">{{ group.label }}</div>
          <ul class="grid gap-0.5">
            <li v-for="item in group.items" :key="item.to">
              <RouterLink
                :to="item.to"
                :title="collapsed ? item.title : undefined"
                :aria-current="active(item) ? 'page' : undefined"
                :class="
                  cn(
                    'hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-sidebar-ring flex h-8 items-center gap-2 rounded-md px-2 text-sm outline-none focus-visible:ring-2 [&_svg]:size-4 [&_svg]:shrink-0',
                    active(item) && 'bg-sidebar-accent text-sidebar-accent-foreground font-medium',
                    collapsed && 'md:justify-center md:px-0',
                  )
                "
              >
                <component :is="item.icon" v-if="item.icon" aria-hidden="true" />
                <span :class="cn('truncate', collapsed && 'md:sr-only')">{{ item.title }}</span>
              </RouterLink>
            </li>
          </ul>
        </div>
      </nav>

      <div class="p-2">
        <DropdownMenuRoot>
          <DropdownMenuTrigger
            :class="
              cn(
                'hover:bg-sidebar-accent data-[state=open]:bg-sidebar-accent flex w-full items-center gap-2 rounded-md p-2 text-left text-sm outline-none',
                collapsed && 'md:justify-center md:p-1',
              )
            "
          >
            <Avatar :name="props.userName" />
            <span v-if="!collapsed" class="grid min-w-0 flex-1 leading-tight">
              <span class="truncate font-medium">{{ props.userName }}</span>
              <span v-if="props.userDetail" class="text-muted-foreground truncate text-xs">{{ props.userDetail }}</span>
            </span>
            <ChevronsUpDown v-if="!collapsed" class="ml-auto size-4" aria-hidden="true" />
          </DropdownMenuTrigger>
          <DropdownMenuContent side="top" align="start" class="w-56">
            <DropdownMenuLabel>
              <div class="grid leading-tight">
                <span class="truncate">{{ props.userName }}</span>
                <span v-if="props.userDetail" class="text-muted-foreground truncate text-xs font-normal">{{ props.userDetail }}</span>
              </div>
            </DropdownMenuLabel>
            <DropdownMenuSeparator />
            <slot name="user-menu" />
            <DropdownMenuItem variant="destructive" @select="emit('signOut')">
              <LogOut aria-hidden="true" /> Sign out
            </DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenuRoot>
      </div>
    </aside>

    <div class="flex min-w-0 flex-1 flex-col md:py-2 md:pr-2">
      <div class="bg-background text-foreground flex min-h-full flex-1 flex-col md:rounded-xl md:border md:shadow-xs">
        <header class="bg-background/95 sticky top-0 z-30 flex h-14 shrink-0 items-center gap-2 border-b px-4 backdrop-blur md:rounded-t-xl">
          <Button variant="ghost" size="icon" class="-ml-1 md:hidden" aria-label="Open menu" @click="mobileOpen = true">
            <Menu />
          </Button>
          <Button
            variant="ghost"
            size="icon"
            class="-ml-1 hidden md:inline-flex"
            :aria-label="collapsed ? 'Expand sidebar' : 'Collapse sidebar'"
            @click="collapsed = !collapsed"
          >
            <PanelLeft />
          </Button>
          <Separator orientation="vertical" class="mx-1 !h-4" />
          <div class="min-w-0 flex-1"><slot name="header" /></div>
          <slot name="header-actions" />
          <ThemeToggle />
        </header>
        <main id="main" class="flex-1 p-4 md:p-6">
          <slot />
        </main>
      </div>
    </div>
    <ConfirmDialog />
  </div>
</template>
