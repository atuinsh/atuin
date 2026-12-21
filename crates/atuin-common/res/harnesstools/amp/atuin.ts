/**
 * Atuin plugin for Amp.
 *
 * Amp keeps its threads on its servers, so at the end of every turn this
 * converts the turn's messages to Atuin's format and pushes them into
 * Threads with `atuin threads push` (see `atuin threads push --help`).
 *
 * Install with:
 *   atuin setup --only --agent-history
 *
 * Then restart Amp.
 */

import type { PluginAPI } from "@ampcode/plugin";
import { spawn } from "node:child_process";

type Block = Record<string, any>;

// A shell command that ran and failed is `done` too: only its exit code says.
function failed(output: unknown): boolean {
	if (typeof output !== "string") return false;
	try {
		const code = JSON.parse(output)?.exitCode;
		return typeof code === "number" && code !== 0;
	} catch {
		return false;
	}
}

// Images are left out of a tool's output: their bytes only.
function withoutImageBytes(output: unknown): unknown {
	if (!Array.isArray(output)) return output ?? null;
	return output.map((b) => (b?.type === "image" ? { ...b, data: undefined } : b));
}

// `atuin threads push` validates these block types with a strict schema.
const KNOWN_TYPES = new Set([
	"text",
	"reasoning",
	"summary",
	"error",
	"tool_use",
	"tool_result",
	"patch",
]);

function block(b: Block): Block {
	switch (b?.type) {
		case "text":
			return { type: "text", text: typeof b.text === "string" ? b.text : "" };
		case "thinking":
			return typeof b.thinking === "string"
				? { type: "reasoning", text: b.thinking }
				: { type: "reasoning" };
		case "redacted_thinking":
			return { type: "reasoning" };
		case "summary": {
			const text =
				typeof b.summary === "string"
					? b.summary
					: typeof b.summary?.summary === "string"
						? b.summary.summary
						: typeof b.text === "string"
							? b.text
							: "";
			return { type: "summary", text };
		}
		case "tool_use":
			return {
				type: "tool_use",
				id: typeof b.id === "string" ? b.id : "",
				name: typeof b.name === "string" ? b.name : "",
				input: b.input,
			};
		case "tool_result":
			return {
				type: "tool_result",
				id: typeof b.toolUseID === "string" ? b.toolUseID : "",
				output: withoutImageBytes(b.output),
				error: b.status !== "done" || failed(b.output),
			};
		default:
			// Rename an unmapped block whose type collides with Atuin's schema so it is stored as `Other`.
			if (typeof b?.type === "string" && KNOWN_TYPES.has(b.type)) {
				return { ...b, type: `amp:${b.type}` };
			}
			return b;
	}
}

// Replaced with atuin's absolute path at install: a harness started outside a shell doesn't have
// the shell's PATH.
const ATUIN = "atuin";
// How long a push may take: a turn it misses is left out of Threads, not held up.
const PUSH_TIMEOUT_MS = 10_000;
// atuin:prompt-hook:begin
// Each prompt waits for this long at most, so a stuck `atuin` can't hold up the turn.
const PROMPT_CONTEXT_TIMEOUT_MS = 2_000;
// atuin:prompt-hook:end

const STOP: Record<string, string> = { end_turn: "end_turn", tool_use: "tool_use", cancelled: "aborted" };

// atuin:prompt-hook:begin
// Asks Atuin for the desktop activity since the thread's last prompt. Resolves to an empty string
// when Atuin has nothing to add, fails, or takes longer than PROMPT_CONTEXT_TIMEOUT_MS, and never
// rejects.
function promptContext(threadId: string, cwd: string | undefined): Promise<string> {
	return new Promise((resolve) => {
		let timer: ReturnType<typeof setTimeout> | undefined;
		const settle = (text: string) => {
			clearTimeout(timer);
			resolve(text);
		};
		try {
			let output = "";
			const child = spawn(ATUIN, ["hook", "amp"], {
				cwd,
				stdio: ["pipe", "pipe", "ignore"],
				windowsHide: true,
			});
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
				JSON.stringify({ hook_event_name: "UserPromptSubmit", session_id: threadId, cwd }),
			);
		} catch {
			// Ignore Atuin failures so the prompt is never blocked.
			settle("");
		}
	});
}

// atuin:prompt-hook:end
export default function (amp: PluginAPI) {
	// atuin:prompt-hook:begin
	const workspaceCwd = () => {
		const root = amp.system.workspaceRoot;
		return root ? amp.helpers.filePathFromURI(root) : undefined;
	};

	amp.on("agent.start", async (event) => {
		try {
			const text = await promptContext(event.thread.id, workspaceCwd());
			if (text.length === 0) return {};

			return { message: { content: text, display: false } };
		} catch {
			// Never get in Amp's way.
			return {};
		}
	});

	// atuin:prompt-hook:end
	amp.on("agent.end", async (event, ctx) => {
		try {
			const root = amp.system.workspaceRoot;
			const cwd = root ? amp.helpers.filePathFromURI(root) : undefined;
			// The message before the turn, which its first follows.
			const recent = await ctx.thread.messages({ from: "end", limit: event.messages.length + 1 });
			let parent = recent.length > event.messages.length ? recent[0].id : undefined;
			const lines = event.messages.map((m: Block) => {
				const usage = m.usage;
				const line = {
					v: 1,
					id: m.id,
					parent,
					role: m.role === "info" ? "system" : m.role,
					time: m.createdAt,
					content: (m.content ?? []).map(block),
					cwd,
					model: usage?.model,
					turn: usage ? m.id : undefined,
					usage: usage && {
						input: usage.inputTokens,
						output: usage.outputTokens,
						cache_read: usage.cacheReadInputTokens ?? undefined,
						cache_write: usage.cacheCreationInputTokens ?? undefined,
					},
					stop: m.stopReason && (STOP[m.stopReason] ?? m.stopReason),
				};
				parent = m.id;
				return `${JSON.stringify(line)}\n`;
			});
			const push = spawn(ATUIN, ["threads", "push", "--harness", "amp", "--session", event.thread.id], {
				stdio: ["pipe", "ignore", "ignore"],
				windowsHide: true,
			});
			const done = new Promise((resolve) => {
				const timer = setTimeout(() => {
					push.kill();
					resolve(undefined);
				}, PUSH_TIMEOUT_MS);
				const settle = () => {
					clearTimeout(timer);
					resolve(undefined);
				};
				push.on("close", settle);
				push.on("error", settle);
			});
			push.stdin.on("error", () => {});
			push.stdin.end(lines.join(""));
			// Amp stops the plugin once the turn's handlers return.
			await done;
		} catch {
			// Never get in Amp's way.
		}
	});
}
