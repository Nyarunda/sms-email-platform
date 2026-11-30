<script setup lang="ts">
import { Monitor, Moon, Sun } from 'lucide-vue-next'
import { computed } from 'vue'
import Button from '../ui/Button.vue'
import { useTheme } from '../../composables/useTheme'

const props = withDefaults(defineProps<{ variant?: 'default' | 'ghost' | 'outline' }>(), { variant: 'default' })
const { choice, cycle } = useTheme()
const label = computed(() => `Theme: ${choice.value === 'auto' ? 'system' : choice.value}. Click to change.`)
</script>

<template>
  <Button :variant="props.variant" size="icon" :aria-label="label" :title="label" @click="cycle">
    <Monitor v-if="choice === 'auto'" />
    <template v-else>
      <Sun class="hidden dark:block" />
      <Moon class="block dark:hidden" />
    </template>
  </Button>
</template>
