-- Types for `@atuinsh/git`, which tells an atuin config file what git checkout a directory is in.
-- Atuin provides the module itself, so this file only declares it for an editor.

--- A git checkout.
export type Repo = {
	--- The checkout's top directory.
	root: (self: Repo) -> string,
	--- The top directory of the repository's main worktree: the checkout a linked worktree was
	--- added from, or `root()` for any other checkout.
	main_worktree: (self: Repo) -> string,
}

--- What git checkout a directory is in, such as for an `org` function to find the main checkout of
--- a linked worktree.
local git = {}

--- The checkout that holds `dir`, or `nil` if none does. `dir` is absolute, such as an `org`
--- function's `ctx.dir`, and needn't exist.
function git.repo(dir: string): Repo?
	return nil
end

return git
