/**
 * Atuin plugin for opencode 2.
 *
 * Tracks shell commands executed by opencode in Atuin history with author
 * `opencode`. (opencode 1.x takes a plugin of another shape: `atuin hook
 * install opencode` installs the one for the opencode it finds.)
 * atuin:prompt-hook:begin
 *
 * It also adds recent desktop activity to each prompt that the user submits.
 * atuin:prompt-hook:end
 *
 * Install with:
 *   atuin setup --only --agent-history
 *
 * Then restart opencode.
 */

import { spawn } from "node:child_process";

const ATUIN_AUTHOR = "opencode";
// Replaced with atuin's absolute path at install: a harness started outside a shell doesn't have
// the shell's PATH.
const ATUIN = "atuin";
const ATUIN_TIMEOUT_MS = 10_000;
// atuin:prompt-hook:begin
// Each prompt waits for this long at most, so a stuck `atuin` can't hold up the prompt.
const PROMPT_CONTEXT_TIMEOUT_MS = 2_000;
// atuin:prompt-hook:end

const SHELL_TOOL = "shell";

// A command killed for running too long reports no exit code; record the
// conventional one.
const EXIT_TIMED_OUT = 124;

// A denied command never completes, so its proposal is never claimed and would
// sit in the map for the life of the session. Bound the map to cap that.
// Evicting the oldest can in principle drop a command still waiting at its
// permission prompt, which just goes unrecorded, but only a handful of calls
// are ever genuinely in flight at once.
const MAX_PROPOSED = 128;

interface Proposal {
	command: string;
	intent?: string;
	started?: Started;
}

interface Started {
	shell: ShellCreate;
	at: bigint;
}

interface AtuinResult {
	code: number | null;
	stdout: string;
}

// What opencode hands its tool hooks: the call (`id`) and its input, and after
// it ran, how it ended.
interface ToolCall {
	sessionID: string;
	tool: string;
	id: string;
	input: unknown;
	status?: "completed" | "error";
	result?: { content?: unknown[]; metadata?: { exit?: unknown; status?: unknown; timeout?: unknown } };
}

// What opencode hands `create.before`: the shell it is about to start. Its
// `cwd` is made absolute once the command is cleared to run.
interface ShellCreate {
	command: string;
	cwd: string;
}

// What opencode's event stream says of each event: its type, and for a new
// session (`session.created`), its id and directory.
interface OpencodeEvent {
	type: string;
	data?: unknown;
}

// atuin:prompt-hook:begin
// What opencode hands the session's `prompt` hook, as far as desktop context needs it.
interface SessionPrompt {
	readonly sessionID: string;
	readonly delivery: "steer" | "queue";
}

// The session API as desktop context uses it, which offers more than `Hooks` declares.
interface PromptSession {
	get(input: { sessionID: string }): Promise<{
		parentID?: string;
		location: { directory: string };
	}>;
	synthetic(input: {
		sessionID: string;
		text: string;
		delivery: "steer" | "queue";
		resume: boolean;
	}): Promise<unknown>;
}

// atuin:prompt-hook:end
interface Hooks {
	session: {
		get(input: { sessionID: string }): Promise<{ location: { directory: string } }>;
		hook(name: "prompt", fn: (event: {
			sessionID: string;
			prompt: { text: string };
		}) => Promise<void>): unknown;
	};
	event: {
		subscribe(): AsyncIterable<OpencodeEvent>;
	};
	tool: {
		hook(name: string, fn: (call: ToolCall) => void | Promise<void>): unknown;
	};
	shell: {
		hook(name: string, fn: (shell: ShellCreate) => void | Promise<void>): unknown;
	};
}

/**
 * Run Atuin, resolving rather than rejecting on every failure.
 *
 * Spawned without a shell: a recorded command is arbitrary text that has to
 * reach Atuin as a single argv entry unmangled.
 */
function atuin(args: string[], cwd: string, input?: string, timeout = ATUIN_TIMEOUT_MS): Promise<AtuinResult> {
	return new Promise((resolve) => {
		let child: ReturnType<typeof spawn>;
		try {
			const stdin = input === undefined ? "ignore" : "pipe";
			child = spawn(ATUIN, args, { cwd, stdio: [stdin, "pipe", "ignore"], windowsHide: true });
		} catch {
			resolve({ code: null, stdout: "" });
			return;
		}
		child.stdin?.on("error", () => {});
		child.stdin?.end(input);

		let stdout = "";
		let settled = false;
		const timer = setTimeout(() => child.kill("SIGKILL"), timeout);

		const settle = (result: AtuinResult) => {
			if (settled) return;
			settled = true;
			clearTimeout(timer);
			resolve(result);
		};

		child.stdout?.setEncoding("utf8");
		child.stdout?.on("data", (chunk: string) => {
			stdout += chunk;
		});
		child.on("error", () => settle({ code: null, stdout: "" }));
		child.on("close", (code) => settle({ code, stdout }));
	});
}

