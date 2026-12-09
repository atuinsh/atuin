//! Synthetic facts for watching the scenes without real data.

use std::collections::HashMap;
use std::time::Duration;

use atuin_client::history::HistoryImported;
use jiff::civil::date;
use jiff::tz::TimeZone;
use jiff::{Timestamp, ZonedDateTime};

use super::alias::ShellKind;
use super::content::phrases::SLANG;
use super::facts::Facts;
use super::facts::activity::Activity;
use super::facts::history::{AuthorStats, CommandCount, FirstCommand, HistoryFacts, ToolUsage};
use super::facts::manners::{MannersTally, PhraseCount, Quote, SlangTally};
use super::facts::sample::SampledCommand;
use super::facts::threads::{ThreadFacts, ThreadSummary};
use super::facts::typo::Typo;
use super::period::WrappedYear;

/// The quote that stands for the user's rudest prompt, which the strict rules quote for its
/// pushback.
const BERATED_QUOTE: &str = "you absolute walnut, i already told you: wrong file";
/// The quote that stands for the user's kindest prompt.
const KIND_QUOTE: &str = "thank you so much, you're the best!";
/// The prompts that a profile with threads wrote to agents.
const PROMPTS: u32 = 400;

/// A synthetic user whose facts drive the scenes toward a distinct story.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum DemoProfile {
    /// A balanced developer who works office hours and doesn't swear at agents.
    ///
    /// `AgentsFewer` by a hair, `Symbiosis`, `HumanLlm`, `ResponsibleAdult`, `Politician`,
    /// `From25To44`.
    Typical,
    /// An agent wrangler who works late and berates the agents, and whose `bun` habit makes them
    /// young.
    ///
    /// `AgentsMore`, `PromptEngineer`, `Agentmogged`, `NightOwl`, `TortureChamber`, `Under25`.
    AgentHeavy,
    /// A hand-typing early riser who thanks the agents that they rarely use.
    ///
    /// `AgentsFewer`, `Artisan`, `TrainingData`, `EarlyBird`, `Grandmother`, `Over65`.
    Artisan,
    /// A veteran with decades-old tools and formal prompts. The terminal age is over 80.
    ///
    /// `AgentsFewer`, `Artisan`, `HumanLlm`, `EarlyBird`, `Politician`, `Over65`.
    Ancient,
    /// A newcomer with the newest tools who is up around the clock. The terminal age is under 20.
    ///
    /// `AgentsFewer`, `Symbiosis`, `HumanLlm`, `AllHours`, `Grandmother`, `Under25`.
    Toddler,
    /// A developer who is active twenty hours a day and is rude and kind in equal measure.
    ///
    /// `AgentsFewer`, `Symbiosis`, `Agentmogged`, `NeedsHelp`, `ToxicEx`, `From45To64`.
    Insomniac,
    /// A user and agents with exactly the same number of commands, no threads and no typo.
    ///
    /// `Same`, `Symbiosis`, `HumanLlm`, `ResponsibleAdult`, no manners verdict, `From25To44`.
    Tie,
    /// A developer who works alone, with no agent commands and no threads.
    ///
    /// `AgentsFewer`, `Artisan`, `Agentmogged` by a frontier model, `ResponsibleAdult`, no manners
    /// verdict, `Over65`.
    Solo,
}

impl DemoProfile {
    #[must_use]
    pub fn facts(self, year: WrappedYear) -> Facts {
        self.sketch().facts(year)
    }

    /// The viewer's shell in the profile, which a demo uses in the place of the real viewer's
    /// shell.
    #[must_use]
    pub fn viewer_shell(self) -> ShellKind {
        self.sketch().viewer_shell
    }

    fn sketch(self) -> Sketch {
        match self {
            Self::Typical => Sketch::typical(),
            Self::AgentHeavy => Sketch::agent_heavy(),
            Self::Artisan => Sketch::artisan(),
            Self::Ancient => Sketch::ancient(),
            Self::Toddler => Sketch::toddler(),
            Self::Insomniac => Sketch::insomniac(),
            Self::Tie => Sketch::tie(),
            Self::Solo => Sketch::solo(),
        }
    }
}

impl Sketch {
    fn typical() -> Self {
        Self {
            user_tools: &[
                Use {
                    tool: "git",
                    count: 1900,
                },
                Use {
                    tool: "cargo",
                    count: 1100,
                },
                Use {
                    tool: "vim",
                    count: 700,
                },
                Use {
                    tool: "ssh",
                    count: 400,
                },
                Use {
                    tool: "docker",
                    count: 350,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "cargo",
                    count: 2200,
                },
                Use {
                    tool: "git",
                    count: 1500,
                },
                Use {
                    tool: "grep",
                    count: 800,
                },
                Use {
                    tool: "rg",
                    count: 300,
                },
                Use {
                    tool: "curl",
                    count: 200,
                },
            ],
            shell: "fish",
            viewer_shell: ShellKind::Fish,
            first: First {
                command: "git pull --rebase",
                day: 2,
                hour: 9,
                minute: 14,
                duration: Some(Duration::from_millis(1_400)),
                exit: Some(0),
                cwd: "~/code/atuin",
            },
            longest: "cargo test --workspace --all-features -- --nocapture 2>&1 | tee test.log | \
                      grep -E 'FAILED|panicked'",
            typo: Some(Mistype {
                typo: "gti",
                fix: "git",
                count: 41,
            }),
            chat: Some(Chat {
                berated: 4,
                kind: 5,
                ..Chat::default()
            }),
            sample: TYPICAL_SAMPLE,
            ..Self::default()
        }
    }

