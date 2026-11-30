<script setup lang="ts">
import { onKeyStroke, useStorage } from '@vueuse/core'
import { LogOut, PanelLeft } from 'lucide-vue-next'
import { DropdownMenuRoot, DropdownMenuTrigger } from 'reka-ui'
import { ref, watch, type Component } from 'vue'
import { useRoute } from 'vue-router'
import type { NavGroup } from '../../lib/types'
import Avatar from '../ui/Avatar.vue'
import Button from '../ui/Button.vue'
import DropdownMenuContent from '../ui/DropdownMenuContent.vue'
import DropdownMenuItem from '../ui/DropdownMenuItem.vue'
import DropdownMenuSeparator from '../ui/DropdownMenuSeparator.vue'
import Separator from '../ui/Separator.vue'
import ConfirmDialog from '../data/ConfirmDialog.vue'
import CommandSearch from './CommandSearch.vue'
import SidebarBody from './SidebarBody.vue'
import ThemeToggle from './ThemeToggle.vue'

/**
 * The page frame from the Studio Admin template
 * (github.com/arhamkhnz/next-shadcn-admin-dashboard, MIT):
 * a 17rem sidebar that collapses to icons (Ctrl/⌘+B), a 48px sticky header
 * with page search (Ctrl/⌘+J), theme button and account menu, and the page
 * centred at up to 1536px.
 */
const props = defineProps<{
  brand: string
  nav: NavGroup[]
  userName: string
  userEmail?: string
  quickAction?: { label: string; to: string; icon?: Component }
  secondaryAction?: { label: string; to: string; icon: Component }
  support?: { title: string; text: string }
}>()
const emit = defineEmits<{ signOut: [] }>()

const expanded = useStorage('stemic-sidebar-expanded', true)
const mobileOpen = ref(false)
const route = useRoute()
watch(() => route.fullPath, () => (mobileOpen.value = false))

function toggle() {
  if (window.matchMedia('(min-width: 768px)').matches) expanded.value = !expanded.value
  else mobileOpen.value = !mobileOpen.value
}
onKeyStroke('b', (event) => {
  if (event.metaKey || event.ctrlKey) {
    event.preventDefault()
    toggle()
  }
})
</script>

<template>
  <div
    class="group/sidebar-wrapper flex min-h-svh w-full [--sidebar-width:17rem] [--sidebar-width-icon:3rem]"
    :data-state="expanded ? 'expanded' : 'collapsed'"
  >
    <!-- Desktop sidebar: a spacer that keeps its width, and the fixed panel. -->
    <div
      class="group peer text-sidebar-foreground hidden md:block"
      :data-state="expanded ? 'expanded' : 'collapsed'"
      :data-collapsible="expanded ? '' : 'icon'"
      data-variant="sidebar"
      data-side="left"
    >
      <div class="relative w-(--sidebar-width) bg-transparent transition-[width] duration-200 ease-linear group-data-[collapsible=icon]:w-(--sidebar-width-icon)" />
      <aside
        class="fixed inset-y-0 left-0 z-10 hidden h-svh w-(--sidebar-width) border-r transition-[left,right,width] duration-200 ease-linear group-data-[collapsible=icon]:w-(--sidebar-width-icon) md:flex"
        aria-label="Main navigation"
      >
        <div class="bg-sidebar flex size-full flex-col">
          <SidebarBody
            :brand="props.brand"
            :nav="props.nav"
            :user-name="props.userName"
            :user-email="props.userEmail"
            :quick-action="props.quickAction"
            :secondary-action="props.secondaryAction"
            :support="props.support"
            @sign-out="emit('signOut')"
          >
            <template #user-menu><slot name="user-menu" /></template>
          </SidebarBody>
        </div>
      </aside>
    </div>

    <!-- Mobile: the sidebar slides in over the page. -->
    <Transition enter-from-class="opacity-0" leave-to-class="opacity-0" enter-active-class="transition-opacity" leave-active-class="transition-opacity">
      <div v-if="mobileOpen" class="fixed inset-0 z-50 bg-black/10 backdrop-blur-xs md:hidden" aria-hidden="true" @click="mobileOpen = false" />
    </Transition>
    <Transition enter-from-class="-translate-x-full" leave-to-class="-translate-x-full" enter-active-class="transition-transform duration-200" leave-active-class="transition-transform duration-200">
      <aside
        v-if="mobileOpen"
        class="group bg-sidebar text-sidebar-foreground fixed inset-y-0 left-0 z-50 flex w-[18rem] flex-col border-r shadow-lg md:hidden"
        data-collapsible=""
        aria-label="Main navigation"
      >
        <SidebarBody
          mobile
          :brand="props.brand"
          :nav="props.nav"
          :user-name="props.userName"
          :user-email="props.userEmail"
          :quick-action="props.quickAction"
          :secondary-action="props.secondaryAction"
          :support="props.support"
          @sign-out="emit('signOut')"
        >
          <template #user-menu><slot name="user-menu" /></template>
        </SidebarBody>
      </aside>
    </Transition>

    <main class="bg-background relative flex w-full min-w-0 flex-1 flex-col overflow-x-clip">
      <header class="bg-background/50 sticky top-0 z-40 flex h-12 shrink-0 items-center gap-2 border-b backdrop-blur-md">
        <div class="flex w-full items-center justify-between px-4 lg:px-6">
          <div class="flex items-center gap-1 lg:gap-2">
            <Button variant="ghost" size="icon-sm" class="-ml-1" aria-label="Toggle sidebar" title="Toggle sidebar (Ctrl/⌘+B)" @click="toggle">
              <PanelLeft />
            </Button>
            <Separator orientation="vertical" class="mx-2 h-4! self-center" />
            <CommandSearch :nav="props.nav" />
          </div>
          <div class="flex items-center gap-2">
            <slot name="header-actions" />
            <ThemeToggle />
            <DropdownMenuRoot>
              <DropdownMenuTrigger class="focus-visible:ring-ring/50 rounded-lg outline-none focus-visible:ring-3" aria-label="Account menu">
                <Avatar :name="props.userName" />
              </DropdownMenuTrigger>
              <DropdownMenuContent align="end" class="min-w-56 rounded-lg">
                <div class="flex items-center gap-2 px-1 py-1.5">
                  <Avatar :name="props.userName" class="size-9" />
                  <div class="grid min-w-0 flex-1 text-left text-sm leading-tight">
                    <span class="truncate font-semibold">{{ props.userName }}</span>
                    <span v-if="props.userEmail" class="truncate text-xs capitalize">{{ props.userEmail }}</span>
                  </div>
                </div>
                <DropdownMenuSeparator />
                <slot name="user-menu" />
                <DropdownMenuSeparator v-if="$slots['user-menu']" />
                <DropdownMenuItem @select="emit('signOut')"><LogOut aria-hidden="true" /> Log out</DropdownMenuItem>
              </DropdownMenuContent>
            </DropdownMenuRoot>
          </div>
        </div>
      </header>
      <div class="min-h-0 min-w-0 flex-1 overflow-x-hidden p-4 md:p-6">
        <div class="mx-auto w-full max-w-screen-2xl">
          <slot />
        </div>
      </div>
    </main>
    <ConfirmDialog />
  </div>
</template>
