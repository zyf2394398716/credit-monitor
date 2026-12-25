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

test('按账号分开写', async ($, on) => {
  const paths: string[] = []
  let account = ''
  on('clock.now', () => ({ value: NOW }))
  on('fs.read', () => ({ value: '' }))
  on('fs.write', (_, e) => {
    const { path, text } = e as unknown as { path: string; text: string }
    paths.push(path.split(/[\\/]/).pop()!)
    account = JSON.parse(text).account
    return { value: undefined }
  })
  on('prompt.context', (_, e) => ({ blocks: e.blocks }))
  on('session.measure', (_, e) => ({ changed: e.changed }))
  const limits = [{ kind: 'seven_day', percentUsed: 5 }]
  await $.session.measure(measure(limits))
  for (const who of ['a.b@example.com', 'c@example.org']) {
    await $.prompt.context({ blocks: [{ name: 'userEmail', text: `The user's email address is ${who}. Use it.` }] } as never)
    await $.session.measure(measure(limits))
  }
  expect(paths).toEqual(['claude.json', 'claude-a.b@example.com.json', 'claude-c@example.org.json'])
  expect(account).toBe('c@example.org')
})
