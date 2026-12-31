//! Deterministic synthetic shell history, and the output of commands.
//!
//! The commands are shaped after a real history of 168k lines. A few common commands repeat often,
//! most of the rest are templates with varying arguments, and a small tail is very long or
//! non-ASCII.

use std::fmt::Write as _;
use std::num::NonZeroU64;

use easy_cast::Conv;

/// Endless commands from an xorshift64* generator.
///
/// The `rand` crate's seeded generators can change between its versions. That would change the
/// commands, and results from before and after an upgrade couldn't be compared.
pub struct Corpus(u64);

impl Corpus {
    /// The seed is non-zero because xorshift never leaves the zero state.
    #[must_use]
    pub const fn new(seed: NonZeroU64) -> Self {
        Self(seed.get())
    }

    fn random(&mut self) -> u64 {
        let mut x = self.0;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.0 = x;
        x.wrapping_mul(0x2545_F491_4F6C_DD1D)
    }

    fn below(&mut self, n: usize) -> usize {
        usize::conv(self.random() % u64::conv(n))
    }

    fn pick(&mut self, xs: &[&'static str]) -> &'static str {
        xs[self.below(xs.len())]
    }

    /// Like [`Self::pick`], but favors the front of the list, as real command usage does.
    fn pick_common(&mut self, xs: &[&'static str]) -> &'static str {
        xs[self.below(xs.len()).min(self.below(xs.len()))]
    }

    /// An argument that rarely repeats, so that most templated commands are unique.
    fn arg(&mut self) -> u64 {
        self.random() % 100_000
    }

    fn command(&mut self) -> String {
        match self.below(100) {
            0..=37 => self.pick_common(COMMON).to_string(),
            38..=57 => match self.below(5) {
                0 => format!(
                    "git commit -m '{} {} {}'",
                    self.pick(WORDS),
                    self.pick(WORDS),
                    self.arg()
                ),
                1 => format!("git checkout {}", self.pick(BRANCHES)),
                2 => format!("git push origin {}", self.pick(BRANCHES)),
                3 => format!("git rebase -i HEAD~{}", 1 + self.below(9)),
                _ => format!("git log --oneline -{}", 5 + self.below(20)),
            },
            58..=71 => match self.below(5) {
                0 => format!("vim {}/{}-{}.rs", self.pick(DIRS), self.pick(WORDS), self.arg()),
                1 => format!("cat {}", self.pick(FILES)),
                2 => format!("cp {} {}/", self.pick(FILES), self.pick(DIRS)),
                3 => format!("rm -rf {}", self.pick(DIRS)),
                _ => format!("tar -xzf {}-{}.tar.gz", self.pick(WORDS), self.arg()),
            },
            72..=81 => match self.below(4) {
                0 => format!("cargo run --release -p {}", self.pick(WORDS)),
                1 => format!("npm run {}", self.pick(WORDS)),
                2 => format!("make {}", self.pick(WORDS)),
                _ => {
                    format!("python3 {}.py --{} {}", self.pick(WORDS), self.pick(WORDS), self.arg())
                }
            },
            82..=89 => match self.below(4) {
                0 => format!("ssh {}@{}", self.pick(USERS), self.pick(HOSTS)),
                1 => format!("docker run -it --rm {} bash", self.pick(IMAGES)),
                2 => format!("kubectl get pods -n {}", self.pick(WORDS)),
                _ => format!(
                    "curl -s https://{}/api/{}/{} | jq .{}",
                    self.pick(HOSTS),
                    self.pick(WORDS),
                    self.arg(),
                    self.pick(WORDS)
                ),
            },
            90..=94 => match self.below(3) {
                0 => format!(
                    "grep -rn '{}-{}' {} | head -{}",
                    self.pick(WORDS),
                    self.arg(),
                    self.pick(DIRS),
                    5 + self.below(20)
                ),
                1 => format!("history | grep {}", self.pick(WORDS)),
                _ => format!(
                    "ps aux | grep {} | awk '{{print $2}}' | xargs kill -9",
                    self.pick(WORDS)
                ),
            },
            95..=96 => format!(
                "for f in {}/*.{}; do {} \"$f\" >> {}.log; done && tail -n {} {}.log | sort | \
                 uniq -c | sort -rn",
                self.pick(DIRS),
                self.pick(&["rs", "log", "json", "txt"]),
                self.pick(&["cat", "wc -l", "sha256sum"]),
                self.pick(WORDS),
                10 + self.below(90),
                self.pick(WORDS),
            ),
            97 => {
                let mut cmd = format!("docker run --name {} ", self.pick(WORDS));
                for _ in 0..6 + self.below(10) {
                    let _ = write!(
                        cmd,
                        "-e {}_{}={} ",
                        self.pick(WORDS).to_uppercase(),
                        self.pick(WORDS).to_uppercase(),
                        self.arg(),
                    );
                }
                let _ = write!(
                    cmd,
                    "-v {}:{} {} {} --{} {}",
                    self.pick(DIRS),
                    self.pick(DIRS),
                    self.pick(IMAGES),
                    self.pick(WORDS),
                    self.pick(WORDS),
                    self.pick(WORDS),
                );
                cmd
            }
            _ => match self.below(3) {
                0 => format!("echo 'déjà vu {}'", self.pick(WORDS)),
                1 => format!("vim メモ-{}.md", self.pick(WORDS)),
                _ => format!("git commit -m 'améliorer {}'", self.pick(WORDS)),
            },
        }
    }
}

impl Iterator for Corpus {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        Some(self.command())
    }
}

/// Endless lines of output, as programs write them to a terminal.
///
/// The lines have no line ending. About half of them are colored, and none of them holds a
/// credential.
pub struct OutputLines(Corpus);

impl OutputLines {
    #[must_use]
    pub const fn new(seed: NonZeroU64) -> Self {
        Self(Corpus::new(seed))
    }

    /// The first lines that hold at least `bytes` bytes together, each with `line_ending`.
    #[must_use]
    pub fn text(self, bytes: usize, line_ending: &str) -> String {
        let mut text = String::with_capacity(bytes + 256);
        for line in self {
            if text.len() >= bytes {
                break;
            }
            text.push_str(&line);
            text.push_str(line_ending);
        }
        text
    }

    fn line(&mut self) -> String {
        let corpus = &mut self.0;
        match corpus.below(10) {
            0 | 1 => format!(
                "\x1b[1m\x1b[32m   Compiling\x1b[0m {}-{} v0.{}.{} (/home/user/src/project/{})",
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.below(30),
                corpus.below(20),
                corpus.pick(WORDS),
            ),
            2 | 3 => format!(
                "test {}::tests::{}_{}_{} ... \x1b[32mok\x1b[m",
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.arg(),
            ),
            4 => format!(
                "\x1b[35m{}/{}\x1b[m\x1b[36m:\x1b[m\x1b[32m{}\x1b[m\x1b[36m:\x1b[m    let {} = \
                 \x1b[1;31m{}\x1b[m.{}();",
                corpus.pick(DIRS),
                corpus.pick(FILES),
                corpus.arg(),
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.pick(WORDS),
            ),
            5 => format!(
                "-rw-r--r--  1 {} staff {:>8} Dec {:>2} 10:{:02} {}",
                corpus.pick(USERS),
                corpus.arg(),
                1 + corpus.below(28),
                corpus.below(60),
                corpus.pick(FILES),
            ),
            6 | 7 => format!(
                "2026-01-01T00:{:02}:{:02}Z  INFO {}::{}: handled request path=/api/{}/{} \
                 status=200 elapsed={}us",
                corpus.below(60),
                corpus.below(60),
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.pick(WORDS),
                corpus.arg(),
                corpus.arg(),
            ),
            8 => format!(
                "{{\"id\": {}, \"host\": \"{}\", \"service\": \"{}\", \"image\": \"{}\"}}",
                corpus.arg(),
                corpus.pick(HOSTS),
                corpus.pick(WORDS),
                corpus.pick(IMAGES),
            ),
            _ => match corpus.below(4) {
                0 => String::new(),
                1 => format!("✓ {} terminé — 完了 {}", corpus.pick(WORDS), corpus.arg()),
                2 => format!("\t{}\t{}\t{}", corpus.arg(), corpus.arg(), corpus.pick(WORDS)),
                _ => format!("    {}", corpus.command()),
            },
        }
    }
}

impl Iterator for OutputLines {
    type Item = String;

    fn next(&mut self) -> Option<String> {
        Some(self.line())
    }
}

const COMMON: &[&str] = &[
    "ls",
    "git status",
    "ls -la",
    "git diff",
    "cd ..",
    "git pull",
    "git push",
    "cargo build",
    "cargo test",
    "make",
    "pwd",
    "clear",
    "git log",
    "npm install",
    "npm test",
    "docker ps",
    "cargo check",
    "git stash",
    "git stash pop",
    "docker compose up",
    "docker compose up -d",
    "docker compose down",
    "cargo run",
    "yarn dev",
    "kubectl get pods",
    "git checkout main",
    "git rebase main",
    "brew update",
    "htop",
    "vim .",
    "code .",
    "make test",
    "python3 -m http.server",
    "nvim",
    "history",
    "df -h",
    "du -sh .",
    "uptime",
    "exit",
];

const WORDS: &[&str] = &[
    "server", "client", "config", "search", "index", "daemon", "history", "sync", "auth", "user",
    "session", "record", "import", "export", "test", "bench", "release", "deploy", "backup",
    "cache", "worker", "queue", "metrics", "logs",
];

const DIRS: &[&str] = &[
    "~/src/project",
    "./crates",
    "/tmp/scratch",
    "~/dotfiles",
    "./scripts",
    "../backend",
    "./src",
    "~/notes",
    "/var/log",
    "./ui",
];

const FILES: &[&str] = &[
    "main.rs",
    "lib.rs",
    "config.toml",
    "README.md",
    "Cargo.toml",
    "notes.md",
    "test.py",
    "deploy.sh",
    "data.json",
    "schema.sql",
];

const BRANCHES: &[&str] =
    &["main", "develop", "feature/search", "fix/sync-timeout", "chore/deps", "release-18"];

const HOSTS: &[&str] =
    &["prod-web-01", "staging.internal", "db.example.com", "api.example.com", "10.0.0.42"];

const USERS: &[&str] = &["root", "deploy", "ellie", "admin"];

const IMAGES: &[&str] = &["ubuntu:24.04", "postgres:16", "redis:7", "alpine", "rust:1.97"];

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;
    use crate::secrets::Redactor;

    #[rstest]
    fn output_holds_no_credentials(#[values(1, 42, 1_000)] seed: u64) {
        let seed = NonZeroU64::new(seed).expect("the seed isn't zero");
        let text = OutputLines::new(seed).text(256 * 1024, "\n");
        assert_eq!(Redactor::default().redact(&text), text);
    }
}