// Tells Atuin the session started in `cwd`, so who its thread will be shared
// with on Atuin Hub can be told before its first message.
async function sessionStarted(sessionId: string, cwd: string): Promise<void> {
	const event = { hook_event_name: "SessionStart", session_id: sessionId, cwd };
	await atuin(["hook", ATUIN_AUTHOR], cwd, JSON.stringify(event));
}

// atuin:prompt-hook:begin
// Asks Atuin for the desktop activity since the session's last prompt. Resolves
// to an empty string when Atuin has nothing to add, fails, or takes longer than
// PROMPT_CONTEXT_TIMEOUT_MS, and never rejects.
function promptContext(sessionId: string, cwd: string): Promise<string> {
	return new Promise((resolve) => {
		let timer: ReturnType<typeof setTimeout> | undefined;
		const settle = (text: string) => {
			clearTimeout(timer);
			resolve(text);
		};
		try {
			let output = "";
			const child = spawn(ATUIN, ["hook", ATUIN_AUTHOR], {
				cwd,
				stdio: ["pipe", "pipe", "ignore"],
				windowsHide: true,
			});
			// Settles before the kill because a child that left the pipe to a
			// grandchild closes only once the grandchild exits.
			timer = setTimeout(() => {
				settle("");
				child.kill("SIGKILL");
			}, PROMPT_CONTEXT_TIMEOUT_MS);
			child.stdout?.setEncoding("utf8");
			child.stdout?.on("data", (chunk: string) => {
				output += chunk;
			});
			child.stdout?.on("error", () => {});
			child.on("error", () => settle(""));
			child.on("close", (code) => settle(code === 0 ? output.trim() : ""));
			child.stdin?.on("error", () => {});
			child.stdin?.end(
				JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: sessionId, cwd }),
			);
		} catch {
			// Ignore Atuin failures so the prompt is never blocked.
			settle("");
		}
	});
}

// Adds the desktop activity since the session's last prompt to the session as a
// hidden message ahead of the prompt. Subagent sessions get nothing.
async function addPromptContext(sessions: PromptSession, event: SessionPrompt): Promise<void> {
	const session = await sessions.get({ sessionID: event.sessionID });
	if (session.parentID) return;

	const text = await promptContext(event.sessionID, session.location.directory);
	if (text.length === 0) return;

	await sessions.synthetic({
		sessionID: event.sessionID,
		text,
		delivery: event.delivery,
		resume: false,
	});
}

// atuin:prompt-hook:end
// Only poll tools for sessions where the prompt hook returned an opt-in response.
const interruptSessions = new Set<string>();

// Prompts stay on stdin. The daemon judges in the background, so a later
// prompt or tool completion can pick up a result without waiting for a model.
async function interrupt(sessionID: string, cwd: string, prompt?: string) {
	if (!sessionID || process.env.ATUIN_INTERRUPT_EVALUATOR === "1") return;
	if (prompt === undefined && !interruptSessions.has(sessionID)) return;
	const event = {
		hook_event_name: prompt === undefined ? "PreToolUse" : "UserPromptSubmit",
		session_id: sessionID,
		cwd,
		prompt,
	};
	const result = await atuin(["hook", ATUIN_AUTHOR], cwd, JSON.stringify(event), 500);
	if (result.code !== 0) return;
	if (!result.stdout.trim()) {
		interruptSessions.delete(sessionID);
		return;
	}
	if (prompt !== undefined) {
		interruptSessions.delete(sessionID);
		if (interruptSessions.size >= MAX_PROPOSED) {
			const oldest = interruptSessions.values().next().value;
			if (oldest !== undefined) interruptSessions.delete(oldest);
		}
		interruptSessions.add(sessionID);
	}
	const context = JSON.parse(result.stdout)?.hookSpecificOutput?.additionalContext;
	if (typeof context === "string" && context.length > 0) return context;
}

async function startHistory(
	cwd: string,
	proposal: Proposal,
): Promise<string | undefined> {
	const args = [
		"history",
		"start",
		"--author",
		ATUIN_AUTHOR,
		"--author-kind",
		"agent",
	];
	if (proposal.intent) args.push("--intent", proposal.intent);
	args.push("--", proposal.command);

	const result = await atuin(args, cwd);
	if (result.code !== 0) return undefined;

	const historyId = result.stdout.trim();
	return historyId.length > 0 ? historyId : undefined;
}

// A rejected hook aborts opencode's tool call and discards the command's
// output. A missing history entry is always the better failure.
async function swallowFailures(work: () => void | Promise<void>): Promise<void> {
	try {
		await work();
	} catch {
		// Deliberately ignored.
	}
}