    fn agent_heavy() -> Self {
        Self {
            user_commands: 1800,
            agent_commands: 9400,
            user_failure_percent: 22,
            agent_failure_percent: 7,
            user_tools: &[
                Use {
                    tool: "git",
                    count: 700,
                },
                Use {
                    tool: "claude",
                    count: 500,
                },
                Use {
                    tool: "cargo",
                    count: 300,
                },
                Use {
                    tool: "nvim",
                    count: 200,
                },
                Use {
                    tool: "bun",
                    count: 100,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "cargo",
                    count: 3900,
                },
                Use {
                    tool: "rg",
                    count: 2400,
                },
                Use {
                    tool: "git",
                    count: 1700,
                },
                Use {
                    tool: "fd",
                    count: 900,
                },
                Use {
                    tool: "gh",
                    count: 500,
                },
            ],
            shell: "fish",
            viewer_shell: ShellKind::Fish,
            first: First {
                command: "claude --continue",
                day: 1,
                hour: 0,
                minute: 41,
                duration: Some(Duration::from_secs(8_000)),
                exit: Some(0),
                cwd: "~/code/startup/api",
            },
            longest: "claude -p \"fix the flaky sync test, and this time don't just delete it\" \
                      --allowedTools Edit,Bash,Read --max-turns 40",
            typo: Some(Mistype {
                typo: "cluade",
                fix: "claude",
                count: 17,
            }),
            sample: AGENT_HEAVY_SAMPLE,
            hours: Hours { from: 14, to: 3 },
            chat: Some(Chat {
                threads: &[Use {
                    tool: "claude",
                    count: 212,
                }],
                berated: 61,
                kind: 9,
                slang: const { &[slang("fr", 1), slang("kindly", 1)] },
                longest: Thread {
                    title: "Migrate every service from REST to gRPC, then back to REST when the \
                            benchmarks come in",
                    messages: 3_906,
                    tokens: 41_200_000,
                    start: Moment::new(10, 16, 23, 48),
                    span: Duration::from_mins((3 * 24 + 2) * 60 + 9),
                    harness: Some("Claude Code"),
                },
                shortest: Thread {
                    title: "no",
                    messages: 2,
                    tokens: 48_200,
                    start: Moment::new(8, 21, 1, 37),
                    span: Duration::from_secs(3),
                    harness: Some("Claude Code"),
                },
            }),
        }
    }

    fn artisan() -> Self {
        Self {
            user_commands: 8800,
            agent_commands: 420,
            user_failure_percent: 5,
            agent_failure_percent: 21,
            user_tools: &[
                Use {
                    tool: "git",
                    count: 2600,
                },
                Use {
                    tool: "make",
                    count: 1500,
                },
                Use {
                    tool: "nvim",
                    count: 1400,
                },
                Use {
                    tool: "gcc",
                    count: 900,
                },
                Use {
                    tool: "tmux",
                    count: 600,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "grep",
                    count: 200,
                },
                Use {
                    tool: "git",
                    count: 120,
                },
                Use {
                    tool: "make",
                    count: 100,
                },
            ],
            shell: "zsh",
            viewer_shell: ShellKind::Zsh,
            first: First {
                command: "make -j8",
                day: 2,
                hour: 5,
                minute: 48,
                duration: Some(Duration::from_secs(192)),
                exit: Some(2),
                cwd: "~/src/firmware",
            },
            longest: "gcc -std=c99 -Wall -Wextra -Wpedantic -Werror -O2 -o build/httpd src/main.c \
                      src/server.c src/parse.c -lpthread",
            typo: Some(Mistype {
                typo: "mkae",
                fix: "make",
                count: 9,
            }),
            sample: ARTISAN_SAMPLE,
            hours: Hours { from: 5, to: 14 },
            chat: Some(Chat {
                threads: &[Use {
                    tool: "opencode",
                    count: 9,
                }],
                berated: 3,
                kind: 84,
                longest: Thread {
                    title: "Explain what this awk one-liner does, please",
                    messages: 14,
                    tokens: 88_400,
                    start: Moment::new(5, 8, 6, 12),
                    span: Duration::from_mins(22),
                    harness: Some("opencode"),
                },
                shortest: Thread {
                    title: "Thank you, that is all.",
                    messages: 1,
                    tokens: 0,
                    start: Moment::new(6, 1, 5, 31),
                    span: Duration::ZERO,
                    harness: Some("opencode"),
                },
                ..Chat::default()
            }),
        }
    }

    fn ancient() -> Self {
        Self {
            user_commands: 3100,
            agent_commands: 900,
            user_failure_percent: 9,
            agent_failure_percent: 9,
            user_tools: &[
                Use {
                    tool: "vi",
                    count: 900,
                },
                Use {
                    tool: "ed",
                    count: 300,
                },
                Use {
                    tool: "awk",
                    count: 400,
                },
                Use {
                    tool: "sed",
                    count: 500,
                },
                Use {
                    tool: "make",
                    count: 500,
                },
                Use {
                    tool: "tar",
                    count: 200,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "grep",
                    count: 400,
                },
                Use {
                    tool: "sed",
                    count: 300,
                },
                Use {
                    tool: "make",
                    count: 200,
                },
            ],
            shell: "csh",
            // Atuin doesn't support csh, so the alias is for the viewer's shell.
            viewer_shell: ShellKind::Bash,
            first: First {
                command: "awk -F: '$3 >= 1000 && $7 !~ /nologin/ { print $1 \" -> \" $6 }' \
                          /etc/passwd | sort",
                day: 3,
                hour: 6,
                minute: 2,
                duration: Some(Duration::from_millis(120)),
                exit: Some(0),
                cwd: "/usr/local/src/billing/legacy/batch-jobs/nightly-reconciliation/archive",
            },
            longest: "tar cvf - /usr/local/src/billing/legacy | compress | rsh tapehost dd \
                      of=/dev/rmt0 obs=20b && find /usr/local/src/billing/legacy -name '*.cob' \
                      -mtime +3650 -print | xargs ls -l | awk '{ s += $5 } END { print s \" bytes \
                      of COBOL older than a decade\" }'",
            typo: Some(Mistype {
                typo: "tra",
                fix: "tar",
                count: 64,
            }),
            sample: ANCIENT_SAMPLE,
            hours: Hours { from: 5, to: 13 },
            chat: Some(Chat {
                threads: &[Use {
                    tool: "copilot",
                    count: 6,
                }],
                berated: 1,
                kind: 2,
                slang: const { &[slang("dear claude", 1), slang("kindly", 1)] },
                longest: Thread {
                    title: "Dear Sir or Madam, kindly advise how one exits the vi editor",
                    messages: 38,
                    tokens: 61_300,
                    start: Moment::new(1, 19, 5, 58),
                    span: Duration::from_mins(2 * 60 + 3),
                    harness: Some("Copilot"),
                },
                shortest: Thread {
                    title: "Is this the internet?",
                    messages: 2,
                    tokens: 640,
                    start: Moment::new(4, 1, 7, 15),
                    span: Duration::from_secs(12),
                    harness: Some("Copilot"),
                },
            }),
        }
    }

