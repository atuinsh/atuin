// A line that marks the text rather than says something. For example, a carry-over note such as
// `[the conversation before this is too long to carry over: ...]`, or a tag such as `<pasted_content id="1">`.
const MARKER = /^(\[.*\]|<\/?[\w-]+(\s[^>]*)?>)$/u

// Text the person pasted, such as a terminal's output. A prompt that starts with a paste is titled
// by what the person wrote after it.
const PASTED = /<pasted_content[^>]*>[\s\S]*?(<\/pasted_content[^>]*>|$)/gu

// How atuin starts a copy of a conversation that was too long to carry over into another agent whole.
const CARRY_OVER = '[the conversation before this is too long to carry over'

/** The first line of `text` that says something, or '' when none does. */
const firstLine = (text: string): string =>
  text
    .split('\n')
    .map(line => line.trim())
    .find(line => line !== '' && !MARKER.test(line)) ?? ''

/** The line a thread is known by. */
export const Title = {
  /** A thread's title, or with none, the first line of its prompt that says something. */
  of: (title: string | null | undefined, preview: string | null | undefined): string => {
    if (title !== null && title !== undefined && title.trim() !== '') return title.trim()
    return Title.prompt(preview) || 'Untitled thread'
  },

  /** The first line of a prompt that says something, past what was pasted into it when anything else does. */
  prompt: (preview: string | null | undefined): string =>
    firstLine((preview ?? '').replace(PASTED, '')) || firstLine(preview ?? ''),

  /** Whether a prompt is atuin's start of a copy, carried over from a conversation in another agent. */
  isCarriedOver: (preview: string | null | undefined): boolean => (preview ?? '').trimStart().startsWith(CARRY_OVER),

  /** A prompt's text on one line, without atuin's marker lines. Every copy of a conversation opens with it. */
  opening: (preview: string | null | undefined): string =>
    (preview ?? '')
      .split('\n')
      .map(line => line.trim())
      .filter(line => line !== '' && !MARKER.test(line))
      .join(' ')
      .replace(/\s+/gu, ' '),

  /** `title` cut to `chars`, so that it sits on one line of a narrow pane. */
  clipped: (title: string, chars: number): string => (title.length <= chars ? title : `${title.slice(0, chars - 1)}…`),
}
