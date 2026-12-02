<script setup lang="ts">
import { EllipsisVertical, LogOut, PlusCircle } from 'lucide-vue-next'
import { DropdownMenuRoot, DropdownMenuTrigger } from 'reka-ui'
import type { Component } from 'vue'
import { RouterLink, useRoute } from 'vue-router'
import { cn } from '../../lib/utils'
import type { NavGroup } from '../../lib/types'
import Avatar from '../ui/Avatar.vue'
import Card from '../ui/Card.vue'
import CardDescription from '../ui/CardDescription.vue'
import CardHeader from '../ui/CardHeader.vue'
import CardTitle from '../ui/CardTitle.vue'
import DropdownMenuContent from '../ui/DropdownMenuContent.vue'
import DropdownMenuItem from '../ui/DropdownMenuItem.vue'
import DropdownMenuSeparator from '../ui/DropdownMenuSeparator.vue'
import AppLogo from './AppLogo.vue'
import { isActive } from './navActive'

/**
 * The inside of the sidebar, as in the Studio Admin template: logo, a
 * primary quick action, grouped navigation, a support card and the
 * signed-in person. Collapses to icons via the parent's
 * data-collapsible="icon" (group-data-[collapsible=icon]:...).
 */
const props = defineProps<{
  brand: string
  nav: NavGroup[]
  userName: string
  userEmail?: string
  quickAction?: { label: string; to: string; icon?: Component }
  secondaryAction?: { label: string; to: string; icon: Component }
  support?: { title: string; text: string }
  mobile?: boolean
}>()
const emit = defineEmits<{ signOut: [] }>()
const route = useRoute()

// shadcn SidebarMenuButton (default size).
const menuButton =
  'peer/menu-button group/menu-button flex w-full items-center gap-2 overflow-hidden rounded-md p-2 text-left text-sm ring-sidebar-ring outline-hidden transition-[width,height,padding] group-data-[collapsible=icon]:size-8! group-data-[collapsible=icon]:p-2! hover:bg-sidebar-accent hover:text-sidebar-accent-foreground focus-visible:ring-2 active:bg-sidebar-accent active:text-sidebar-accent-foreground data-[active=true]:bg-sidebar-accent data-[active=true]:font-medium data-[active=true]:text-sidebar-accent-foreground [&_svg]:size-4 [&_svg]:shrink-0 [&>span:last-child]:truncate h-8'
</script>

