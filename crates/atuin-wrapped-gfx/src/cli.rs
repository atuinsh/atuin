//! The command lines: [`Sidecar`], which atuin runs as a child of itself, and the studio's tools
//! for people and CI.

use std::path::PathBuf;
use std::process::ExitCode;

use crate::look::collage::Card;
use crate::sidecar;

/// `atuin wrapped-gfx`: the shader side-car. `atuin wrapped` runs atuin itself with
/// [`atuin_wrapped_film::COMMAND`].
#[derive(Debug, clap::Args)]
pub struct Sidecar {
    #[command(subcommand)]
    command: SidecarCommand,
}

#[derive(Debug, clap::Subcommand)]
enum SidecarCommand {
    /// Plays the film atuin sends on stdin (the contract, design 01).
    Play(PlayArgs),
    /// Prints what the probe found about this terminal, as JSON.
    Probe(ProbeArgs),
}

impl Sidecar {
    /// Runs the subcommand; the result is the process's exit status, an
    /// [`atuin_wrapped_film::Exit`] code.
    #[must_use]
    pub fn run(self) -> u8 {
        match self.command {
            SidecarCommand::Play(args) => play(&args),
            SidecarCommand::Probe(args) => sidecar::demo::probe(&args),
        }
    }
}

#[cfg(unix)]
fn play(args: &PlayArgs) -> u8 {
    sidecar::play(args)
}

/// Declines at once: the side-car plays on unix terminals only.
#[cfg(not(unix))]
fn play(_args: &PlayArgs) -> u8 {
    use atuin_wrapped_film::wire::DeclineReason;

    sidecar::decline(DeclineReason::Platform, "the shader film plays on unix only")
}

#[derive(Debug, clap::Parser)]
#[command(name = "studio", about = "The film tools of Atuin Wrapped's shader side-car")]
struct Studio {
    #[command(subcommand)]
    command: StudioCommand,
}

#[derive(Debug, clap::Subcommand)]
enum StudioCommand {
    /// Plays a recorded film on this terminal.
    Demo(DemoArgs),
    /// Renders a film's frames without a terminal.
    Record(RecordArgs),
    /// Renders every screen of a film, at rest, to PNG.
    Stills(StillsArgs),
    /// Prints what the probe found about this terminal, as JSON.
    Probe(ProbeArgs),
}

#[derive(Debug, clap::Args)]
pub(crate) struct PlayArgs {
    #[arg(long)]
    pub protocol: u16,
    /// Plays in any terminal that can show the film's images.
    #[arg(long)]
    pub any_terminal: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct DemoArgs {
    pub film: PathBuf,
    #[arg(long, value_enum, default_value_t = ViewerArg::Keys)]
    pub viewer: ViewerArg,
    #[arg(long, default_value_t = 60)]
    pub fps: u8,
    /// Skips the probe's choice of graphics protocol.
    #[arg(long, value_enum, default_value_t = BackendArg::Auto)]
    pub backend: BackendArg,
    /// Writes the play report as JSON.
    #[arg(long)]
    pub report: Option<PathBuf>,
    /// Which kitty replies to ask for: `all` counts an `OK` for every transmit and place.
    #[arg(long, value_enum, default_value_t = AcksArg::Errors)]
    pub acks: AcksArg,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum AcksArg {
    Errors,
    All,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum BackendArg {
    Auto,
    Kitty,
    Sixel,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum ViewerArg {
    Auto,
    Keys,
}

#[derive(Debug, clap::Args)]
pub(crate) struct RecordArgs {
    pub film: PathBuf,
    #[arg(long, value_enum, default_value_t = ViewerArg::Auto)]
    pub viewer: ViewerArg,
    #[arg(long, default_value = "1920x1080")]
    pub size: String,
    #[arg(long, default_value = "120x34")]
    pub grid: String,
    #[arg(long, default_value_t = 60)]
    pub fps: u8,
    #[arg(long, value_enum, default_value_t = FormatArg::Png)]
    pub format: FormatArg,
    /// Stop after this many seconds of film time.
    #[arg(long)]
    pub until: Option<f32>,
    #[arg(long)]
    pub png_dir: Option<PathBuf>,
    /// Allows a software rasterizer (CI).
    #[arg(long)]
    pub software: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub(crate) enum FormatArg {
    Png,
    Rgba,
    KittyZlib,
    KittyRaw,
    Sixel,
}

#[derive(Debug, clap::Args)]
pub(crate) struct StillsArgs {
    pub film: PathBuf,
    /// A directory of every screen; with `--card`, the one PNG.
    #[arg(long)]
    pub out: PathBuf,
    /// Renders only this archetype card's screen, revealing it if the film doesn't.
    #[arg(long, value_enum)]
    pub card: Option<Card>,
    /// With `--card`: ms since the card's flood settled.
    #[arg(long, default_value_t = 4000)]
    pub at: u64,
    #[arg(long, default_value = "1280x800")]
    pub size: String,
    #[arg(long, default_value = "80x24")]
    pub grid: String,
    #[arg(long)]
    pub software: bool,
}

#[derive(Debug, clap::Args)]
pub(crate) struct ProbeArgs {}

/// Runs the studio's subcommand; a usage error exits 2, `--help` exits 0.
pub(crate) fn studio() -> ExitCode {
    use atuin_wrapped_film::Exit;
    use clap::Parser as _;

    let studio = match Studio::try_parse() {
        Ok(studio) => studio,
        Err(err) => {
            let _ = err.print();
            return if err.use_stderr() {
                ExitCode::from(Exit::Usage.code())
            } else {
                ExitCode::SUCCESS
            };
        }
    };
    ExitCode::from(match studio.command {
        StudioCommand::Demo(args) => sidecar::demo::demo(&args),
        StudioCommand::Record(args) => sidecar::demo::record(&args),
        StudioCommand::Stills(args) => sidecar::still::run(&args),
        StudioCommand::Probe(args) => sidecar::demo::probe(&args),
    })
}
