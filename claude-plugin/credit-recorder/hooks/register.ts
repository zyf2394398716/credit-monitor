import { atom, read, update } from 'claude-code'
import type { Register } from 'claude-code'

const DATA = 'E:/AI/credit-monitor/data'
const email = atom({ plugin: 'credit-recorder', key: 'email' } as const, '')
const IDS: Record<string, string> = { five_hour: 'five_hour', seven_day: 'weekly' }

type Window = { id: string; usedPercent: number; resetsAt: string | null; observedAt: string }

const parse = (text: string): Window[] => {
  try {
    return JSON.parse(text).windows ?? []
  } catch {
    return []
  }
}

export const register: Register = on => {
  // 会话上下文里本来就带着当前账号的邮箱，用它区分账号，只写在本机
  on('prompt.context', async ($, e, next) => {
    const text = e.blocks.find(block => block.name === 'userEmail')?.text ?? ''
    const found = text.match(/[\w.+-]+@[\w-]+(?:\.[\w-]+)+/)?.[0] ?? ''
    if (found) await update($, email, () => found)
    return next(e)
  })

  // 引擎在每轮回复后推送的数字，插件不发任何请求
  on('session.measure', async ($, e, next) => {
    const limits = e.rateLimits.filter(limit => IDS[limit.kind])
    if (limits.length > 0) {
      const account = await read($, email)
      // 认不出账号就记到无名文件，看板有具名记录时会忽略它
      const out = account ? `${DATA}/claude-${account.replace(/[^\w.@+-]/g, '_')}.json` : `${DATA}/claude.json`
      const observedAt = new Date(await $.clock.now()).toISOString()
      const windows: Window[] = limits.map(limit => ({
        id: IDS[limit.kind]!,
        usedPercent: limit.percentUsed,
        resetsAt: limit.resetsAt ?? null,
        observedAt,
      }))
      // 窗口重置后引擎会暂时不报它，保留旧记录，由看板推算为已恢复
      const kept = parse(await $.fs.read(out).catch(() => '')).filter(old => !windows.some(w => w.id === old.id))
      await $.fs.write(out, JSON.stringify({ account: account || null, observedAt, windows: [...windows, ...kept] }, null, 2))
    }
    return next(e)
  })
}
