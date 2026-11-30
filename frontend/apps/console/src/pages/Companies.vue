<script setup lang="ts">
import { Badge, DataTable, formatDate, formatNumber, Input, PageHeader } from '@stemic/ui'
import { computed, onMounted, ref } from 'vue'
import { api } from '../api'
import type { Company } from '../types'

const companies = ref<Company[]>([])
const loading = ref(true)
const search = ref('')
onMounted(async () => {
  try {
    companies.value = await api.get<Company[]>('/admin/clients')
  } finally {
    loading.value = false
  }
})
const shown = computed(() => {
  const q = search.value.trim().toLowerCase()
  return q ? companies.value.filter((c) => `${c.name} ${c.contact_email}`.toLowerCase().includes(q)) : companies.value
})
</script>

<template>
  <PageHeader title="Companies" :description="`${formatNumber(companies.length)} customers.`">
    <template #actions><Input v-model="search" placeholder="Search name or email" class="w-64" aria-label="Search companies" /></template>
  </PageHeader>
  <DataTable
    :columns="[
      { key: 'name', label: 'Company' },
      { key: 'contact_email', label: 'Contact' },
      { key: 'sms_credits', label: 'SMS credits', align: 'right' },
      { key: 'email_credits', label: 'Email credits', align: 'right' },
      { key: 'is_active', label: 'Status' },
      { key: 'created_at', label: 'Joined' },
    ]"
    :rows="shown"
    :loading="loading"
    empty-title="No companies match"
  >
    <template #cell-sms_credits="{ row }">{{ formatNumber((row as Company).sms_credits) }}</template>
    <template #cell-email_credits="{ row }">{{ formatNumber((row as Company).email_credits) }}</template>
    <template #cell-is_active="{ row }"><Badge :variant="(row as Company).is_active ? 'success' : 'destructive'">{{ (row as Company).is_active ? 'Active' : 'Suspended' }}</Badge></template>
    <template #cell-created_at="{ row }">{{ formatDate((row as Company).created_at) }}</template>
  </DataTable>
</template>
