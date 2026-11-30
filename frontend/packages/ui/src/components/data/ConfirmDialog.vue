<script setup lang="ts">
import { computed } from 'vue'
import { confirmState, settleConfirm } from '../../composables/useConfirm'
import Button from '../ui/Button.vue'
import Dialog from '../ui/Dialog.vue'

const open = computed({
  get: () => confirmState.open,
  set: (value: boolean) => {
    if (!value) settleConfirm(false)
  },
})
</script>

<template>
  <Dialog v-model:open="open" :title="confirmState.title" :description="confirmState.description || undefined">
    <template #footer>
      <Button variant="outline" @click="settleConfirm(false)">Cancel</Button>
      <Button :variant="confirmState.destructive ? 'destructive' : 'default'" @click="settleConfirm(true)">
        {{ confirmState.confirmLabel }}
      </Button>
    </template>
  </Dialog>
</template>