// The exit code a command that completed ended with: the shell tool completes
// a command whatever its exit code, and one it killed for running too long has
// none.
function exitCodeOf(call: ToolCall): number {
	const metadata = call.result?.metadata;
	if (typeof metadata?.exit === "number") return metadata.exit;
	if (metadata?.timeout === true) return EXIT_TIMED_OUT;
	return 1;
}

// opencode's hooks before a shell runs (`execute.before`, `create.before`) both
// come before the permission check, and none comes between that check and the
// command starting, so a command is recorded once it has ended: started then,
// and ended with the time since its shell was created. That time includes any
// wait at the permission prompt, and the entry's timestamp is when the command
// ended. A command that was denied ends the call in an error and is not
// recorded; so does one the user cancels, which is not recorded either. One
// left running in the background (`status: "running"`) has not ended, and is
// not recorded.
function setup(ctx: Hooks) {
	void followSessions(ctx);

	// atuin:prompt-hook:begin
	// A rejected prompt hook fails the user's prompt. opencode hands the hook, and offers the
	// session API, with more than `Hooks` declares.
	ctx.session.hook("prompt", (event) =>
		swallowFailures(() =>
			addPromptContext(
				ctx.session as unknown as PromptSession,
				event as unknown as SessionPrompt,
			),
		),
	);

	// atuin:prompt-hook:end
	ctx.session.hook("prompt", ({ sessionID, prompt }) =>
		swallowFailures(async () => {
			if (!prompt.text?.trim()) return;
			const { location } = await ctx.session.get({ sessionID });
			const context = await interrupt(sessionID, location.directory, prompt.text);
			if (context) prompt.text += "\n\n" + context;
		}),
	);

	ctx.tool.hook("execute.after", (call) =>
		swallowFailures(async () => {
			if (!interruptSessions.has(call.sessionID) || call.status !== "completed" || !Array.isArray(call.result?.content)) return;
			const { location } = await ctx.session.get({ sessionID: call.sessionID });
			const context = await interrupt(call.sessionID, location.directory);
			if (context) call.result.content.push({ type: "text", text: context });
		}),
	);

	// Commands proposed, keyed by tool call ID.
	const proposed = new Map<string, Proposal>();

	ctx.tool.hook("execute.before", (call) =>
		swallowFailures(() => {
			if (call.tool !== SHELL_TOOL) return;
			const { command, description } = (call.input ?? {}) as {
				command?: unknown;
				description?: unknown;
			};
			if (typeof command !== "string" || command.length === 0) return;
			if (proposed.size >= MAX_PROPOSED) {
				const oldest = proposed.keys().next().value;
				if (oldest !== undefined) proposed.delete(oldest);
			}
			proposed.set(call.id, {
				command,
				intent:
					typeof description === "string" && description.length > 0
						? description
						: undefined,
			});
		}),
	);

	// Carries no call ID: it goes to the oldest proposal of the same command
	// whose shell has not been created yet.
	ctx.shell.hook("create.before", (shell) =>
		swallowFailures(() => {
			for (const proposal of proposed.values()) {
				if (proposal.started || proposal.command !== shell.command) continue;
				proposal.started = { shell, at: process.hrtime.bigint() };
				return;
			}
		}),
	);

	ctx.tool.hook("execute.after", (call) =>
		swallowFailures(async () => {
			if (call.tool !== SHELL_TOOL) return;
			const proposal = proposed.get(call.id);
			proposed.delete(call.id);
			if (!proposal?.started || call.status !== "completed") return;
			if (call.result?.metadata?.status === "running") return;

			const { shell, at } = proposal.started;
			const duration = process.hrtime.bigint() - at;
			const historyId = await startHistory(shell.cwd, proposal);
			if (!historyId) return;
			await atuin(
				[
					"history",
					"end",
					historyId,
					"--exit",
					String(exitCodeOf(call)),
					"--duration",
					String(duration),
				],
				shell.cwd,
			);
		}),
	);
}

// Tells Atuin of each session opencode starts, for as long as opencode runs.
async function followSessions(ctx: Hooks) {
	try {
		for await (const event of ctx.event.subscribe()) {
			if (event.type !== "session.created") continue;
			const data = event.data as
				| { sessionID?: unknown; location?: { directory?: unknown } }
				| undefined;
			const directory = data?.location?.directory;
			if (typeof data?.sessionID !== "string" || typeof directory !== "string") continue;
			await sessionStarted(data.sessionID, directory);
		}
	} catch {
		// Ignore failures so opencode is never disturbed.
	}
}

// opencode 2 loads a plugin's default export: its `id` and `setup`.
export default { id: "atuin", setup };
