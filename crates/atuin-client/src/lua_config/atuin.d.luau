-- Types for version 1 of Atuin's config files.

--- A thread, as of where it started.
type Thread = {
	--- The harness's name: `claude-code`, `codex`, `copilot`, `opencode`, `pi`, `omp`, `grok`,
	--- `amp`, `kiro`, `hermes`, or `unknown`.
	harness: string,
	--- The harness's own id for the thread.
	id: string,
	--- The directory the thread started in, if it named one.
	dir: string?,
	--- The directory of the nearest project's config file at or above `dir`, if there's one.
	workspace: string?,
}

--- Whether something goes up: for all of it, or for each one the function takes.
type Upload<T> = boolean | (T) -> boolean

--- What an `org` function is asked about.
type OrgContext = {
	--- The directory being looked up: one a thread ran in, or one a function sent the lookup to.
	dir: string,
}

--- The organization that owns a directory, by its slug, or `false` for none. A function returns
--- one of those, `nil` to leave it to the next file, or an absolute directory to take the org that
--- the projects' files at and above it set.
type Org = string | false | ((OrgContext) -> (string | false)?)

--- What a config file sets.
type AtuinConfig = {
	--- The organization that owns this project, by its slug, or `false` to share its threads with
	--- none.
	---
	--- Any members of this organization will receive all threads in this project. Non-members will
	--- not have any of their data uploaded.
	---
	--- A function decides for each directory. It may return an absolute directory instead, to take
	--- the org that the projects' files at and above that directory set. The lookup follows one
	--- directory, and never reaches your own file from there. When no file there decides, or the
	--- function returns the directory it's asked about, the next file decides, as it would after
	--- `nil`.
	---
	--- For example, a file can share each git worktree's threads as its main checkout's are,
	--- wherever the worktree is:
	---
	--- ```lua
	--- local git = require("@atuinsh/git")
	---
	--- atuin.config = {
	--- 	org = function(ctx)
	--- 		local repo = git.repo(ctx.dir)
	--- 		return repo and repo:main_worktree()
	--- 	end,
	--- }
	--- ```
	---
	--- `git.repo(dir)` is the checkout that holds the absolute `dir`, or `nil`. Its `main_worktree()`
	--- is the checkout a linked worktree was added from, or the checkout itself. `atuin config types
	--- DIR` writes the module's types for your editor.
	org: Org?,
	--- @deprecated v18.28.0 -- A project belongs to one organization, so set `org` to it. Atuin
	--- reads this as `org` set to the first of the list, or to `false` for an empty one.
	orgs: { string }?,
  --- Configure what you want to be uploaded.
	upload: {
		--- Upload threads to the Hub?
		threads: Upload<Thread>?,
		--- @deprecated v18.25.2 -- The Hub takes threads only, so this decides nothing.
		history: Upload<any>?,
	}?,
}

declare atuin: {
	--- The file's config:
	---
	--- ```lua
	--- -- atuin:version=1
	--- atuin.config = {
	--- 	org = "acme",
	--- }
	--- ```
	config: AtuinConfig,
}
