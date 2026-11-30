<script setup lang="ts">
import { onKeyStroke } from '@vueuse/core'
import { Search } from 'lucide-vue-next'
import { DialogContent, DialogOverlay, DialogPortal, DialogRoot, DialogTitle } from 'reka-ui'
import { computed, nextTick, ref, watch } from 'vue'
import { useRouter } from 'vue-router'
import { cn } from '../../lib/utils'
import type { NavGroup } from '../../lib/types'

/** The header's "Search ⌘J": jump to any page by typing its name. */
const props = defineProps<{ nav: NavGroup[] }>()
const router = useRouter()
const open = ref(false)
const query = ref('')
const highlighted = ref(0)
const input = ref<HTMLInputElement | null>(null)
const isMac = typeof navigator !== 'undefined' && /Mac|iPhone|iPad/.test(navigator.platform)

onKeyStroke('j', (event) => {
  if (event.metaKey || event.ctrlKey) {
    event.preventDefault()
    open.value = !open.value
  }
})

const results = computed(() => {
  const q = query.value.trim().toLowerCase()
  return props.nav
    .map((group) => ({
      label: group.label ?? 'Pages',
      items: group.items.filter((item) => !q || `${group.label ?? ''} ${item.title}`.toLowerCase().includes(q)),
    }))
    .filter((group) => group.items.length)
})
const flat = computed(() => results.value.flatMap((group) => group.items))

watch(open, async (isOpen) => {
  if (isOpen) {
    query.value = ''
    highlighted.value = 0
    await nextTick()
    input.value?.focus()
  }
})
watch(query, () => (highlighted.value = 0))

function go(to: string) {
  open.value = false
  void router.push(to)
}
function onKey(event: KeyboardEvent) {
  if (event.key === 'ArrowDown') {
    event.preventDefault()
    highlighted.value = Math.min(flat.value.length - 1, highlighted.value + 1)
  } else if (event.key === 'ArrowUp') {
    event.preventDefault()
    highlighted.value = Math.max(0, highlighted.value - 1)
  } else if (event.key === 'Enter') {
    const item = flat.value[highlighted.value]
    if (item) go(item.to)
  }
}
const indexOf = (to: string) => flat.value.findIndex((item) => item.to === to)
</script>

<template>
  <button
    type="button"
    class="text-muted-foreground hover:text-foreground inline-flex h-8 items-center gap-1.5 text-sm font-normal outline-none focus-visible:underline [&_svg]:size-4"
    @click="open = true"
  >
    <Search aria-hidden="true" />
    Search
    <kbd class="bg-muted pointer-events-none inline-flex h-5 items-center gap-1 rounded border px-1.5 text-[10px] font-medium select-none">
      <span class="text-xs">{{ isMac ? '⌘' : 'Ctrl' }}</span>J
    </kbd>
  </button>

  <DialogRoot v-model:open="open">
    <DialogPortal>
      <DialogOverlay class="data-[state=open]:animate-in data-[state=open]:fade-in-0 fixed inset-0 z-50 bg-black/10 supports-backdrop-filter:backdrop-blur-xs" />
      <DialogContent
        class="bg-popover text-popover-foreground ring-foreground/10 data-[state=open]:animate-in data-[state=open]:fade-in-0 data-[state=open]:zoom-in-95 fixed top-1/3 left-1/2 z-50 w-full max-w-[calc(100%-2rem)] -translate-x-1/2 -translate-y-1/3 overflow-hidden rounded-xl p-0 ring-1 shadow-lg outline-none sm:max-w-lg"
      >
        <DialogTitle class="sr-only">Search pages</DialogTitle>
        <div class="flex h-11 items-center gap-2 border-b px-3">
          <Search class="size-4 shrink-0 opacity-50" aria-hidden="true" />
          <input
            ref="input"
            v-model="query"
            class="placeholder:text-muted-foreground flex h-10 w-full bg-transparent py-3 text-sm outline-hidden"
            placeholder="Search pages…"
            aria-label="Search pages"
            role="combobox"
            aria-expanded="true"
            aria-controls="command-results"
            @keydown="onKey"
          />
        </div>
        <div id="command-results" role="listbox" class="max-h-80 overflow-y-auto p-1">
          <p v-if="!flat.length" class="py-6 text-center text-sm">No results found.</p>
          <div v-for="group in results" :key="group.label" class="p-1">
            <div class="text-muted-foreground px-2 py-1.5 text-xs font-medium">{{ group.label }}</div>
            <button
              v-for="item in group.items"
              :key="item.to"
              type="button"
              role="option"
              :aria-selected="indexOf(item.to) === highlighted"
              :class="
                cn(
                  'relative flex w-full cursor-default items-center gap-2 rounded-md px-2 py-1.5 text-left text-sm outline-hidden select-none [&_svg]:size-4 [&_svg]:shrink-0',
                  indexOf(item.to) === highlighted && 'bg-accent text-accent-foreground',
                )
              "
              @mouseenter="highlighted = indexOf(item.to)"
              @click="go(item.to)"
            >
              <component :is="item.icon" v-if="item.icon" aria-hidden="true" />
              <span class="truncate">{{ item.title }}</span>
            </button>
          </div>
        </div>
      </DialogContent>
    </DialogPortal>
  </DialogRoot>
</template>