    fn toddler() -> Self {
        Self {
            user_commands: 2400,
            agent_commands: 1800,
            user_tools: &[
                Use {
                    tool: "uv",
                    count: 600,
                },
                Use {
                    tool: "zellij",
                    count: 400,
                },
                Use {
                    tool: "hx",
                    count: 400,
                },
                Use {
                    tool: "bun",
                    count: 300,
                },
                Use {
                    tool: "jj",
                    count: 300,
                },
                Use {
                    tool: "eza",
                    count: 200,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "uv",
                    count: 900,
                },
                Use {
                    tool: "rg",
                    count: 600,
                },
                Use {
                    tool: "fd",
                    count: 300,
                },
            ],
            shell: "nu",
            viewer_shell: ShellKind::Nu,
            first: First {
                command: "cd my-first-app",
                day: 1,
                hour: 0,
                minute: 3,
                duration: Some(Duration::from_millis(2)),
                exit: Some(0),
                cwd: "~",
            },
            longest: "bun create next-app my-first-app --typescript --tailwind --eslint --app \
                      --src-dir --turbopack --use-bun",
            sample: TODDLER_SAMPLE,
            hours: Hours { from: 0, to: 0 },
            chat: Some(Chat {
                threads: &[
                    Use {
                        tool: "claude",
                        count: 90,
                    },
                    Use {
                        tool: "agy",
                        count: 50,
                    },
                ],
                berated: 6,
                kind: 70,
                slang: const { &[slang("fr", 2), slang("no cap", 1), slang("bruh", 1)] },
                longest: Thread {
                    title: "help me make my first website!! it should have a dancing cat",
                    messages: 290,
                    tokens: 3_100_000,
                    start: Moment::new(7, 4, 3, 7),
                    span: Duration::from_mins(9 * 60 + 15),
                    harness: Some("Claude Code"),
                },
                shortest: Thread {
                    title: "what is a terminal",
                    messages: 2,
                    tokens: 2_310,
                    start: Moment::new(9, 1, 15, 20),
                    span: Duration::from_secs(8),
                    harness: Some("Antigravity"),
                },
            }),
            ..Self::default()
        }
    }

    fn insomniac() -> Self {
        Self {
            user_commands: 4000,
            agent_commands: 3000,
            user_failure_percent: 15,
            agent_failure_percent: 8,
            user_tools: &[
                Use {
                    tool: "git",
                    count: 1000,
                },
                Use {
                    tool: "docker",
                    count: 800,
                },
                Use {
                    tool: "kubectl",
                    count: 600,
                },
                Use {
                    tool: "node",
                    count: 500,
                },
                Use {
                    tool: "vim",
                    count: 300,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "npm",
                    count: 1400,
                },
                Use {
                    tool: "git",
                    count: 900,
                },
                Use {
                    tool: "node",
                    count: 600,
                },
            ],
            shell: "zsh",
            viewer_shell: ShellKind::Zsh,
            first: First {
                command: "kubectl get pods -A",
                day: 1,
                hour: 3,
                minute: 12,
                duration: Some(Duration::from_millis(2_300)),
                exit: Some(1),
                cwd: "~/work/infra",
            },
            longest: "kubectl get pods -A --field-selector=status.phase!=Running -o wide | grep \
                      -v Completed | sort -k4 -rn | head -20",
            typo: Some(Mistype {
                typo: "kubeclt",
                fix: "kubectl",
                count: 212,
            }),
            sample: INSOMNIAC_SAMPLE,
            hours: Hours { from: 6, to: 2 },
            chat: Some(Chat {
                threads: &[
                    Use {
                        tool: "codex",
                        count: 50,
                    },
                    Use {
                        tool: "hermes",
                        count: 25,
                    },
                ],
                berated: 40,
                kind: 38,
                longest: Thread {
                    title: "Why is prod down (again)",
                    messages: 1_140,
                    tokens: 12_400_000,
                    start: Moment::new(1, 1, 4, 12),
                    span: Duration::from_mins(19 * 60 + 48),
                    harness: Some("Codex"),
                },
                shortest: Thread {
                    title: "nvm fixed it",
                    messages: 2,
                    tokens: 310,
                    start: Moment::new(5, 17, 2, 44),
                    span: Duration::from_secs(9),
                    harness: Some("Hermes Agent"),
                },
                ..Chat::default()
            }),
        }
    }

    fn solo() -> Self {
        Self {
            user_tools: &[
                Use {
                    tool: "git",
                    count: 2300,
                },
                Use {
                    tool: "vim",
                    count: 1100,
                },
                Use {
                    tool: "make",
                    count: 800,
                },
                Use {
                    tool: "ssh",
                    count: 500,
                },
                Use {
                    tool: "grep",
                    count: 300,
                },
            ],
            agent_tools: &[],
            shell: "zsh",
            viewer_shell: ShellKind::Zsh,
            first: First {
                command: "vim ~/.zshrc",
                day: 3,
                hour: 8,
                minute: 45,
                duration: Some(Duration::from_secs(95)),
                exit: Some(0),
                cwd: "~",
            },
            longest: "ssh deploy@build-01 'cd /srv/billing && git pull --ff-only && make clean \
                      all && sudo make install'",
            typo: Some(Mistype {
                typo: "gerp",
                fix: "grep",
                count: 37,
            }),
            user_commands: 6100,
            agent_commands: 0,
            user_failure_percent: 14,
            sample: SOLO_SAMPLE,
            hours: Hours { from: 8, to: 17 },
            chat: None,
            ..Self::default()
        }
    }

    fn tie() -> Self {
        Self {
            user_tools: &[
                Use {
                    tool: "git",
                    count: 1500,
                },
                Use {
                    tool: "cargo",
                    count: 1200,
                },
                Use {
                    tool: "docker",
                    count: 700,
                },
                Use {
                    tool: "node",
                    count: 400,
                },
            ],
            agent_tools: &[
                Use {
                    tool: "git",
                    count: 1700,
                },
                Use {
                    tool: "cargo",
                    count: 1500,
                },
                Use {
                    tool: "node",
                    count: 600,
                },
            ],
            shell: "fish",
            viewer_shell: ShellKind::Fish,
            // Imported from a shell history file that doesn't record exit codes, durations or
            // directories.
            first: First {
                command: "ls -la",
                day: 2,
                hour: 10,
                minute: 5,
                duration: None,
                exit: None,
                cwd: HistoryImported::UNKNOWN_CWD,
            },
            longest: "docker compose -f docker-compose.yml -f docker-compose.dev.yml up --build \
                      --force-recreate --remove-orphans",
            typo: None,
            user_commands: 4200,
            agent_commands: 4200,
            sample: TIE_SAMPLE,
            hours: Hours { from: 10, to: 19 },
            chat: None,
            ..Self::default()
        }
    }
}

