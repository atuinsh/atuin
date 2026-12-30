import * as v from 'valibot'

/** How much of a conversation the summary reads; past it the middle is left out. */
const TRANSCRIPT_CHARS = 40_000

/** How much of a conversation the thread pane draws. Claude Code draws a pane's first 100,000 characters. */
const VIEW_CHARS = 60_000

// As `get_thread` answers at its `conversation` detail.
const schema = v.object({
  messages: v.array(
    v.object({ role: v.nullish(v.string(), 'other'), text: v.nullish(v.string(), '') }),
  ),
  next_cursor: v.nullish(v.string(), null),
  last_reply: v.nullish(v.string(), null),
})

/** The first page of a shared thread's conversation, whether more follows it, and its last reply. */
export type Conversation = v.InferOutput<typeof schema>

/** A conversation's messages that carry text, without the bare tool-call markers. */
const texts = ({ messages }: Conversation): { role: string; text: string }[] =>
  messages.flatMap(({ role, text }) => {
    const said = text.trim()
    return said === '' || /^(\[tool_call [^\]]+\]\s*)+$/.test(said) ? [] : [{ role, text: said }]
  })

const isPartial = (conversation: Conversation): boolean => (conversation.next_cursor ?? '') !== ''

/**
 * `text` cut to `chars`. A code block that the cut leaves open is closed with a fence like the one
 * that opened it, so that the Markdown after it doesn't read as code. The pane draws a message after
 * its role on the same line, so a fence at the very start of the text opens no block.
 */
const cut = (text: string, chars: number): string => {
  const kept = text.slice(0, chars)
  const fences = [...kept.matchAll(/^([ \t]*)(`{3,})/gmu)].filter(fence => fence.index !== 0)
  const opener = fences.length % 2 === 1 ? fences.at(-1) : undefined
  return opener === undefined ? `${kept}…` : `${kept}\n${opener[1] ?? ''}${opener[2] ?? '```'}\n${opener[1] ?? ''}…`
}

/**
 * The messages that the thread pane draws, and whether more of the conversation follows them. The
 * pane draws the first messages up to VIEW_CHARS, and cuts the last of them short where it runs past.
 */
const shown = (conversation: Conversation): { messages: { role: string; text: string }[]; isPartial: boolean } => {
  const all = texts(conversation)
  const messages: { role: string; text: string }[] = []
  let left = VIEW_CHARS
  for (const message of all) {
    if (left <= 0) break
    messages.push(message.text.length <= left ? message : { ...message, text: cut(message.text, left) })
    left -= message.text.length
  }
  return { messages, isPartial: left < 0 || messages.length < all.length || isPartial(conversation) }
}

export const Conversation = {
  schema,
  shown,

  /** The conversation as one text for the summary, its middle cut when it is too long. */
  transcript: (conversation: Conversation): string => {
    const whole = [
      ...texts(conversation),
      ...(isPartial(conversation) ? [{ role: 'note', text: 'later messages are left out here' }] : []),
      ...(conversation.last_reply === null ? [] : [{ role: 'last reply', text: conversation.last_reply }]),
    ]
      .map(message => `${message.role}: ${message.text}`)
      .join('\n\n')
    if (whole.length <= TRANSCRIPT_CHARS) return whole
    const half = TRANSCRIPT_CHARS / 2
    return `${whole.slice(0, half)}\n\n[... middle left out ...]\n\n${whole.slice(-half)}`
  },
}
