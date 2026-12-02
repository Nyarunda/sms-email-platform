<script setup lang="ts">
import { Button, EmptyState } from '@stemic/ui'
import { SearchX } from 'lucide-vue-next'
</script>

<template>
  <EmptyState :icon="SearchX" title="Page not found" description="The page you're looking for doesn't exist or has moved.">
    <Button @click="$router.push({ name: 'dashboard' })">Go to the dashboard</Button>
  </EmptyState>
</template>