/// The commands of [`DemoProfile::Typical`] that the sleep scene's ticker shows.
const TYPICAL_SAMPLE: &[&str] = &[
    "14:22 git status",
    "10:05 cargo test -p atuin-client",
    "16:48 git push origin feat/sync-v2",
    "09:14 git pull --rebase",
    "11:37 vim src/settings.rs",
    "15:03 docker compose up -d postgres",
    "13:12 cargo clippy --all-targets",
    "17:26 git commit -m 'Fix the flaky sync test'",
    "10:51 ssh staging-2",
    "12:40 cargo build --release",
    "16:09 git diff --staged",
    "09:48 docker ps",
    "14:57 vim Cargo.toml",
    "11:03 git log --oneline -10",
    "15:41 cargo fmt",
    "13:58 git checkout -b fix/history-dedup",
    "10:29 cargo run -- search --interactive",
    "17:05 ssh prod-db-1 'df -h'",
    "12:16 git stash pop",
    "16:33 docker logs -f api",
    "09:31 cargo update -p tokio",
    "14:01 vim ~/.config/fish/config.fish",
    "11:55 git rebase -i main",
    "15:19 cargo nextest run",
    "13:34 git blame src/sync.rs",
    "10:42 docker build -t atuin-server .",
    "17:44 git push",
    "12:02 cargo doc --open",
];

/// The commands of [`DemoProfile::AgentHeavy`] that the sleep scene's ticker shows.
const AGENT_HEAVY_SAMPLE: &[&str] = &[
    "23:47 claude --continue",
    "01:12 git push --force-with-lease",
    "15:30 bun install",
    "22:03 cargo build --release",
    "02:38 claude -p \"why is prod down\"",
    "18:21 nvim src/routes/billing.ts",
    "00:44 git reset --hard HEAD~3",
    "20:16 claude --resume",
    "16:52 bun run dev",
    "21:39 git status",
    "01:58 cargo test -- --nocapture",
    "14:27 claude",
    "19:05 git checkout -",
    "23:11 claude -p \"the tests fail again, fix them and stop deleting the asserts\"",
    "17:44 bun test --watch",
    "00:09 nvim src/index.ts",
    "22:58 git log --oneline -5",
    "02:17 claude --continue",
    "15:03 cargo check",
    "20:49 git diff",
    "18:36 bunx prisma migrate dev",
    "01:31 claude -p \"undo whatever you just did\"",
    "21:12 git add -p",
    "23:26 bun run build",
    "16:18 gh pr create --fill",
    "00:57 git commit --amend --no-edit",
    "19:43 claude mcp list",
    "14:51 nvim package.json",
    "22:34 cargo clippy --fix --allow-dirty",
    "02:46 git push",
    "17:09 claude --model opus",
    "20:02 cluade --continue",
    "23:59 git commit -m 'wip'",
    "01:05 bun run deploy",
];

/// The commands of [`DemoProfile::Artisan`] that the sleep scene's ticker shows.
const ARTISAN_SAMPLE: &[&str] = &[
    "05:48 make -j8",
    "09:12 git log --oneline --graph",
    "06:31 nvim src/uart.c",
    "11:47 gcc -Wall -Wextra -O2 -o build/crc src/crc.c",
    "07:05 tmux attach -t firmware",
    "12:20 make flash",
    "08:39 git add -p",
    "05:56 make clean",
    "10:14 nvim Makefile",
    "13:02 git commit -v",
    "06:58 gcc -E src/regs.h | less",
    "09:46 make test",
    "07:33 git rebase -i HEAD~4",
    "11:08 tmux new -s scratch",
    "08:02 nvim include/board.h",
    "12:51 git push origin main",
    "05:21 tmux attach",
    "10:37 make -j8 V=1",
    "06:14 git pull --ff-only",
    "13:29 objdump -d build/firmware.elf | less",
    "07:52 gdb build/firmware.elf",
    "09:25 nvim src/main.c",
    "11:59 make size",
    "08:17 git stash",
    "12:06 gcc -S -O2 src/crc.c -o -",
    "10:53 git bisect good",
    "06:46 man 3 strtol",
    "13:44 git tag v2.3.0",
];

/// The commands of [`DemoProfile::Ancient`] that the sleep scene's ticker shows.
const ANCIENT_SAMPLE: &[&str] = &[
    "06:02 awk -F: '$3 >= 1000' /etc/passwd",
    "09:41 vi batch.cob",
    "05:37 make -f Makefile.old all",
    "11:18 sed -n '1,20p' ledger.dat",
    "07:24 tar tvf /dev/rmt0",
    "12:46 ed report.txt",
    "08:09 ls -l /usr/local/src/billing",
    "10:32 awk '{ s += $5 } END { print s }' sizes.txt",
    "06:55 vi ~/.cshrc",
    "05:12 uptime",
    "09:03 grep -l BALANCE *.cob",
    "11:57 make install",
    "07:48 sed 's/1999/2026/g' header.txt > header.new",
    "12:21 tar cvf billing.tar src",
    "08:36 who",
    "10:05 vi Makefile",
    "06:29 lpr -P lp0 nightly.log",
    "11:40 cmp ledger.dat ledger.bak",
    "05:58 df -k",
    "09:27 awk 'NR % 2' accounts.txt",
    "12:03 tra cvf archive.tar old",
    "07:11 cd /usr/local/src/billing/legacy",
    "08:52 ed -p'*' notes",
    "10:48 sort -t: -k3 -n /etc/group",
];

/// The commands of [`DemoProfile::Toddler`] that the sleep scene's ticker shows.
const TODDLER_SAMPLE: &[&str] = &[
    "03:14 uv run main.py",
    "17:40 hx src/app/page.tsx",
    "00:03 cd my-first-app",
    "11:26 bun dev",
    "21:58 jj new -m 'make the button bigger'",
    "06:47 zellij attach",
    "14:09 eza -la --icons",
    "02:31 uv add requests",
    "19:15 bun add framer-motion",
    "08:52 jj log",
    "23:36 hx ~/.config/nushell/config.nu",
    "04:20 uv venv",
    "12:44 zellij",
    "16:05 jj git push",
    "01:17 bun run lint --fix",
    "09:33 eza --tree --level 2",
    "20:28 uv pip install torch",
    "05:59 jj undo",
    "13:51 hx README.md",
    "22:12 bunx shadcn@latest add button",
    "07:08 uv run pytest",
    "18:46 jj describe -m 'fix'",
    "10:19 bun install",
    "15:37 zellij --layout compact",
    "03:55 uv sync",
    "00:41 jj squash",
];

