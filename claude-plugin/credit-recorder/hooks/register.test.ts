import { expect, test } from 'claude-code/testing'

const NOW = Date.parse('2026-12-24T12:00:00Z')
const measure = (rateLimits: { kind: string; percentUsed: number; resetsAt?: string }[]) =>
  ({ context: { window: 200000 }, rateLimits, changed: ['rateLimits'] }) as never

test('写下新数字，并保留这次没报的窗口', async ($, on) => {
  const old = { windows: [{ id: 'five_hour', usedPercent: 80, resetsAt: '2026-12-24T11:00:00Z', observedAt: '2026-12-24T10:00:00Z' }] }
  let written = ''
  on('clock.now', () => ({ value: NOW }))
  on('fs.read', () => ({ value: JSON.stringify(old) }))
  on('fs.write', (_, e) => {
    written = String((e as { text?: string }).text)
    return { value: undefined }
  })
  on('session.measure', (_, e) => ({ changed: e.changed }))
  await $.session.measure(measure([{ kind: 'seven_day', percentUsed: 75, resetsAt: '2026-12-28T13:00:00Z' }]))
  const { windows } = JSON.parse(written)
  expect(windows.map((w: { id: string; usedPercent: number }) => [w.id, w.usedPercent])).toEqual([['weekly', 75], ['five_hour', 80]])
})

test('没有额度数据时不写文件', async ($, on) => {
  let writes = 0
  on('fs.write', () => {
    writes++
    return { value: undefined }
  })
  on('session.measure', (_, e) => ({ changed: e.changed }))
  await $.session.measure(measure([]))
  expect(writes).toBe(0)
})
