<script setup lang="ts">
import { Moon, Sun } from 'lucide-vue-next'
import Button from '../ui/Button.vue'
import { useTheme } from '../../composables/useTheme'

const { toggle } = useTheme()
</script>

<template>
  <Button variant="ghost" size="icon" aria-label="Switch light or dark mode" @click="toggle">
    <Sun class="dark:hidden" />
    <Moon class="hidden dark:block" />
  </Button>
</template>