/// The commands of [`DemoProfile::Insomniac`] that the sleep scene's ticker shows.
const INSOMNIAC_SAMPLE: &[&str] = &[
    "23:18 kubectl get pods -A",
    "07:02 git pull",
    "14:45 docker compose up --build",
    "01:37 kubectl logs -f deploy/api --since=10m",
    "10:21 vim .",
    "19:54 node scripts/migrate.js",
    "06:33 kubeclt get nodes",
    "16:08 git checkout main",
    "00:26 kubectl rollout restart deploy/worker",
    "12:59 docker ps -a",
    "21:40 git commit -am 'hotfix'",
    "08:47 kubectl describe pod api-7d9f8b6c4-x2kqp",
    "17:31 node --inspect server.js",
    "22:05 docker system prune -af",
    "11:14 git rebase origin/main",
    "01:52 kubectl get events --sort-by=.lastTimestamp",
    "09:36 vim infra/helm/values.yaml",
    "15:22 kubectl scale deploy/api --replicas=6",
    "20:13 git push --force",
    "06:58 docker pull node:22-alpine",
    "13:07 node -e 'console.log(process.versions)'",
    "23:49 kubectl top pods",
    "18:25 git stash list",
    "07:44 kubectl config use-context prod",
    "00:58 docker logs --tail 100 worker",
    "16:50 vim ~/.zshrc",
    "10:03 kubectl port-forward svc/grafana 3000:80",
    "19:19 git bisect run npm test",
    "12:31 kubectl apply -f k8s/",
    "22:47 kubectl get pods -w",
];

/// The commands of [`DemoProfile::Tie`] that the sleep scene's ticker shows.
const TIE_SAMPLE: &[&str] = &[
    "10:05 ls -la",
    "14:38 git status",
    "11:52 cargo build",
    "16:21 docker compose -f docker-compose.dev.yml up",
    "12:09 node index.js",
    "17:47 git push",
    "13:33 cargo test",
    "10:44 git pull",
    "15:16 docker exec -it db psql -U app",
    "18:02 cargo run --bin server",
    "11:27 git add .",
    "14:55 npm install",
    "16:40 git commit -m 'Tidy up'",
    "12:48 docker images",
    "17:09 cargo fmt",
    "10:31 node --version",
    "13:56 git switch -c feature/export",
    "15:44 cargo clippy",
    "18:38 docker compose down",
    "11:13 git diff HEAD~1",
    "14:02 node scripts/seed.js",
    "16:59 git log -3",
];

/// The commands of [`DemoProfile::Solo`] that the sleep scene's ticker shows.
const SOLO_SAMPLE: &[&str] = &[
    "08:45 vim ~/.zshrc",
    "13:22 git status",
    "10:07 make test",
    "15:38 ssh build-01",
    "09:16 grep -rn TODO src",
    "11:49 git commit -v",
    "14:03 vim src/invoice.c",
    "16:27 make clean all",
    "08:58 git pull --ff-only",
    "12:35 gerp -rn 'static int' src",
    "10:41 vim Makefile",
    "15:06 git log --stat -5",
    "09:53 ssh deploy@build-01 'systemctl status billing'",
    "13:47 make install PREFIX=~/.local",
    "11:12 grep -c ERROR /var/log/billing.log",
    "16:54 git push",
    "08:21 vim notes.md",
    "14:30 git diff --stat",
    "12:08 make -j4",
    "10:26 ssh-add -l",
    "15:51 grep -v '^#' billing.conf",
    "09:34 git branch -d fix/rounding",
    "13:05 vim tests/test_invoice.c",
    "16:12 make check",
];

/// How often a program was run.
#[derive(Debug, Clone, Copy)]
struct Use {
    tool: &'static str,
    count: u64,
}

/// The active hours of the day, as a window that can wrap past midnight.
#[derive(Debug, Clone, Copy)]
struct Hours {
    from: i8,
    /// Equal hours cover the whole day.
    to: i8,
}

/// The threads that the user started, and the prompts that the user wrote to agents in them.
#[derive(Debug, Clone, Copy)]
struct Chat {
    /// The threads that the user started, by the agent that ran them.
    threads: &'static [Use],
    berated: u32,
    kind: u32,
    /// The slang phrases that the prompts use, each of which must be in `SLANG`.
    slang: &'static [Slang],
    longest: Thread,
    shortest: Thread,
}

impl Default for Chat {
    fn default() -> Self {
        Self {
            threads: &[
                Use {
                    tool: "claude",
                    count: 32,
                },
                Use {
                    tool: "codex",
                    count: 16,
                },
            ],
            berated: 0,
            kind: 0,
            slang: &[],
            longest: Thread {
                title: "Refactor the sync engine into smaller crates",
                messages: 412,
                tokens: 9_800_000,
                start: Moment::new(3, 3, 14, 14),
                span: Duration::from_mins(5 * 60 + 37),
                harness: Some("Claude Code"),
            },
            shortest: Thread {
                title: "What does this regex do?",
                messages: 2,
                tokens: 1_900,
                start: Moment::new(6, 11, 10, 42),
                span: Duration::from_secs(41),
                harness: Some("Codex"),
            },
        }
    }
}

/// A slang phrase, and the number of prompts that used it.
#[derive(Debug, Clone, Copy)]
struct Slang {
    phrase: &'static str,
    prompts: u32,
}

const fn slang(phrase: &'static str, prompts: u32) -> Slang {
    Slang { phrase, prompts }
}

/// A thread that the threads scenes can show.
#[derive(Debug, Clone, Copy)]
struct Thread {
    title: &'static str,
    messages: u64,
    tokens: u64,
    start: Moment,
    span: Duration,
    harness: Option<&'static str>,
}

impl Thread {
    fn facts(&self, year: &WrappedYear) -> ThreadSummary {
        ThreadSummary {
            title: self.title.to_owned(),
            messages: self.messages,
            tokens: self.tokens,
            start: self.start.of(year),
            span: self.span,
            harness: self.harness,
        }
    }
}

/// A time of the year, in the user's time zone.
#[derive(Debug, Clone, Copy)]
struct Moment {
    month: i8,
    day: i8,
    hour: i8,
    minute: i8,
}

impl Moment {
    const fn new(month: i8, day: i8, hour: i8, minute: i8) -> Self {
        Self {
            month,
            day,
            hour,
            minute,
        }
    }

    /// The moment in `year`, or the start of `year` if the moment isn't a time of the year.
    fn of(self, year: &WrappedYear) -> Timestamp {
        date(year.year, self.month, self.day)
            .at(self.hour, self.minute, 0, 0)
            .to_zoned_datetime(year.tz.clone())
            .map_or(year.start, |at| at.timestamp())
    }
}

