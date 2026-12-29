//! Deterministic synthetic shell history.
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
