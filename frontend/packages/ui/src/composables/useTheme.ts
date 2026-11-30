import { useColorMode } from '@vueuse/core'
import { computed } from 'vue'

const ORDER = ['light', 'dark', 'auto'] as const

/** Light, dark or follow the system (like the template's theme button); remembered in this browser. */
export function useTheme() {
  const mode = useColorMode({ attribute: 'class', modes: { light: '', dark: 'dark' }, storageKey: 'stemic-theme' })
  /** What the person chose: light, dark or auto (system). */
  const choice = computed(() => mode.store.value)
  const cycle = () => {
    const i = ORDER.indexOf(mode.store.value as (typeof ORDER)[number])
    mode.value = ORDER[(i + 1) % ORDER.length] ?? 'light'
  }
  return { mode, choice, cycle, toggle: cycle }
}