<template>
  <div data-slot="sidebar-header" class="flex flex-col gap-2 p-2">
    <ul class="flex w-full min-w-0 flex-col gap-0">
      <li class="group/menu-item relative">
        <RouterLink to="/" :class="menuButton" :title="props.brand">
          <AppLogo />
          <span class="text-base font-semibold">{{ props.brand }}</span>
        </RouterLink>
      </li>
    </ul>
  </div>

  <div data-slot="sidebar-content" class="no-scrollbar flex min-h-0 flex-1 flex-col gap-0 overflow-auto group-data-[collapsible=icon]:overflow-hidden">
    <div v-if="props.quickAction" class="relative flex w-full min-w-0 flex-col p-2">
      <div class="flex items-center gap-2">
        <RouterLink
          :to="props.quickAction.to"
          :title="props.quickAction.label"
          :class="cn(menuButton, 'bg-primary text-primary-foreground hover:bg-primary/90 hover:text-primary-foreground active:bg-primary/90 active:text-primary-foreground min-w-8 duration-200 ease-linear')"
        >
          <component :is="props.quickAction.icon ?? PlusCircle" />
          <span>{{ props.quickAction.label }}</span>
        </RouterLink>
        <RouterLink
          v-if="props.secondaryAction"
          :to="props.secondaryAction.to"
          :title="props.secondaryAction.label"
          class="border-border bg-background hover:bg-muted dark:border-input dark:bg-input/30 dark:hover:bg-input/50 inline-flex size-8 shrink-0 items-center justify-center rounded-lg border transition-all group-data-[collapsible=icon]:hidden [&_svg]:size-4"
        >
          <component :is="props.secondaryAction.icon" aria-hidden="true" />
          <span class="sr-only">{{ props.secondaryAction.label }}</span>
        </RouterLink>
      </div>
    </div>

    <div v-for="(group, gi) in props.nav" :key="gi" data-slot="sidebar-group" class="relative flex w-full min-w-0 flex-col p-2">
      <div
        v-if="group.label"
        class="text-sidebar-foreground/70 ring-sidebar-ring flex h-8 shrink-0 items-center rounded-md px-2 text-xs font-medium outline-hidden transition-[margin,opacity] duration-200 ease-linear group-data-[collapsible=icon]:pointer-events-none group-data-[collapsible=icon]:-mt-8 group-data-[collapsible=icon]:opacity-0"
      >
        {{ group.label }}
      </div>
      <ul class="flex w-full min-w-0 flex-col gap-0">
        <li v-for="item in group.items" :key="item.to" class="group/menu-item relative">
          <RouterLink
            :to="item.to"
            :title="item.title"
            :data-active="isActive(item, route) || undefined"
            :aria-current="isActive(item, route) ? 'page' : undefined"
            :class="menuButton"
          >
            <component :is="item.icon" v-if="item.icon" aria-hidden="true" />
            <span
              v-else
              class="flex size-4 shrink-0 items-center justify-center rounded-xs text-[10px] font-medium outline"
              aria-hidden="true"
              >{{ item.title.slice(0, 1) }}</span
            >
            <span class="truncate">{{ item.title }}</span>
            <span
              v-if="item.badge"
              class="bg-primary text-primary-foreground ml-auto flex h-5 min-w-5 items-center justify-center rounded-full px-1.5 text-xs font-medium tabular-nums group-data-[collapsible=icon]:hidden"
              :aria-label="`${item.badge} new`"
              >{{ item.badge > 99 ? '99+' : item.badge }}</span
            >
          </RouterLink>
        </li>
      </ul>
    </div>
  </div>

  <div data-slot="sidebar-footer" class="flex flex-col gap-2 p-2">
    <Card v-if="props.support" size="sm" class="overflow-hidden shadow-none group-data-[collapsible=icon]:hidden">
      <CardHeader class="min-w-0 px-4">
        <CardTitle class="truncate text-sm">{{ props.support.title }}</CardTitle>
        <CardDescription class="line-clamp-3">{{ props.support.text }}</CardDescription>
      </CardHeader>
    </Card>
    <ul class="flex w-full min-w-0 flex-col gap-0">
      <li class="group/menu-item relative">
        <DropdownMenuRoot>
          <DropdownMenuTrigger
            :class="cn(menuButton, 'data-[state=open]:bg-sidebar-accent data-[state=open]:text-sidebar-accent-foreground h-12 group-data-[collapsible=icon]:p-0!')"
          >
            <Avatar :name="props.userName" class="grayscale" />
            <span class="grid flex-1 text-left text-sm leading-tight">
              <span class="truncate font-medium">{{ props.userName }}</span>
              <span v-if="props.userEmail" class="text-muted-foreground truncate text-xs">{{ props.userEmail }}</span>
            </span>
            <EllipsisVertical class="ml-auto size-4" aria-hidden="true" />
          </DropdownMenuTrigger>
          <DropdownMenuContent :side="props.mobile ? 'bottom' : 'right'" align="end" class="min-w-56 rounded-lg">
            <div class="flex items-center gap-2 px-1 py-1.5 text-left text-sm">
              <Avatar :name="props.userName" />
              <div class="grid flex-1 text-left text-sm leading-tight">
                <span class="truncate font-medium">{{ props.userName }}</span>
                <span v-if="props.userEmail" class="text-muted-foreground truncate text-xs">{{ props.userEmail }}</span>
              </div>
            </div>
            <DropdownMenuSeparator />
            <slot name="user-menu" />
            <DropdownMenuSeparator v-if="$slots['user-menu']" />
            <DropdownMenuItem @select="emit('signOut')"><LogOut aria-hidden="true" /> Log out</DropdownMenuItem>
          </DropdownMenuContent>
        </DropdownMenuRoot>
      </li>
    </ul>
  </div>
</template>
