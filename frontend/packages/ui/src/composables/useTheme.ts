import { useColorMode } from '@vueuse/core'
import { computed } from 'vue'

const ORDER = ['light', 'dark', 'auto'] as const

/** Light (the default, like the template), dark or follow the system; remembered in this browser. */
export function useTheme() {
  const mode = useColorMode({ attribute: 'class', modes: { light: '', dark: 'dark' }, storageKey: 'stemic-theme', initialValue: 'light' })
  /** What the person chose: light, dark or auto (system). */
  const choice = computed(() => mode.store.value)
  const cycle = () => {
    const i = ORDER.indexOf(mode.store.value as (typeof ORDER)[number])
    mode.value = ORDER[(i + 1) % ORDER.length] ?? 'light'
  }
  return { mode, choice, cycle, toggle: cycle }
}
