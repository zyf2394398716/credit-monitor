import type { Register } from 'claude-code'

const OUT = 'E:/AI/credit-monitor/data/claude.json'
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
  // 引擎在每轮回复后推送的数字，插件不发任何请求
  on('session.measure', async ($, e, next) => {
    const limits = e.rateLimits.filter(limit => IDS[limit.kind])
    if (limits.length > 0) {
      const observedAt = new Date(await $.clock.now()).toISOString()
      const windows: Window[] = limits.map(limit => ({
        id: IDS[limit.kind]!,
        usedPercent: limit.percentUsed,
        resetsAt: limit.resetsAt ?? null,
        observedAt,
      }))
      // 窗口重置后引擎会暂时不报它，保留旧记录，由看板推算为已恢复
      const kept = parse(await $.fs.read(OUT).catch(() => '')).filter(old => !windows.some(w => w.id === old.id))
      await $.fs.write(OUT, JSON.stringify({ observedAt, windows: [...windows, ...kept] }, null, 2))
    }
    return next(e)
  })
}
