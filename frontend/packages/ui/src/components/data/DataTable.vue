<script setup lang="ts" generic="Row extends object">
import { cn } from '../../lib/utils'
import type { Column } from '../../lib/types'
import Skeleton from '../ui/Skeleton.vue'
import Table from '../ui/Table.vue'
import TableBody from '../ui/TableBody.vue'
import TableCell from '../ui/TableCell.vue'
import TableHead from '../ui/TableHead.vue'
import TableHeader from '../ui/TableHeader.vue'
import TableRow from '../ui/TableRow.vue'
import EmptyState from './EmptyState.vue'

/**
 * Rows in a table. Customise a column with a slot named after its key:
 *   <template #cell-status="{ row }"><Badge>{{ row.status }}</Badge></template>
 */
const props = withDefaults(
  defineProps<{
    columns: Column[]
    rows: Row[]
    rowKey?: string
    loading?: boolean
    emptyTitle?: string
    emptyDescription?: string
  }>(),
  { rowKey: 'id', loading: false, emptyTitle: 'Nothing here yet' },
)

const alignClass = (align?: Column['align']) =>
  align === 'right' ? 'text-right' : align === 'center' ? 'text-center' : 'text-left'

const cell = (row: Row, key: string): unknown => (row as Record<string, unknown>)[key]

function display(value: unknown): string {
  if (value === null || value === undefined || value === '') return '—'
  if (typeof value === 'boolean') return value ? 'Yes' : 'No'
  if (Array.isArray(value)) return value.join(', ')
  if (typeof value === 'object') return JSON.stringify(value)
  return String(value)
}
</script>

<template>
  <div class="bg-card overflow-hidden rounded-lg border">
    <Table>
      <TableHeader class="bg-muted/15">
        <TableRow class="hover:bg-transparent">
          <TableHead v-for="column in props.columns" :key="column.key" :class="cn('h-11 p-3 font-medium', alignClass(column.align), column.class)">
            {{ column.label }}
          </TableHead>
          <TableHead v-if="$slots.actions" class="h-11 w-0 p-3"><span class="sr-only">Actions</span></TableHead>
        </TableRow>
      </TableHeader>
      <TableBody>
        <template v-if="props.loading">
          <TableRow v-for="i in 5" :key="`loading-${i}`">
            <TableCell v-for="column in props.columns" :key="column.key" class="p-3"><Skeleton class="h-4 w-full max-w-32" /></TableCell>
            <TableCell v-if="$slots.actions" />
          </TableRow>
        </template>
        <template v-else-if="props.rows.length">
          <TableRow v-for="(row, index) in props.rows" :key="String(cell(row, props.rowKey) ?? index)">
            <TableCell v-for="column in props.columns" :key="column.key" :class="cn('p-3', alignClass(column.align), column.class)">
              <slot :name="`cell-${column.key}`" :row="row" :value="cell(row, column.key)">{{ display(cell(row, column.key)) }}</slot>
            </TableCell>
            <TableCell v-if="$slots.actions" class="p-3 text-right whitespace-nowrap">
              <slot name="actions" :row="row" />
            </TableCell>
          </TableRow>
        </template>
        <TableRow v-else class="hover:bg-transparent">
          <TableCell :colspan="props.columns.length + ($slots.actions ? 1 : 0)">
            <EmptyState :title="props.emptyTitle" :description="props.emptyDescription">
              <slot name="empty" />
            </EmptyState>
          </TableCell>
        </TableRow>
      </TableBody>
    </Table>
  </div>
</template>
