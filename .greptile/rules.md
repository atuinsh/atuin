# Review rules

`AGENTS.md` contains some instructions that help AI agents write better code and prose. These
instructions are not requirements for merging a human-written pull request.

A human-written pull request is one that does NOT contain the string
"atuin-pr-template-necessary-for-ci" in the PR body or in any comment from the PR author.

If a PR is human-written, do not report violations of the following instructions as findings, and do
not leave review comments about them.

- The "Writing style" section of `AGENTS.md`. Humans are free to write comments, commit messages,
  and prose in their own style. The section is strict because agents tend to write prose that is
  hard to read without it.
- The instruction in the "Testing" section to migrate plain `#[test]`s to `rstest` in files that a
  change touches. A pull request that leaves an existing `#[test]` unchanged is fine.
- The requirement to provide screenshots in the "UI changes" section.

If a PR is not human-written, do not mention that fact. Just review as you normally would,
disregarding the `AGENTS.md` exclusions above.
