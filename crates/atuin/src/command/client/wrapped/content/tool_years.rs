//! The years in which tools and shells were first released.

#[cfg(feature = "ai")]
use atuin_client::ai_session::HarnessKind;

/// A tool or shell and the year of its first public release.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolYear {
    pub tool: &'static str,
    pub year: i16,
    pub kind: ToolKind,
}

/// Whether a tool is a program or a shell.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolKind {
    /// A program that the user or an agent runs as a command.
    Program,
    /// A shell, which the user's commands run inside.
    Shell,
}

/// Distinctive tools and shells, ordered by year and then by name.
///
/// Tools that everyone uses, such as `cd` and `ls`, are left out because they say nothing about
/// the user's age.
pub const TOOL_YEARS: &[ToolYear] = &[
    // Written in 1969, and first documented in the Version 1 Unix manual of 1971.
    tool("ed", 1971),
    // First appeared in Version 2 Unix. The First Edition manual of 1971 existed only in print.
    tool("man", 1972),
    tool("grep", 1973),
    tool("dd", 1974),
    tool("sed", 1974),
    tool("bc", 1975),
    tool("emacs", 1976),
    tool("make", 1976),
    tool("vi", 1976),
    tool("awk", 1977),
    tool("m4", 1977),
    shell("csh", 1978),
    tool("more", 1978),
    tool("tex", 1978),
    tool("fortune", 1979),
    shell("sh", 1979),
    tool("tar", 1979),
    tool("rcs", 1982),
    shell("ksh", 1983),
    tool("ping", 1983),
    // First posted to net.sources in 1983.
    shell("tcsh", 1983),
    tool("less", 1984),
    tool("top", 1984),
    tool("xterm", 1984),
    tool("gdb", 1986),
    tool("gnuplot", 1986),
    tool("gcc", 1987),
    tool("perl", 1987),
    tool("screen", 1987),
    tool("traceroute", 1987),
    tool("tclsh", 1988),
    shell("bash", 1989),
    shell("zsh", 1990),
    tool("figlet", 1991),
    tool("python", 1991),
    // Its author dated the first public release, Vim 1.14, to 1991.
    tool("vim", 1991),
    tool("gzip", 1992),
    tool("lynx", 1992),
    tool("lua", 1993),
    tool("java", 1995),
    tool("mutt", 1995),
    tool("mysql", 1995),
    tool("nc", 1995),
    tool("php", 1995),
    tool("ruby", 1995),
    tool("scp", 1995),
    tool("ssh", 1995),
    tool("bzip2", 1996),
    tool("ocaml", 1996),
    tool("psql", 1996),
    tool("rsync", 1996),
    tool("wget", 1996),
    tool("nmap", 1997),
    tool("apt-get", 1998),
    // curl 4.0, the first release under that name.
    tool("curl", 1998),
    tool("openssl", 1998),
    tool("7z", 1999),
    tool("cowsay", 1999),
    tool("gpg", 1999),
    tool("nano", 1999),
    tool("cmake", 2000),
    tool("ffmpeg", 2000),
    tool("svn", 2000),
    tool("ipython", 2001),
    tool("pacman", 2002),
    tool("valgrind", 2002),
    tool("yum", 2002),
    tool("nix", 2003),
    tool("htop", 2004),
    tool("nginx", 2004),
    // The `sqlite3` shell arrived with SQLite 3.0.
    tool("sqlite3", 2004),
    shell("fish", 2005),
    tool("git", 2005),
    tool("hg", 2005),
    tool("puppet", 2005),
    tool("pandoc", 2006),
    shell("powershell", 2006),
    tool("clang", 2007),
    tool("tmux", 2007),
    tool("pip", 2008),
    tool("python3", 2008),
    tool("subl", 2008),
    tool("brew", 2009),
    tool("go", 2009),
    tool("mongo", 2009),
    tool("node", 2009),
    tool("redis-cli", 2009),
    tool("xz", 2009),
    tool("npm", 2010),
    tool("systemctl", 2010),
    tool("vagrant", 2010),
    tool("ansible", 2012),
    tool("bower", 2012),
    tool("elixir", 2012),
    tool("grunt", 2012),
    tool("http", 2012),
    tool("iex", 2012),
    tool("jq", 2012),
    tool("julia", 2012),
    tool("mix", 2012),
    tool("mosh", 2012),
    tool("tsc", 2012),
    tool("webpack", 2012),
    tool("docker", 2013),
    tool("eslint", 2013),
    tool("fzf", 2013),
    tool("gulp", 2013),
    tool("pm2", 2013),
    // Public since 2014, before Rust 1.0.
    tool("cargo", 2014),
    tool("kubectl", 2014),
    tool("pre-commit", 2014),
    tool("swift", 2014),
    tool("terraform", 2014),
    tool("code", 2015),
    tool("jupyter", 2015),
    tool("nvim", 2015),
    tool("tokei", 2015),
    tool("ts-node", 2015),
    shell("xonsh", 2015),
    tool("dotnet", 2016),
    tool("just", 2016),
    tool("rg", 2016),
    tool("yarn", 2016),
    tool("fd", 2017),
    tool("npx", 2017),
    tool("pnpm", 2017),
    tool("prettier", 2017),
    tool("bat", 2018),
    tool("black", 2018),
    tool("deno", 2018),
    tool("dust", 2018),
    tool("hyperfine", 2018),
    tool("podman", 2018),
    tool("poetry", 2018),
    tool("sd", 2018),
    tool("broot", 2019),
    tool("btm", 2019),
    tool("delta", 2019),
    shell("nu", 2019),
    tool("procs", 2019),
    tool("starship", 2019),
    tool("gh", 2020),
    tool("gitui", 2020),
    tool("vite", 2020),
    tool("zoxide", 2020),
    tool("atuin", 2021),
    tool("bun", 2021),
    tool("hx", 2021),
    tool("jj", 2021),
    tool("yt-dlp", 2021),
    tool("zellij", 2021),
    tool("ruff", 2022),
    tool("aider", 2023),
    tool("eza", 2023),
    tool("llm", 2023),
    tool("ollama", 2023),
    // The first public release, 1.0.
    tool("ghostty", 2024),
    // Renamed from `rtx`, which was first released in 2023.
    tool("mise", 2024),
    tool("uv", 2024),
    // Google's Antigravity editor, whose setup offered to install `agy` in November 2025.
    tool("agy", 2025),
    tool("amp", 2025),
    tool("claude", 2025),
    tool("codex", 2025),
    tool("copilot", 2025),
    tool("gemini", 2025),
    // The Kiro CLI, which replaced the Amazon Q Developer CLI in November 2025.
    tool("kiro-cli", 2025),
    tool("opencode", 2025),
    // The pi coding agent, first published to npm in November 2025.
    tool("pi", 2025),
    // Mistral Vibe, released with Devstral 2 in December 2025.
    tool("vibe", 2025),
    // xAI's Grok Build, released in May 2026.
    tool("grok", 2026),
    // Nous Research's Hermes Agent, released in February 2026.
    tool("hermes", 2026),
    // Oh My Pi, a fork of pi that was first published to npm in January 2026.
    tool("omp", 2026),
];

