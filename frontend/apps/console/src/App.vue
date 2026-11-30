<script setup lang="ts">
import { Toaster } from '@stemic/ui'
</script>

<template>
  <RouterView />
  <Toaster rich-colors close-button position="top-right" />
</template>
