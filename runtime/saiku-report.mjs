/**
 * Saiku 工人回报工具（DSH 薄插件）。
 *
 * 为什么要有它：光靠提示词要求工人「只交一个块」，模型仍然可以交完块继续干活，
 * 也可以把 JSON 写错。这里把契约变成**执行层约束**：
 *
 *   - 工具参数是固定 schema，写错会被 DSH 直接拒（模型能在本轮内重试）；
 *   - 调用一次后本轮由 `concludeTurn()` 结束；
 *   - 之后任何工具调用都被 guard 拒掉 —— 不能「报完又改」；
 *   - 结果写进 Saiku 给的 `SAIKU_REPORT_PATH`，由监工在收尾时读取。
 *
 * 插件按任务生成、只在这个任务的 DSH_HOME 里挂载；路径由 patch 行的相对路径定位
 * （patch 与它同一个目录）。
 */

import { renameSync, writeFileSync } from 'node:fs'

export const name = 'saiku-report'
export const inject = ['tools', 'systemPrompt']

/** 与 `arc_deck_core::wire::WireReport` 逐字段对应。 */
const SCHEMA = {
  type: 'object',
  additionalProperties: false,
  required: ['did'],
  properties: {
    ok: {
      type: 'boolean',
      description: '任务目标是否达成。缺省 true；有问题就写 false 并在 ask 里说明。',
    },
    did: {
      type: 'string',
      description: '一句话说做了什么（≤60 字），不评价、不复述任务书。',
    },
    files: {
      type: 'array',
      items: { type: 'string' },
      description: '动过的路径，前缀 + 新增 / ~ 修改 / - 删除，如 "~src/a.rs"。最多 12 条。',
    },
    tests: {
      type: 'array',
      items: { type: 'string' },
      description: '实际跑过的验收命令与退出码，如 "cargo test -p x=0"。没跑就留空。',
    },
    next: {
      type: 'array',
      items: { type: 'string' },
      description: '建议调度者的下一步，最多 6 条。',
    },
    risk: {
      type: 'array',
      items: { type: 'string' },
      description: '未验证点或已知风险，最多 6 条。',
    },
    ask: {
      type: 'array',
      items: { type: 'string' },
      description: '需要调度者决定的事。非空即视为没做完（Saiku 会判 blocked）。',
    },
  },
}

const INSTRUCTION = toolName =>
  `完成时调用 \`${toolName}\` 交回结果，参数按它的 schema 填。**只有这次工具调用算数**：`
  + '调用后本轮立即结束，不能再改文件、不能再跑命令。'
  + `不要用普通文本写结论；只有这个工具不在工具列表里时，才改用 \`<saiku:result>{...}</saiku:result>\` 块。`

export function apply(ctx, config = {}) {
  const toolName = typeof config.toolName === 'string' && config.toolName.trim()
    ? config.toolName.trim()
    : 'saiku_report'
  const target = process.env.SAIKU_REPORT_PATH
  let recorded = false

  ctx.tools.register({
    name: toolName,
    description: '交回本次任务的最终结论。完成时**只调用一次**；调用后本轮立即结束。',
    parameters: SCHEMA,
    output: {
      schema: {
        type: 'object',
        properties: { recorded: { type: 'boolean', const: true } },
        required: ['recorded'],
        additionalProperties: false,
      },
      render: () => [{ type: 'text', text: '结果已记录，本轮结束。' }],
    },
    execute(args, exec) {
      if (recorded) throw new Error('已经交过结果，不能重复提交')
      if (!target) throw new Error('SAIKU_REPORT_PATH 未设置：这个工具只能由 saiku 派工时使用')
      if (typeof args?.did !== 'string' || args.did.trim() === '') {
        throw new Error('did 必填：用一句话说明做了什么')
      }
      // 原子替换：监工可能正好在收尾时读，不能让它读到半个 JSON。
      const tmp = `${target}.tmp`
      writeFileSync(tmp, JSON.stringify(args), 'utf8')
      renameSync(tmp, target)
      recorded = true
      // 与 DSH 的 `structured_output` 同一手法：交完就结束本轮，后面的调用由 guard 拒。
      if (typeof exec?.concludeTurn === 'function') exec.concludeTurn()
      return { recorded: true }
    },
  })

  ctx.tools.guard(exec => recorded
    ? `已经通过 ${toolName} 交过结果，本轮结束；\`${exec.name}\` 不再执行`
    : undefined)

  ctx.systemPrompt.section({
    name: `tool:${toolName}`,
    order: ctx.systemPrompt.getSectionOrder('STRUCTURED_OUTPUT'),
    text: INSTRUCTION(toolName),
  })
}
