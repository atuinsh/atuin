import * as v from 'valibot'

import { Outcome } from './outcome'
import { Shares } from './shares'

const NoticeSchema = v.variant('action', [
  // `null` for a thread atuin hasn't captured.
  v.object({ action: v.literal('private'), outcome: Outcome.schema(v.nullable(Shares.schema)) }),
  v.object({
    action: v.literal('link'),
    outcome: Outcome.schema(v.object({ link: v.string(), isCopied: v.boolean() })),
  }),
])

/** The last action pressed in the shares pane, and how it went. */
export type Notice = v.InferOutput<typeof NoticeSchema>

const schema = v.object({
  notice: v.nullable(NoticeSchema),
  isConfirmingPrivate: v.boolean(),
  // What the pane searches the user's and their organizations' threads for, or null for no search.
  search: v.pipe(
    v.nullish(v.string(), null),
    v.transform(search => (search === '' ? null : search)),
  ),
  // When the person last asked for the search. Each ask is a search of its own, so asking again
  // searches afresh where an earlier answer for the same words would show.
  searchedAt: v.nullish(v.number(), null),
})

/** What the shares pane shows besides the report: the last action's outcome, and its search. */
export type SharesPane = v.InferOutput<typeof schema>

export const SharesPane = { schema }
