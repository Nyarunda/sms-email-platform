import { reactive } from 'vue'

interface ConfirmRequest {
  open: boolean
  title: string
  description: string
  confirmLabel: string
  destructive: boolean
  resolve: ((ok: boolean) => void) | null
}

/** Shared state read by <ConfirmDialog /> (mounted once in the app shell). */
export const confirmState = reactive<ConfirmRequest>({
  open: false,
  title: '',
  description: '',
  confirmLabel: 'Continue',
  destructive: false,
  resolve: null,
})

/** `if (await confirm({ title: 'Delete?' })) ...` */
export function confirm(options: { title: string; description?: string; confirmLabel?: string; destructive?: boolean }): Promise<boolean> {
  confirmState.resolve?.(false)
  return new Promise((resolve) => {
    Object.assign(confirmState, {
      open: true,
      title: options.title,
      description: options.description ?? '',
      confirmLabel: options.confirmLabel ?? 'Continue',
      destructive: options.destructive ?? false,
      resolve,
    })
  })
}

export function settleConfirm(ok: boolean): void {
  const resolve = confirmState.resolve
  confirmState.open = false
  confirmState.resolve = null
  resolve?.(ok)
}
