import { toast } from '@stemic/ui'
import { onMounted, ref, shallowRef, type Ref } from 'vue'

/** Loads data when the page opens; `reload()` after changes. */
export function useResource<T>(loader: () => Promise<T>, initial: T) {
  const data = shallowRef(initial) as Ref<T>
  const loading = ref(true)
  const error = ref<string | null>(null)

  async function reload(): Promise<void> {
    loading.value = true
    error.value = null
    try {
      data.value = await loader()
    } catch (err) {
      error.value = err instanceof Error ? err.message : String(err)
    } finally {
      loading.value = false
    }
  }

  onMounted(reload)
  return { data, loading, error, reload }
}

/** Runs an action, toasting success or the server's error. Returns the result or undefined. */
export async function run<T>(action: () => Promise<T>, success?: string | ((result: T) => string)): Promise<T | undefined> {
  try {
    const result = await action()
    if (success) toast.success(typeof success === 'function' ? success(result) : success)
    return result
  } catch (err) {
    toast.error(err instanceof Error ? err.message : String(err))
    return undefined
  }
}