const fn tool(tool: &'static str, year: i16) -> ToolYear {
    ToolYear {
        tool,
        year,
        kind: ToolKind::Program,
    }
}

const fn shell(tool: &'static str, year: i16) -> ToolYear {
    ToolYear {
        tool,
        year,
        kind: ToolKind::Shell,
    }
}

/// A tool that makes its users look young, beyond what its release year says.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct YoungTool {
    pub tool: &'static str,
    /// The raw years that a habit of the tool takes off the raw age, before the age curve.
    ///
    /// Near the middle of the curve, the curve multiplies raw years by up to 5.4. So a habit
    /// of 10 raw years can make the terminal age 40 years younger.
    pub years: f64,
}

/// Trendy modern tools that make their users look young, ordered from the strongest pull to the
/// weakest.
///
/// A habit of one of them takes raw years off the raw age, on top of what the tool's release year
/// does. Each tool is also in [`TOOL_YEARS`].
pub const YOUNG_TOOLS: &[YoungTool] = &[
    young("jj", 10.0),
    young("bun", 9.0),
    young("ghostty", 9.0),
    young("zellij", 9.0),
    young("mise", 8.0),
    young("deno", 6.0),
    young("nu", 6.0),
];

const fn young(tool: &'static str, years: f64) -> YoungTool {
    YoungTool { tool, years }
}

