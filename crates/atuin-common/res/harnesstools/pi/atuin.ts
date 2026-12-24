/**
 * Atuin extension for pi.
 *
 * Tracks bash commands executed by pi in Atuin history with author `pi`.
 *
 * Install with:
 *   atuin setup --only --agent-history
 *
 * Then restart pi or run /reload.
 */

import { spawn } from "node:child_process";
import type { ExtensionAPI, ExtensionContext } from "@mariozechner/pi-coding-agent";

const ATUIN_AUTHOR = "pi";
// Replaced with atuin's absolute path at install: a harness started outside a shell doesn't have
// the shell's PATH.
const ATUIN = "atuin";
const ATUIN_TIMEOUT_MS = 10_000;
// atuin:prompt-hook:begin
// Each prompt waits for this long at most, so a stuck `atuin` can't hold up the turn.
const PROMPT_CONTEXT_TIMEOUT_MS = 2_000;
// atuin:prompt-hook:end

async function startHistory(
	pi: ExtensionAPI,
	cwd: string,
	command: string,
): Promise<string | undefined> {
	try {
		const result = await pi.exec(
			ATUIN,
			[
				"history",
				"start",
				"--author",
				ATUIN_AUTHOR,
				"--author-kind",
				"agent",
				"--",
				command,
			],
			{ cwd, timeout: ATUIN_TIMEOUT_MS },
		);

		if (result.code !== 0) return undefined;

		const id = result.stdout.trim();
		return id.length > 0 ? id : undefined;
	} catch {
		return undefined;
	}
}

async function endHistory(
	pi: ExtensionAPI,
	cwd: string,
	historyId: string,
	exitCode: number,
): Promise<void> {
	try {
		await pi.exec(
			ATUIN,
			["history", "end", historyId, "--exit", String(exitCode)],
			{ cwd, timeout: ATUIN_TIMEOUT_MS },
		);
	} catch {
		// Ignore Atuin failures so command execution is never blocked.
	}
}

// Tells Atuin the session started in `cwd`, so who its thread will be shared
// with on Atuin Hub can be told before its first message. `atuin hook` reads
// the event on stdin, which `pi.exec` can't write. Resolves once Atuin has
// heard it, so a status asked for next sees it, and never rejects.
function sessionStarted(sessionId: string, cwd: string): Promise<void> {
	return new Promise((resolve) => {
		try {
			const child = spawn(ATUIN, ["hook", ATUIN_AUTHOR], {
				cwd,
				stdio: ["pipe", "ignore", "ignore"],
				windowsHide: true,
			});
			const timer = setTimeout(() => child.kill("SIGKILL"), ATUIN_TIMEOUT_MS);
			const settle = () => {
				clearTimeout(timer);
				resolve();
			};
			child.on("error", settle);
			child.on("close", settle);
			child.stdin?.on("error", () => {});
			child.stdin?.end(
				JSON.stringify({ hook_event_name: "SessionStart", session_id: sessionId, cwd }),
			);
		} catch {
			// Ignore Atuin failures so the session is never blocked.
			resolve();
		}
	});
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
			timer = setTimeout(() => {
				child.kill("SIGKILL");
				settle("");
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

// atuin:prompt-hook:end
// pi's bash tool reports failures by appending a status line to the result
// text rather than exposing a numeric exit code, so recover it from there.
// omp's keeps them in its details too, and brackets the status lines.
function exitCodeFromResult(result: unknown, isError: boolean): number {
	if (!isError) return 0;

	const details = (result as { details?: { exitCode?: unknown; timedOut?: unknown } } | undefined)
		?.details;
	if (details?.timedOut === true) return 124;
	if (typeof details?.exitCode === "number") return details.exitCode;

	const content = (result as { content?: unknown } | undefined)?.content;
	const text = Array.isArray(content)
		? content
				.map((part) => {
					const t = (part as { text?: unknown } | undefined)?.text;
					return typeof t === "string" ? t : "";
				})
				.join("\n")
		: "";

	const exited = text.match(/Command exited with code (\d+)\s*$/);
	if (exited) return Number(exited[1]);
	if (/Command aborted\]?\s*$/.test(text) || text.startsWith("[Command cancelled]")) return 130;
	if (/Command timed out( after \S+ seconds)?\]?\s*$/.test(text)) return 124;
	return 1;
}

export default function atuinPiExtension(pi: ExtensionAPI) {
	// Atuin history IDs for in-flight bash tool calls, keyed by tool call ID.
	const pending = new Map<string, string>();

	pi.on("session_start", async (_event, ctx: ExtensionContext) => {
		await sessionStarted(ctx.sessionManager.getSessionId(), ctx.cwd);
	});

	// atuin:prompt-hook:begin
	// Only prompts that the user submits get context. Messages that an extension
	// sends to start a turn (`messageType` "custom") and steer or follow-up
	// prompts, which don't start a run, get none.
	pi.on("before_agent_start", async (event, ctx: ExtensionContext) => {
		if (event.messageType === "custom") return undefined;

		try {
			const text = await promptContext(ctx.sessionManager.getSessionId(), ctx.cwd);
			if (text.length === 0) return undefined;

			return {
				message: { customType: "atuin-desktop-activity", content: text, display: false },
			};
		} catch {
			// Ignore failures so the prompt is never blocked.
			return undefined;
		}
	});

	// atuin:prompt-hook:end
	// Observe bash executions through events instead of registering a bash
	// tool: registering one conflicts with other extensions that provide
	// their own bash tool (sandboxes, RTK, remote runners), while events
	// fire no matter which extension's bash tool ends up executing the
	// command.
	pi.on("tool_call", async (event, ctx: ExtensionContext) => {
		if (event.toolName !== "bash") return;

		const command = (event.input as { command?: unknown }).command;
		if (typeof command !== "string" || command.length === 0) return;

		const historyId = await startHistory(pi, ctx.cwd, command);
		if (historyId) pending.set(event.toolCallId, historyId);
	});

	// tool_execution_end also fires when another extension blocks the call,
	// unlike tool_result, so entries started above are always closed.
	pi.on("tool_execution_end", async (event, ctx: ExtensionContext) => {
		const historyId = pending.get(event.toolCallId);
		if (!historyId) return;
		pending.delete(event.toolCallId);

		await endHistory(pi, ctx.cwd, historyId, exitCodeFromResult(event.result, event.isError));
	});
}
