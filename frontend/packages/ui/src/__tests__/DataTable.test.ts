import { mount } from '@vue/test-utils'
import { describe, expect, it } from 'vitest'
import { h } from 'vue'
import DataTable from '../components/data/DataTable.vue'

const columns = [
  { key: 'name', label: 'Name' },
  { key: 'opted_out', label: 'Opted out' },
]

describe('DataTable', () => {
  it('shows rows, formats values and uses cell slots', () => {
    const wrapper = mount(DataTable, {
      props: { columns, rows: [{ id: 1, name: '<b>Jane</b>', opted_out: false }] },
      slots: { 'cell-name': ({ value }: { value: unknown }) => h('strong', String(value)) },
    })
    expect(wrapper.find('strong').text()).toBe('<b>Jane</b>')
    expect(wrapper.html()).not.toContain('<b>Jane</b></strong>')
    expect(wrapper.text()).toContain('No')
  })

  it('shows the empty state', () => {
    const wrapper = mount(DataTable, { props: { columns, rows: [], emptyTitle: 'No contacts yet' } })
    expect(wrapper.text()).toContain('No contacts yet')
  })
})
