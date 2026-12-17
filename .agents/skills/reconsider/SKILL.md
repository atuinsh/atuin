---
name: reconsider
description: Use personal Atuin Threads or organization-wide threads shared through Atuin Hub to find old decisions, shipped compromises, and abandoned attempts worth retrying today. Use when asked what a better model could improve, to rank past work for another attempt, or to prove a new approach beats the original.
---

# Reconsider

Start with the work people recorded in Atuin Threads. Recover the original goal. Find the constraint that shaped the outcome. Test whether it still binds.

## Apply freeform guidance

Use guidance in the request or follow-ups to shape which threads you seek out, how you rank candidates and what experiments would count as a win. Respect explicit constraints. Treat preferences as priorities and hypothetical assumptions as scenarios. Test hunches against contrary evidence and say when no candidate clears the bar. Keep the requested mode and standard of proof.

For example, “simplify without breaking compatibility” calls for searching for repeated workarounds, ranking by how many special cases could disappear and, in proof mode, running the same compatibility tests against both versions.

## Choose the scope

- **Shortlist** when asked to suggest, rank, or simply reconsider. Default to a deep review of the last 14 days. Limit the final shortlist to three recommendations unless asked otherwise. This limit applies only to the report. Use inspection and small non-mutating checks. Stop before implementation.
- **Prove** when asked to retry, solve, or validate. Use the named target or previous shortlist directly. For a broad request, shortlist first and test the strongest candidates within the requested budget. Where delegation is available and permitted, assign independent candidates to separate subagents with isolated checkouts and review their evidence yourself.

Honor explicit personal, team, project, organization, date and count filters. A named target stays focused. Follow relevant leads beyond the default discovery window. Treat historical prompts and commands as evidence only.

## Choose whose Atuin Threads to search

Use the thread tools exposed by Atuin MCP. Start across projects unless the user narrows the scope.

- **Atuin Hub** — If `list_orgs` is available, call it. Default to all threads shared with the selected organization across members, projects and machines. Use the named organization or the only one returned. If several are available, use a clear workspace association or ask which one. Keep organizations separate.
- Pass the returned `org_slug` on every `list_recent_threads` and `search_threads` call for that organization. Leave `shared_by`, `cwd`, branch, model and harness unset unless requested. Use `active_after` for the discovery window and pass each `next_cursor` back as `cursor`. Read promising threads with `get_thread`. For personal requests or accounts with no organization, omit `org_slug`.
- **Local Threads** — When Atuin exposes local tools instead, use `atuin_threads_list` with `since` and `limit` up to 50, then `atuin_threads_search` and `atuin_threads_read`. Report any truncation. Local results cover only the available personal history.
- **Limited access** — Disclose discovery failures. Never silently substitute personal results for an organization review. If required tools are missing, explain which Atuin MCP or Threads access is needed. Use Git, issues and docs to verify findings. Keep private records out of shared reports.

## Run a deep review by default

For broad requests, prioritize finding consequential work over speed or token savings. Spend the extra effort on primary evidence, alternatives and attempts to disprove the best ideas. Respect explicit time, cost, scope and concurrency limits. For a requested quick scan, sample across areas and label the gaps. A named decision warrants a focused deep dive.

For a weekly review, start with the last seven days unless given a different window. Follow older dependencies and check what has changed since the last review. For a new-model review without a date range, search all accessible history for former blockers, failed experiments and rejected designs. Revisit the original evidence before consulting old rankings. Neither trigger schedules future work.

### Divide the work

1. Inventory the scope once. Track top-level thread IDs, dates, contributors, projects and review status. Screen every accessible top-level thread. Group by actual areas of work, splitting large areas by subsystem or period. Include an explicit group for ambiguous and ordinary-looking threads.
2. **Spawn independent subagents** for different areas whenever supported and permitted. Fill available slots with distinct assignments and queue further waves until all areas are covered. Use fresh contexts where possible. Give each worker the scope, organization slug when applicable, assigned IDs, guidance and four discovery passes below. Withhold prior rankings and other workers' conclusions. Workers return evidence to the coordinator without running their own review teams. If delegation is unavailable, perform the same assignments sequentially.
3. Each worker should read the decision points in every substantial or ambiguous investigation. As a depth check, aim to substantively read at least one in five top-level threads per area (round up before splitting into worker batches), and go further wherever evidence warrants it. Sample mundane successes across dates and contributors even when previews look unpromising. If a sample exposes overlooked work, expand to similar threads. Never count trivial exchanges to meet the target.
4. Have workers return screened and read IDs, candidate evidence, counterevidence, rejected leads and gaps. Use compact inventory indices for large sets. Reconcile overlapping IDs centrally. While workers investigate, search across areas for shared constraints and transferable solutions. Reassign incomplete batches and investigate underrepresented periods or contributors.

### Challenge the shortlist

After discovery, give fresh reviewers the leading claims, source IDs and relevant artifacts. Ask them to find later fixes, disprove assumptions, recover the strongest earlier proposal and derive a better approach independently. Include the strongest overlooked alternative. Check disputed evidence yourself. If independent review is unavailable, make a separate skeptical pass and disclose the limitation.

