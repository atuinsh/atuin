import * as v from 'valibot'

import { Title } from './title'

// A row of `list_recent_threads`, or a hit of `search_threads`, as the Octavo MCP server answers
// it. The server leaves out what a thread lacks, so one schema reads the answer and the store.
// The server names who wrote a thread `author`, where it once said `owner`. It gives a `share_id`
// only for a thread read through a share, and reads one of an organization's by its `thread_id`.
const schema = v.pipe(
  v.object({
    share_id: v.nullish(v.string(), null),
    thread_id: v.string(),
    author: v.nullish(v.string()),
    owner: v.nullish(v.string()),
    // The agent and the start tell one of the user's threads on Octavo and on their machines together.
    harness: v.nullish(v.string(), null),
    started_at: v.nullish(v.string(), null),
    title: v.nullish(v.string()),
    preview: v.nullish(v.string()),
    cwd: v.nullish(v.string(), ''),
    git_branch: v.nullish(v.string(), null),
    last_active_at: v.nullish(v.string(), ''),
  }),
  // A copy of a conversation in another agent may have no title of its own, but it opens with the same text.
  v.transform(({ preview, author, ...row }) => ({
    ...row,
    owner: author ?? row.owner ?? 'someone',
    title: Title.of(row.title, preview),
    opening: Title.opening(preview),
    isCarriedOver: Title.isCarriedOver(preview),
  })),
)

/** A teammate's thread shared with one of the user's organizations. */
export type TeamThread = v.InferOutput<typeof schema>

export const TeamThread = {
  schema,

  /** The id that `get_thread` reads `thread` by, named as its argument is: `thread_id 01a2…`. */
  ids: (thread: TeamThread): string =>
    Object.entries(TeamThread.address(thread)).flat().join(' '),

  /** Where `get_thread` reads `thread`: at its share, or with none, at the thread itself. */
  address: ({ share_id: share, thread_id: id }: TeamThread): { share_id: string } | { thread_id: string } =>
    share === null ? { thread_id: id } : { share_id: share },

  /** The threads that are not `username`'s, each once, the most recently active first. */
  others: (threads: readonly TeamThread[], username: string | null): TeamThread[] => {
    const theirs = threads.filter(thread => thread.owner !== username)
    const unique = [...new Map(theirs.map(thread => [thread.thread_id, thread])).values()]
    return unique.sort((a, b) => b.last_active_at.localeCompare(a.last_active_at))
  },
}