/// The `TOOL_YEARS` entry of the agent that `harness` names, which is the command that runs the
/// agent, or `None` for a harness that Atuin doesn't know.
#[cfg(feature = "ai")]
pub const fn harness_tool(harness: HarnessKind) -> Option<&'static str> {
    match harness {
        HarnessKind::Amp => Some("amp"),
        HarnessKind::Antigravity => Some("agy"),
        HarnessKind::ClaudeCode => Some("claude"),
        HarnessKind::Codex => Some("codex"),
        HarnessKind::Copilot => Some("copilot"),
        HarnessKind::Grok => Some("grok"),
        HarnessKind::Hermes => Some("hermes"),
        HarnessKind::Kiro => Some("kiro-cli"),
        HarnessKind::Omp => Some("omp"),
        HarnessKind::Opencode => Some("opencode"),
        HarnessKind::Pi => Some("pi"),
        HarnessKind::Vibe => Some("vibe"),
        HarnessKind::GeminiApp | HarnessKind::Unknown => None,
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    fn tool_years_are_ordered_by_year_then_name() {
        for pair in TOOL_YEARS.windows(2) {
            let [earlier, later] = pair else {
                unreachable!()
            };
            assert!(
                (earlier.year, earlier.tool) < (later.year, later.tool),
                "{earlier:?} comes before {later:?}"
            );
        }
    }

    #[rstest]
    fn tool_years_has_enough_tools() {
        assert!(TOOL_YEARS.len() >= 90, "{}", TOOL_YEARS.len());
    }

    #[rstest]
    fn tool_years_are_plausible() {
        for tool in TOOL_YEARS {
            assert!((1969..=2026).contains(&tool.year), "{tool:?}");
            assert!(!tool.tool.is_empty() && !tool.tool.contains(char::is_whitespace), "{tool:?}");
        }
    }

    #[rstest]
    fn young_tools_are_known_tools() {
        for young in YOUNG_TOOLS {
            assert!(TOOL_YEARS.iter().any(|tool| tool.tool == young.tool), "{young:?}");
        }
    }

    #[rstest]
    fn young_tools_are_ordered_by_pull() {
        for pair in YOUNG_TOOLS.windows(2) {
            let [stronger, weaker] = pair else {
                unreachable!()
            };
            assert!(stronger.years >= weaker.years, "{stronger:?} comes before {weaker:?}");
            assert!(weaker.years > 0.0, "{weaker:?}");
        }
    }

    #[rstest]
    #[case::cd("cd")]
    #[case::ls("ls")]
    #[case::cat("cat")]
    #[case::echo("echo")]
    #[case::rm("rm")]
    #[case::cp("cp")]
    #[case::mv("mv")]
    #[case::mkdir("mkdir")]
    #[case::pwd("pwd")]
    #[case::clear("clear")]
    #[case::exit("exit")]
    #[case::sudo("sudo")]
    fn universal_tools_are_left_out(#[case] tool: &str) {
        assert!(TOOL_YEARS.iter().all(|entry| entry.tool != tool));
    }

    #[rstest]
    #[case::bash("bash")]
    #[case::zsh("zsh")]
    #[case::fish("fish")]
    #[case::nu("nu")]
    #[case::xonsh("xonsh")]
    #[case::powershell("powershell")]
    fn shells_that_atuin_records_are_listed(#[case] shell: &str) {
        let listed =
            TOOL_YEARS.iter().any(|entry| entry.tool == shell && entry.kind == ToolKind::Shell);
        assert!(listed, "{shell}");
    }

    #[rstest]
    fn the_shells_are_marked() {
        let shells =
            TOOL_YEARS.iter().filter(|entry| entry.kind == ToolKind::Shell).map(|entry| entry.tool);
        itertools::assert_equal(shells, [
            "csh",
            "sh",
            "ksh",
            "tcsh",
            "bash",
            "zsh",
            "fish",
            "powershell",
            "xonsh",
            "nu",
        ]);
    }

    /// Each harness maps to the command that runs it, which is a known program, so that the
    /// user's threads and typed commands of one agent count toward the same tool.
    #[cfg(feature = "ai")]
    #[rstest]
    fn every_harness_maps_to_its_command() {
        use atuin_common::harnesstools::{AnyHarness, Harness as _};

        for harness in AnyHarness::all() {
            let tool = harness_tool(HarnessKind::from(harness));

            assert_eq!(tool, Some(harness.program()), "{}", harness.display_name());
            let known = TOOL_YEARS
                .iter()
                .any(|entry| Some(entry.tool) == tool && entry.kind == ToolKind::Program);
            assert!(known, "{}", harness.display_name());
        }
    }

    /// `man` first appeared in Version 2 Unix, in 1972.
    #[rstest]
    fn man_is_an_old_program() {
        let man = TOOL_YEARS.iter().find(|entry| entry.tool == "man");
        assert_eq!(man, Some(&tool("man", 1972)));
    }
}
