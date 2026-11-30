<script setup lang="ts">
import AppLogo from './AppLogo.vue'
import ThemeToggle from './ThemeToggle.vue'

/** The template's sign-in layout: a brand panel on the left third, the form centred on the right. */
const props = defineProps<{ title: string; description?: string; panelTitle: string; panelText?: string }>()
</script>

<template>
  <div class="flex min-h-dvh">
    <div class="bg-primary hidden lg:block lg:w-1/3">
      <div class="flex h-full flex-col items-center justify-center p-12 text-center">
        <div class="space-y-6">
          <AppLogo class="text-primary-foreground [&_path:last-child]:fill-primary mx-auto size-12" />
          <div class="space-y-2">
            <p class="text-primary-foreground text-5xl font-light">{{ props.panelTitle }}</p>
            <p v-if="props.panelText" class="text-primary-foreground/80 text-xl">{{ props.panelText }}</p>
          </div>
        </div>
      </div>
    </div>
    <div class="bg-background relative flex w-full items-center justify-center p-8 lg:w-2/3">
      <div class="absolute top-4 right-4"><ThemeToggle variant="ghost" /></div>
      <div class="w-full max-w-md space-y-10 py-24 lg:py-32">
        <div class="space-y-4 text-center">
          <h1 class="font-medium tracking-tight">{{ props.title }}</h1>
          <p v-if="props.description" class="text-muted-foreground mx-auto max-w-xl">{{ props.description }}</p>
        </div>
        <div class="space-y-4">
          <slot />
          <div v-if="$slots.footer" class="text-muted-foreground text-center text-xs"><slot name="footer" /></div>
        </div>
      </div>
    </div>
  </div>
</template>
