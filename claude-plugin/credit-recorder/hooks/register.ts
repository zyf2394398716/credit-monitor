import { atom, read, update } from 'claude-code'
import type { EngineInterface, Register } from 'claude-code'

const DATA = 'E:/AI/credit-monitor/data'
const ASK = 'claude-ask'
const email = atom({ plugin: 'credit-recorder', key: 'email' } as const, '')
const IDS: Record<string, string> = { five_hour: 'five_hour', seven_day: 'weekly' }

type Limit = { id: string; usedPercent: number; resetsAt: string | null }
type Window = Limit & { observedAt: string }

const parse = (text: string): Window[] => {
  try {
    return JSON.parse(text).windows ?? []
  } catch {
    return []
  }
}

// 认不出账号就记到无名文件，看板有具名记录时会忽略它
const fileOf = (account: string) => (account ? `claude-${account.replace(/[^\w.@+-]/g, '_')}.json` : 'claude.json')

const record = async ($: EngineInterface, limits: Limit[]) => {
  if (limits.length === 0) return
  const account = await read($, email)
  const out = `${DATA}/${fileOf(account)}`
  const observedAt = new Date(await $.clock.now()).toISOString()
  const windows: Window[] = limits.map(limit => ({ ...limit, observedAt }))
  // 窗口重置后引擎会暂时不报它，保留旧记录，由看板推算为已恢复
  const kept = parse(await $.fs.read(out).catch(() => '')).filter(old => !windows.some(w => w.id === old.id))
  await $.fs.write(out, JSON.stringify({ account: account || null, observedAt, windows: [...windows, ...kept] }, null, 2))
}

// 桌面版额度卡片用的数字
const parseUsage = (text: string): Limit[] => {
  const { plan } = JSON.parse(text)
  if (plan?.status !== 'ok') return []
  return (plan.windows as { label: string; percentUsed: number; resetsAt?: string }[]).flatMap(w => {
    const id = /^5-hour/i.test(w.label) ? 'five_hour' : /^weekly.*all models/i.test(w.label) ? 'weekly' : ''
    return id ? [{ id, usedPercent: w.percentUsed, resetsAt: w.resetsAt ?? null }] : []
  })
}

// 看板想要最新数字时会留下 claude-ask，几个会话里只有一个会接下它
const answer = async ($: EngineInterface) => {
  const account = await read($, email)
  if (!account) return
  const files = await $.fs.list(DATA)
  if (!files.some(file => file.name === ASK)) return
  // 换过账号的话，还开着的旧会话不要回答
  const newest = files.filter(file => /^claude-.+\.json$/.test(file.name)).sort((a, b) => b.mtimeMs - a.mtimeMs)[0]
  if (newest && newest.name !== fileOf(account)) return
  const isMine = await $.fs.remove(`${DATA}/${ASK}`).then(() => true, () => false)
  if (!isMine) return
  const { content, isError } = await $.mcp.call('ccd_session_mgmt', 'get_usage')
  if (isError) return
  for (const block of content) if (block.type === 'text') await record($, parseUsage(String(block.text)))
}

export const register: Register = on => {
  on('session.start', async ($, e, next) => {
    $.clock.every(3000, () => answer($).catch(() => undefined))
    return next(e)
  })

  // 会话上下文里本来就带着当前账号的邮箱，用它区分账号，只写在本机
  on('prompt.context', async ($, e, next) => {
    const text = e.blocks.find(block => block.name === 'userEmail')?.text ?? ''
    const found = text.match(/[\w.+-]+@[\w-]+(?:\.[\w-]+)+/)?.[0] ?? ''
    if (found) await update($, email, () => found)
    return next(e)
  })

  // 引擎在每轮回复后推送的数字，这里不发任何请求
  on('session.measure', async ($, e, next) => {
    const limits = e.rateLimits.filter(limit => IDS[limit.kind])
    await record($, limits.map(limit => ({ id: IDS[limit.kind]!, usedPercent: limit.percentUsed, resetsAt: limit.resetsAt ?? null })))
    return next(e)
  })
}