/// A command that the user mistyped, and then typed right.
#[derive(Debug, Clone, Copy)]
struct Mistype {
    typo: &'static str,
    fix: &'static str,
    count: u32,
}

impl Mistype {
    fn facts(&self, shell: &str) -> Typo {
        Typo {
            typo: self.typo.to_owned(),
            fix: self.fix.to_owned(),
            count: self.count,
            shell: Some(shell.to_owned()),
        }
    }
}

/// The first command of the year, which the user ran in January.
#[derive(Debug, Clone, Copy)]
struct First {
    command: &'static str,
    /// The day of January.
    day: i8,
    hour: i8,
    minute: i8,
    duration: Option<Duration>,
    exit: Option<i64>,
    cwd: &'static str,
}

impl First {
    fn facts(&self, year: &WrappedYear) -> FirstCommand {
        let at: ZonedDateTime = date(year.year, 1, self.day)
            .at(self.hour, self.minute, 0, 0)
            .to_zoned_datetime(year.tz.clone())
            .unwrap_or_else(|_| year.start.to_zoned_datetime(year.tz.clone()));
        FirstCommand {
            command: self.command.to_owned(),
            at,
            duration: self.duration,
            exit: self.exit,
            cwd: self.cwd.to_owned(),
        }
    }
}

/// What differs between profiles; the rest of the facts are shared.
#[derive(Debug, Clone, Copy)]
struct Sketch {
    user_commands: u64,
    agent_commands: u64,
    user_failure_percent: u64,
    agent_failure_percent: u64,
    /// The most used programs, most used first.
    user_tools: &'static [Use],
    agent_tools: &'static [Use],
    /// The shell in which the user typed the commands.
    shell: &'static str,
    /// The viewer's shell, which stands in for the real viewer's shell.
    viewer_shell: ShellKind,
    first: First,
    /// The longest single-line command, which the typing game asks the viewer to type again.
    longest: &'static str,
    /// The command that the user mistyped the most, if the user mistyped any.
    typo: Option<Mistype>,
    hours: Hours,
    /// A sample of the user's commands in a shuffled order. Each command follows the 24-hour time
    /// of day when it ran, such as `23:47 cargo build`.
    sample: &'static [&'static str],
    /// `None` when the user has no threads database.
    chat: Option<Chat>,
}

impl Default for Sketch {
    fn default() -> Self {
        Self {
            user_commands: 5200,
            agent_commands: 5000,
            user_failure_percent: 12,
            agent_failure_percent: 12,
            user_tools: &[],
            agent_tools: &[],
            shell: "bash",
            viewer_shell: ShellKind::Bash,
            first: First {
                command: "git status",
                day: 2,
                hour: 9,
                minute: 30,
                duration: Some(Duration::from_millis(40)),
                exit: Some(0),
                cwd: "~/code",
            },
            longest: "git log --oneline --graph --decorate --all",
            typo: Some(Mistype {
                typo: "gti",
                fix: "git",
                count: 23,
            }),
            hours: Hours { from: 9, to: 18 },
            sample: &[],
            chat: Some(Chat::default()),
        }
    }
}

impl Sketch {
    fn facts(&self, year: WrappedYear) -> Facts {
        let activity = self.activity();
        let history = HistoryFacts {
            first_command: Some(self.first.facts(&year)),
            user: author(self.user_commands, self.user_failure_percent, self.user_tools),
            agent: author(self.agent_commands, self.agent_failure_percent, self.agent_tools),
            typo: self.typo.map(|typo| typo.facts(self.shell)),
            longest_command: Some(self.longest.to_owned()),
            tools: self.tools(),
            user_activity: activity.clone(),
            sampled_commands: self.sampled_commands(),
        };
        let chat = self.chat.as_ref();
        let threads = chat.map(|chat| thread_facts(chat, &year));
        Facts {
            year,
            history,
            threads,
            manners: chat.map(manners),
            slang: chat.map(slang_tally),
            activity,
        }
    }

    fn tools(&self) -> ToolUsage {
        let counts = |tools: &[Use]| {
            tools.iter().map(|used| (used.tool.to_owned(), used.count)).collect::<HashMap<_, _>>()
        };
        ToolUsage {
            user: counts(self.user_tools),
            agent: counts(self.agent_tools),
            shells: HashMap::from([(self.shell.to_owned(), self.user_commands)]),
            threads: self
                .chat
                .iter()
                .flat_map(|chat| chat.threads)
                .map(|used| (used.tool, used.count))
                .collect(),
        }
    }

    fn sampled_commands(&self) -> Vec<SampledCommand> {
        let sampled = |line: &&str| {
            let (time, command) = line.split_once(' ').expect("a time comes before the command");
            SampledCommand {
                command: command.to_owned(),
                time: time.parse().expect("the time is a time of day"),
            }
        };
        self.sample.iter().map(sampled).collect()
    }

    /// Commands over the active hours on days in March, with the most days in the middle of the
    /// window.
    fn activity(&self) -> Activity {
        let Hours { from, to } = self.hours;
        let len = match (to - from).rem_euclid(24) {
            0 => 24 * 4,
            hours => i32::from(hours) * 4,
        };
        let mut activity = Activity::default();
        for index in 0..len {
            let quarter = i32::from(from) * 4 + index;
            let hour = i8::try_from(quarter / 4 % 24).unwrap_or_default();
            let minute = i8::try_from(quarter % 4 * 15).unwrap_or_default();
            let days = 3 * (2 + index.min(len - index).min(8));
            for day in 1..=i8::try_from(days).unwrap_or_default() {
                let at = date(2026, 3, day).at(hour, minute, 0, 0).to_zoned_datetime(TimeZone::UTC);
                if let Ok(at) = at {
                    activity.record(&at);
                }
            }
        }
        activity
    }
}

fn author(commands: u64, failure_percent: u64, tools: &[Use]) -> AuthorStats {
    let failures = commands * failure_percent / 100;
    AuthorStats {
        commands,
        top: tools
            .iter()
            .map(|used| CommandCount {
                command: used.tool.to_owned(),
                count: used.count,
            })
            .collect(),
        failures,
        with_exit: commands,
        top_failing: tools.first().map(|used| used.tool.to_owned()),
    }
}