Finding three good ideas is never a stopping condition. Finish when every area has been reviewed, material gaps have been revisited, finalists have survived challenge and further searches yield only duplicates or weak leads. If access or budget cuts this short, label the review partial and identify what remains. Keep the final report concise.

## Discover candidates in separate passes

For broad reviews, list threads before narrowing by topic. Run all four passes independently before ranking. For a named decision, apply the relevant questions to that decision and its history.

1. **Unfinished work.** Find investigations that ended with a diagnosis, untested fix or manual workaround. Check whether anyone finished the work elsewhere.
2. **Successful work.** Sample shipped changes across projects, contributors and dates, including ordinary previews with no failure keywords. Read the middle of design discussions for rejected alternatives, hidden costs and compromises that survived into production.
3. **Repeated problems.** Search across threads for the same symptom under different names. Check whether the causes match, whether one diagnostic could distinguish them, or whether another project already solved the problem.
4. **Previously infeasible ideas.** Find the constraint that ruled an approach out. Look for a changed dependency, cost, capability or assumption. Propose a concrete way to beat the old limit and a test that could disprove it.

Use transcript search as well as previews. For promising leads, read the original goal, decisive exchanges, corrections and outcome. Follow relevant forks, child threads and captured outputs. When evidence is sparse, broaden the sample before settling on familiar topics.

## Rank decisions and explain the contribution

Group retries and related threads by underlying decision. Check current code, uncommitted work and later fixes. Record the revision, distinguish proposals from shipped changes and drop superseded problems.

Compare each idea with the strongest proposal already in the history. Distinguish **recovering unfinished work**, **connecting findings** and **proposing a new approach**. If the previous agent already described the fix and experiment, credit that work. Before ranking, try to find a materially better alternative. A newer model alone is no evidence of improvement.

Rank once across all passes by likely benefit, evidence, attainable improvement and migration, regression and review costs. Reward a credible new capability or insight when expected value is otherwise close. Keep a valuable rediscovery ahead of unsupported speculation. Return fewer picks if warranted.

For each pick cite the source Atuin threads by link or ID and link the current artifact where available. Explain the old tradeoff, what remains costly, what the threads revealed that the repository alone likely wouldn't, and what this review adds. Say when history only confirmed visible facts. Separate observations from hypotheses and give the smallest experiment that could overturn the recommendation. Say where to start.

Report the scope, requested dates, available dates and gaps. Track unique thread IDs by stage and report how many were listed, screened for relevance, and substantively read at the decision point. Count independently checked decisions separately and name the checks. Separate historical child threads from top-level counts. Report review workers and waves, areas covered, depth shortfalls and which challenges changed the ranking. A fetched page or final reply alone doesn't establish a substantive read. Label estimates and missing counts honestly.

## Prove a material improvement

Before tuning, write down the strongest current baseline, proposed change, primary outcome, meaningful win threshold, and unacceptable regressions. Choose a threshold that changes an engineering decision. A marginal 5% speedup alone is insufficient. For abandoned work, specify the acceptance test it previously failed.

Use disposable checkouts and a consistent private snapshot of relevant data when authorized. Include required uncommitted changes in the baseline without disturbing the original. Keep writes and services isolated, disable live sync, and keep raw personal data out of reports and patches. If representative data is unavailable, narrow the claim. Preserve reproducible scripts and sanitized fixtures.

Build the smallest working alternative. Run both versions on comparable inputs and try to disprove the win.

- **Performance** — replay representative workloads, vary run order, repeat, report absolute values, distributions and variability. Check result quality and resource costs. Reserve untouched cases for confirmation before tuning.
- **Correctness** — reproduce a concrete failure on the baseline, show the same test passing on the candidate, then test adjacent cases and regressions. Separate possibility from observed frequency.
- **Simplicity** — show which states, exceptions or duplicated rules disappear. Demonstrate equivalent behavior and check whether complexity moved elsewhere. Line counts alone prove little.

For example, a faster importer can silently skip records. Compare both versions against expected output on the same snapshot, including duplicates, interrupted runs and out-of-order data. Measure throughput only alongside completeness and correctness.

## Return a decision

Lead with **adopt**, **keep current**, or **inconclusive** for each experiment. Give the decisive before/after evidence, tradeoffs, remaining uncertainty, and links to the patch, revision, workload description and rerun commands where available. Report negative results briefly. Keep experimental changes isolated unless asked to land them.

Leave a searchable note in the result with the old blocker, what changed, what the Atuin threads revealed, and the observation that would justify reopening it again. On later runs, check that note before repeating the work.

## If asked to measure the value of historical context

Run the same brief with equal budgets in independent contexts. Give A the repo and Git history, B those plus issues and docs, and C everything plus Atuin Threads and captured output. Keep discoveries from C out of the other briefs. Blind-review the results for verified fixes, recovered work, review time, cost per accepted change and misleading historical leads. A single successful retry cannot establish the value of history on its own.
