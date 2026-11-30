import { useColorMode } from '@vueuse/core'

/** Light, dark or follow the system; remembered in this browser. */
export function useTheme() {
  const mode = useColorMode({ attribute: 'class', modes: { light: '', dark: 'dark' }, storageKey: 'stemic-theme' })
  const toggle = () => {
    mode.value = mode.state.value === 'dark' ? 'light' : 'dark'
  }
  return { mode, toggle }
}