fn thread_facts(chat: &Chat, year: &WrappedYear) -> ThreadFacts {
    let started: u64 = chat.threads.iter().map(|used| used.count).sum();
    ThreadFacts {
        started: u32::try_from(started).expect("a demo starts fewer than 2^32 threads"),
        messages: started * 37,
        tokens: started * 410_000,
        talking: Duration::from_secs(started * 1260),
        longest: Some(chat.longest.facts(year)),
        shortest: Some(chat.shortest.facts(year)),
    }
}

/// The slang of `chat`, in which each prompt with slang has one phrase.
fn slang_tally(chat: &Chat) -> SlangTally {
    let phrases: Vec<PhraseCount> = chat
        .slang
        .iter()
        .filter_map(|said| {
            let phrase = SLANG.iter().find(|phrase| phrase.phrase == said.phrase)?;
            Some(PhraseCount {
                phrase: *phrase,
                prompts: said.prompts,
            })
        })
        .collect();
    SlangTally {
        prompts: phrases.iter().map(|count| count.prompts).sum(),
        all_prompts: PROMPTS,
        skew_years: phrases
            .iter()
            .map(|count| count.phrase.skew_years * f64::from(count.prompts))
            .sum(),
        phrases,
    }
}

fn manners(chat: &Chat) -> MannersTally {
    let quote = |text: &str, month: i8| Quote {
        text: text.to_owned(),
        at: date(2026, month, 14)
            .at(22, 3, 0, 0)
            .to_zoned_datetime(TimeZone::UTC)
            .map_or(Timestamp::UNIX_EPOCH, |at| at.timestamp()),
    };
    MannersTally {
        prompts: PROMPTS,
        berated: chat.berated,
        kind: chat.kind,
        berated_quote: (chat.berated > 0).then(|| quote(BERATED_QUOTE, 5)),
        kind_quote: (chat.kind > 0).then(|| quote(KIND_QUOTE, 9)),
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashSet;

    use clap::ValueEnum as _;
    use jiff::civil::date;
    use rstest::{fixture, rstest};
    use unicode_width::UnicodeWidthStr as _;

    use super::*;
    use crate::command::client::wrapped::facts::sample::SAMPLE_SIZE;
    use crate::command::client::wrapped::verdict::age::AgeRange;
    use crate::command::client::wrapped::verdict::{
        CommandsArchetype, Comparison, FailuresArchetype, MannersArchetype, SleepSchedule,
        Verdicts, Window,
    };

    #[fixture]
    fn year() -> WrappedYear {
        let now = date(2026, 12, 7).at(12, 0, 0, 0).to_zoned_datetime(TimeZone::UTC).unwrap();
        WrappedYear::resolve(Some(2026), &now).unwrap()
    }

    fn all_verdicts(year: &WrappedYear) -> Vec<Verdicts> {
        DemoProfile::value_variants()
            .iter()
            .map(|profile| Verdicts::of(&profile.facts(year.clone())))
            .collect()
    }

    #[rstest]
    fn demo_profiles_cover_every_variant(year: WrappedYear) {
        let verdicts = all_verdicts(&year);
        let ages = || verdicts.iter().filter_map(|verdict| verdict.age.as_ref()).map(|age| age.age);
        assert!(ages().any(|age| age <= 20), "no young age in {:?}", ages().collect::<Vec<_>>());
        assert!(ages().any(|age| age >= 80), "no old age in {:?}", ages().collect::<Vec<_>>());
        for expected in AgeRange::ALL {
            let range = |v: &Verdicts| v.age.as_ref().map(|age| age.range);
            assert!(verdicts.iter().any(|v| range(v) == Some(expected)), "{expected:?}");
        }

        for expected in [Comparison::AgentsMore, Comparison::AgentsFewer, Comparison::Same] {
            assert!(verdicts.iter().any(|v| v.comparison == Some(expected)), "{expected:?}");
        }
        for expected in [
            CommandsArchetype::PromptEngineer,
            CommandsArchetype::Symbiosis,
            CommandsArchetype::Artisan,
        ] {
            assert!(verdicts.iter().any(|v| v.commands == Some(expected)), "{expected:?}");
        }
        for expected in [
            FailuresArchetype::Agentmogged,
            FailuresArchetype::TrainingData,
            FailuresArchetype::HumanLlm,
        ] {
            assert!(verdicts.iter().any(|v| v.failures == Some(expected)), "{expected:?}");
        }
        for expected in [
            MannersArchetype::TortureChamber,
            MannersArchetype::Grandmother,
            MannersArchetype::ToxicEx,
            MannersArchetype::Politician,
        ] {
            assert!(verdicts.iter().any(|v| v.manners == Some(expected)), "{expected:?}");
        }
        let sleeps: Vec<SleepSchedule> = verdicts.iter().filter_map(|v| v.sleep).collect();
        assert!(sleeps.iter().any(|s| matches!(s, SleepSchedule::NightOwl(_))));
        assert!(sleeps.iter().any(|s| matches!(s, SleepSchedule::EarlyBird(_))));
        assert!(sleeps.iter().any(|s| matches!(s, SleepSchedule::ResponsibleAdult(_))));
        assert!(sleeps.iter().any(|s| matches!(s, SleepSchedule::NeedsHelp(_))));
        assert!(sleeps.contains(&SleepSchedule::AllHours));
    }

    #[rstest]
    #[case::typical(
        DemoProfile::Typical,
        Comparison::AgentsFewer,
        CommandsArchetype::Symbiosis,
        AgeRange::From25To44
    )]
    #[case::agent_heavy(
        DemoProfile::AgentHeavy,
        Comparison::AgentsMore,
        CommandsArchetype::PromptEngineer,
        AgeRange::Under25
    )]
    #[case::artisan(
        DemoProfile::Artisan,
        Comparison::AgentsFewer,
        CommandsArchetype::Artisan,
        AgeRange::Over65
    )]
    #[case::ancient(
        DemoProfile::Ancient,
        Comparison::AgentsFewer,
        CommandsArchetype::Artisan,
        AgeRange::Over65
    )]
    #[case::toddler(
        DemoProfile::Toddler,
        Comparison::AgentsFewer,
        CommandsArchetype::Symbiosis,
        AgeRange::Under25
    )]
    #[case::insomniac(
        DemoProfile::Insomniac,
        Comparison::AgentsFewer,
        CommandsArchetype::Symbiosis,
        AgeRange::From45To64
    )]
    #[case::tie(
        DemoProfile::Tie,
        Comparison::Same,
        CommandsArchetype::Symbiosis,
        AgeRange::From25To44
    )]
    #[case::solo(
        DemoProfile::Solo,
        Comparison::AgentsFewer,
        CommandsArchetype::Artisan,
        AgeRange::Over65
    )]
    fn profile_tells_its_story(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] comparison: Comparison,
        #[case] commands: CommandsArchetype,
        #[case] range: AgeRange,
    ) {
        let verdicts = Verdicts::of(&profile.facts(year));
        assert_eq!(verdicts.comparison, Some(comparison));
        assert_eq!(verdicts.commands, Some(commands));
        assert_eq!(verdicts.age.map(|age| age.range), Some(range));
    }

    fn hours(start: i8, end: i8) -> Window {
        Window {
            start: jiff::civil::time(start, 0, 0, 0),
            end: jiff::civil::time(end, 0, 0, 0),
        }
    }

    /// Each profile keeps the sleep schedule that its story tells, over its active hours.
    #[rstest]
    #[case::typical(DemoProfile::Typical, SleepSchedule::ResponsibleAdult(hours(9, 18)))]
    #[case::agent_heavy(DemoProfile::AgentHeavy, SleepSchedule::NightOwl(hours(14, 3)))]
    #[case::artisan(DemoProfile::Artisan, SleepSchedule::EarlyBird(hours(5, 14)))]
    #[case::ancient(DemoProfile::Ancient, SleepSchedule::EarlyBird(hours(5, 13)))]
    #[case::toddler(DemoProfile::Toddler, SleepSchedule::AllHours)]
    #[case::insomniac(DemoProfile::Insomniac, SleepSchedule::NeedsHelp(hours(6, 2)))]
    #[case::tie(DemoProfile::Tie, SleepSchedule::ResponsibleAdult(hours(10, 19)))]
    #[case::solo(DemoProfile::Solo, SleepSchedule::ResponsibleAdult(hours(8, 17)))]
    fn profile_sleeps_as_its_story_tells(
        year: WrappedYear,
        #[case] profile: DemoProfile,
        #[case] expected: SleepSchedule,
    ) {
        assert_eq!(Verdicts::of(&profile.facts(year)).sleep, Some(expected));
    }

    /// Each phrase of a profile's slang is in `SLANG`, so that the profile's tally counts it.
    #[rstest]
    fn demo_slang_is_known_slang() {
        for profile in DemoProfile::value_variants() {
            for said in profile.sketch().chat.iter().flat_map(|chat| chat.slang) {
                let known = SLANG.iter().any(|phrase| phrase.phrase == said.phrase);
                assert!(known, "{profile:?}: {said:?}");
            }
        }
    }

    /// Each profile's threads count toward the age as uses of the agents that ran them.
    #[rstest]
    fn profiles_count_their_threads_as_agent_uses(year: WrappedYear) {
        use crate::command::client::wrapped::content::tool_years::{TOOL_YEARS, ToolKind};

        for profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let started = facts.threads.as_ref().map_or(0, |threads| u64::from(threads.started));
            let threads = &facts.history.tools.threads;

            assert_eq!(threads.values().sum::<u64>(), started, "{profile:?}");
            for tool in threads.keys() {
                let known = TOOL_YEARS
                    .iter()
                    .any(|entry| entry.tool == *tool && entry.kind == ToolKind::Program);
                assert!(known, "{profile:?}: {tool}");
            }
        }
    }

    /// The agents of each profile's threads include the harnesses of its longest and shortest
    /// threads.
    #[cfg(feature = "ai")]
    #[rstest]
    fn profiles_thread_agents_match_their_harnesses(year: WrappedYear) {
        use atuin_common::harnesstools::{AnyHarness, Harness as _};

        for profile in DemoProfile::value_variants() {
            let facts = profile.facts(year.clone());
            let Some(threads) = &facts.threads else {
                continue;
            };
            for summary in [&threads.longest, &threads.shortest].into_iter().flatten() {
                let name = summary.harness.expect("a demo thread names its harness");
                let harness = AnyHarness::all()
                    .iter()
                    .find(|harness| harness.display_name() == name)
                    .expect("a demo thread's harness is a known harness");
                let agent = harness.program();
                assert!(facts.history.tools.threads.contains_key(agent), "{profile:?}: {agent}");
            }
        }
    }

    /// Each profile with threads has a longest and a shortest thread of its own, which fit inside
    /// the profile's year and totals. Between them, the profiles show a clipped title, a missing
    /// token count, a span of seconds and a span of days.
    #[rstest]
    fn profiles_have_threads_of_their_own(year: WrappedYear) {
        let mut summaries = Vec::new();
        for profile in DemoProfile::value_variants() {
            let Some(threads) = profile.facts(year.clone()).threads else {
                continue;
            };
            let longest = threads.longest.expect("a profile with threads has a longest thread");
            let shortest = threads.shortest.expect("a profile with threads has a shortest thread");
            assert!(longest.messages > shortest.messages, "{profile:?}");
            assert!(longest.messages <= threads.messages, "{profile:?}");
            assert!(longest.tokens + shortest.tokens <= threads.tokens, "{profile:?}");
            for summary in [&longest, &shortest] {
                assert!(year.contains(summary.start), "{profile:?}: {summary:?}");
            }
            summaries.extend([longest, shortest]);
        }

        let titles: HashSet<&str> =
            summaries.iter().map(|summary| summary.title.as_str()).collect();
        assert_eq!(titles.len(), summaries.len(), "{titles:#?}");
        // The threads scene clips a title to 60 columns.
        assert!(summaries.iter().any(|summary| summary.title.width() > 60), "a clipped title");
        assert!(summaries.iter().any(|summary| summary.tokens == 0), "a missing token count");
        let minute = Duration::from_secs(60);
        assert!(summaries.iter().any(|summary| summary.span < minute), "a span of seconds");
        let days = Duration::from_hours(72);
        assert!(summaries.iter().any(|summary| summary.span > days), "a span of days");
    }

    /// Every profile has a sample of 20 to 48 commands, which ran in the profile's active hours.
    #[rstest]
    fn profile_samples_commands_in_its_hours(year: WrappedYear) {
        for &profile in DemoProfile::value_variants() {
            let Hours { from, to } = profile.sketch().hours;
            let span = match (to - from).rem_euclid(24) {
                0 => 24,
                hours => hours,
            };
            let sampled = profile.facts(year.clone()).history.sampled_commands;
            assert!((20..=SAMPLE_SIZE).contains(&sampled.len()), "{profile:?}: {}", sampled.len());
            for command in &sampled {
                let hour = command.time.hour();
                assert!((hour - from).rem_euclid(24) < span, "{profile:?}: {command:?}");
            }
        }
    }
}
