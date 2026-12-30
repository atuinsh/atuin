//! Helper process execution, app discovery, and Accessibility permission checks.

use std::ffi::OsStr;
use std::io::{self, Read as _};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};

use atuin_client::settings::Settings;
use atuin_daemon::grpc::desktop_capture::pb::{State, StatusReply};
use atuin_daemon::{HELPER_NAME, Signing, helper_path};
use atuin_desktop_capture::link::process::{
    APPS_RECORD_FD_VARIABLE, AppsRecord, COMMAND_VARIABLE, CaptureExit,
};
use eyre::{Result, WrapErr as _, bail};

use crate::error::Refusal;
use crate::i18n::fl;

/// The `atuin` command that runs the helper's `apps` and `doctor`. The helper's hints name this
/// command.
const USER_COMMAND: &str = "atuin desktop-capture";

/// Finds the helper to run.
///
/// With `signing`, this is the signed copy of the helper, because the Accessibility permission
/// belongs to that copy. Without a certificate, this fails, because a run of the shipped helper
/// would add a row of its own to System Settings' list of programs that ask for the permission.
async fn helper_program(settings: &Settings, signing: Option<&Signing>) -> Result<PathBuf> {
    let path = helper_path(settings);
    let Some(signing) = signing else {
        return Ok(path);
    };
    if !path.exists() {
        return Err(helper_missing(&path));
    }
    let copy =
        signing.signed_copy(&path).await.wrap_err(fl!("desktop-capture-signing-copy-failed"))?;
    copy.ok_or_else(|| Refusal(fl!("desktop-capture-certificate-missing")).into())
}

fn helper_missing(path: &Path) -> eyre::Report {
    let path = path.display().to_string();
    Refusal(fl!("desktop-capture-helper-missing", path = path)).into()
}

/// The error for a helper at `path` that did not start.
fn spawn_failed(path: &Path, err: io::Error) -> eyre::Report {
    if err.kind() == io::ErrorKind::NotFound {
        return helper_missing(path);
    }
    let path = path.display().to_string();
    eyre::Report::new(err).wrap_err(fl!("desktop-capture-helper-failed", path = path))
}

/// Runs the helper with `args` and the terminal of this process, exiting with the helper's status
/// on failure.
///
/// The helper's hints name the commands of `atuin`.
pub async fn run_helper<I>(settings: &Settings, args: I) -> Result<()>
where
    I: IntoIterator,
    I::Item: AsRef<OsStr>,
{
    let status = HelperCommand::new(settings, args).await?.status()?;
    exit_unless_succeeded(status);
    Ok(())
}

/// Runs the helper's `apps` command with the terminal of this process and returns the suggested
/// applications.
///
/// Exits with the helper's status on failure, and returns `None` when the helper found nothing to
/// suggest.
pub async fn find_apps(settings: &Settings) -> Result<Option<AppsRecord>> {
    let mut helper = HelperCommand::new(settings, ["apps"]).await?;
    let (mut reader, writer) = io::pipe().wrap_err(fl!("desktop-capture-apps-pipe-failed"))?;
    pass_writer(&mut helper.command, &writer)?;
    let mut child = helper.spawn()?;
    // The read ends once every copy of the writer is closed, so this process closes its own
    // copy before the read.
    drop(writer);
    let mut record = String::new();
    let read = reader.read_to_string(&mut record);
    let status = child.wait().wrap_err(fl!("desktop-capture-apps-wait-failed"))?;
    exit_unless_succeeded(status);
    read.wrap_err(fl!("desktop-capture-apps-read-failed"))?;
    if record.is_empty() {
        return Ok(None);
    }
    let record = serde_json::from_str(&record).wrap_err(fl!("desktop-capture-apps-read-failed"))?;
    Ok(Some(record))
}

/// Lets the helper that `command` starts inherit `writer`, and names the writer's file
/// descriptor in [`APPS_RECORD_FD_VARIABLE`].
///
/// The writer stays open in children that this process starts before it closes the writer, so
/// the caller starts only the helper in between.
#[cfg(unix)]
fn pass_writer(command: &mut Command, writer: &io::PipeWriter) -> Result<()> {
    use std::os::fd::AsRawFd as _;

    rustix::io::fcntl_setfd(writer, rustix::io::FdFlags::empty())
        .wrap_err(fl!("desktop-capture-apps-pipe-failed"))?;
    command.env(APPS_RECORD_FD_VARIABLE, writer.as_raw_fd().to_string());
    Ok(())
}

/// Leaves the helper without a writer, so the helper prints the setting for the user to copy.
// TODO: pass the pipe's handle on Windows once the helper captures there.
#[cfg(not(unix))]
fn pass_writer(_: &mut Command, _: &io::PipeWriter) -> Result<()> {
    Ok(())
}

/// A command that runs the helper with the terminal of this process.
struct HelperCommand {
    /// The helper, which the errors of a failed start name.
    path: PathBuf,
    command: Command,
}

impl HelperCommand {
    /// The command that runs the helper with `args`, whose hints name the commands of `atuin`.
    async fn new<I>(settings: &Settings, args: I) -> Result<Self>
    where
        I: IntoIterator,
        I::Item: AsRef<OsStr>,
    {
        let path = helper_program(settings, Signing::for_platform().as_ref()).await?;
        let mut command = Command::new(&path);
        command.args(args).env(COMMAND_VARIABLE, USER_COMMAND);
        Ok(Self { path, command })
    }

    /// Runs the helper and waits until it exits.
    fn status(mut self) -> Result<ExitStatus> {
        self.command.status().map_err(|err| spawn_failed(&self.path, err))
    }

    fn spawn(mut self) -> Result<Child> {
        self.command.spawn().map_err(|err| spawn_failed(&self.path, err))
    }
}

/// Exits as the helper exited, when the helper failed. The helper told the user why already.
fn exit_unless_succeeded(status: ExitStatus) {
    if !status.success() {
        std::process::exit(status.code().unwrap_or(1));
    }
}

/// Whether the helper has the Accessibility permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HelperAccess {
    Granted,
    Denied,
}

impl HelperAccess {
    /// The access that the exit code of the helper's `access check` stands for, if any.
    fn from_exit_code(code: Option<i32>) -> Option<Self> {
        match code? {
            0 => Some(Self::Granted),
            code => match CaptureExit::from_code(code)? {
                CaptureExit::NeedsPermission => Some(Self::Denied),
                CaptureExit::NoDesktop => None,
            },
        }
    }
}

/// The helper that capture runs now, together with whether the signing certificate exists on
/// platforms that sign the helper.
pub struct InstalledHelper {
    pub path: PathBuf,
    pub certificate: Option<bool>,
    /// Whether `path` is the signed copy, which is the only helper whose permission matters on
    /// platforms that sign the helper.
    pub signed_copy: bool,
}

/// Finds the helper that capture runs now without creating or re-signing a copy.
pub async fn installed_helper(settings: &Settings, signing: Option<&Signing>) -> InstalledHelper {
    let Some(signing) = signing else {
        return InstalledHelper {
            path: helper_path(settings),
            certificate: None,
            signed_copy: false,
        };
    };
    let has_certificate = signing.has_certificate().await;
    if has_certificate
        && let Ok(copy) = signing.signed_helper().await
        && tokio::fs::try_exists(&copy).await.unwrap_or(false)
    {
        return InstalledHelper {
            path: copy,
            certificate: Some(true),
            signed_copy: true,
        };
    }
    InstalledHelper {
        path: helper_path(settings),
        certificate: Some(has_certificate),
        signed_copy: false,
    }
}

/// Explains why capture is waiting for permission when a signed helper platform lacks a
/// certificate.
pub async fn permission_note(reply: &StatusReply) -> Option<String> {
    let signing = Signing::for_platform()?;
    let unsigned = reply.state() == State::NeedsPermission && !signing.has_certificate().await;
    unsigned.then(|| fl!("desktop-capture-status-unsigned"))
}

/// Checks whether the helper has the Accessibility permission, without asking for it.
///
/// The check runs the signed copy of the helper, and signs the copy again when it is out of date.
///
/// # Errors
///
/// Fails when the helper does not start, and when the helper fails in a way that says nothing
/// about the permission.
pub async fn helper_access(settings: &Settings, signing: &Signing) -> Result<HelperAccess> {
    helper_access_at(&helper_program(settings, Some(signing)).await?).await
}

/// The name under which System Settings lists the helper that asks for the Accessibility
/// permission.
pub async fn helper_name(signing: &Signing) -> String {
    signing.helper_name().await.unwrap_or_else(|_| HELPER_NAME.to_owned())
}

/// Checks whether the helper at `path` has the Accessibility permission, without asking for it.
///
/// # Errors
///
/// Fails as [`helper_access`] fails.
pub async fn helper_access_at(path: &Path) -> Result<HelperAccess> {
    let status = tokio::process::Command::new(path)
        .args(["access", "check"])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await
        .map_err(|err| spawn_failed(path, err))?;
    HelperAccess::from_exit_code(status.code()).ok_or_else(|| {
        eyre::eyre!(fl!("desktop-capture-access-check-failed", status = status.to_string()))
    })
}

/// A helper that asks the user for the Accessibility permission.
///
/// Dropping the request stops the helper. When `atuin` is killed and the request is never dropped,
/// the helper stops once this process exits.
#[derive(Debug)]
pub struct AccessRequest {
    child: tokio::process::Child,
    /// The other end of the helper's stdin. The helper exits once every copy of this end closes.
    /// The system closes this process's copy when this process exits.
    _stdin: tokio::process::ChildStdin,
}

impl AccessRequest {
    /// Waits until the user grants the permission.
    ///
    /// # Errors
    ///
    /// Fails when the helper ends without the grant.
    pub async fn granted(&mut self) -> Result<()> {
        let status =
            self.child.wait().await.wrap_err(fl!("desktop-capture-access-request-wait"))?;
        ensure_exited_cleanly(status)
    }

    fn spawn(mut command: tokio::process::Command) -> io::Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .kill_on_drop(true)
            .spawn()?;
        // `Child::wait` closes the stdin that the child holds, so the request keeps stdin apart.
        let stdin =
            child.stdin.take().ok_or_else(|| io::Error::other("the helper doesn't have stdin"))?;
        Ok(Self {
            child,
            _stdin: stdin,
        })
    }
}

fn ensure_exited_cleanly(status: ExitStatus) -> Result<()> {
    if !status.success() {
        bail!(fl!("desktop-capture-access-request-failed", status = status.to_string()));
    }
    Ok(())
}

/// Starts the helper's request for the Accessibility permission using the signed copy prepared by
/// `signing`.
///
/// # Errors
///
/// Fails when the helper does not start.
pub async fn request_access(settings: &Settings, signing: &Signing) -> Result<AccessRequest> {
    let path = helper_program(settings, Some(signing)).await?;
    let mut command = tokio::process::Command::new(&path);
    command.args(["access", "request", "--until-stdin-closes"]);
    AccessRequest::spawn(command).map_err(|err| spawn_failed(&path, err))
}

#[cfg(test)]
mod tests {
    use rstest::{fixture, rstest};
    use tempfile::TempDir;

    use super::*;

    /// A shipped helper in a temporary directory, settings that point at the helper, and signing
    /// files in the same directory without a certificate.
    struct Unsigned {
        dir: TempDir,
        settings: Settings,
        signing: Signing,
    }

    impl Unsigned {
        fn shipped(&self) -> PathBuf {
            self.dir.path().join(HELPER_NAME)
        }
    }

    #[fixture]
    fn unsigned() -> Unsigned {
        let dir = tempfile::tempdir().unwrap();
        let shipped = dir.path().join(HELPER_NAME);
        std::fs::write(&shipped, "helper").unwrap();
        let mut settings = Settings::utc();
        settings.desktop_capture.helper_path = Some(shipped);
        let signing = Signing::in_dir(dir.path().join("signing"));
        Unsigned {
            dir,
            settings,
            signing,
        }
    }

    /// With signing and without a certificate, the client refuses to run the shipped helper.
    #[rstest]
    #[tokio::test]
    async fn signing_without_a_certificate_refuses_the_shipped_helper(unsigned: Unsigned) {
        let err = helper_program(&unsigned.settings, Some(&unsigned.signing)).await.unwrap_err();

        assert!(err.downcast_ref::<Refusal>().is_some(), "{err:?}");
        assert!(err.to_string().contains("atuin setup"), "{err}");
    }

    #[rstest]
    #[tokio::test]
    async fn without_signing_the_shipped_helper_runs(unsigned: Unsigned) {
        let program = helper_program(&unsigned.settings, None).await.unwrap();

        assert_eq!(program, unsigned.shipped());
    }

    /// Without a certificate, the installed helper is the shipped helper, which isn't the signed
    /// copy whose permission matters.
    #[rstest]
    #[tokio::test]
    async fn without_a_certificate_the_installed_helper_is_not_the_signed_copy(unsigned: Unsigned) {
        let installed = installed_helper(&unsigned.settings, Some(&unsigned.signing)).await;

        assert_eq!(installed.path, unsigned.shipped());
        assert_eq!(installed.certificate, Some(false));
        assert!(!installed.signed_copy);
    }

    #[rstest]
    #[case::granted(Some(0), Some(HelperAccess::Granted))]
    #[case::denied(Some(3), Some(HelperAccess::Denied))]
    #[case::failed(Some(1), None)]
    #[case::killed(None, None)]
    fn the_exit_code_says_whether_the_helper_has_access(
        #[case] code: Option<i32>,
        #[case] expected: Option<HelperAccess>,
    ) {
        assert_eq!(HelperAccess::from_exit_code(code), expected);
    }

    /// Whether the process `pid` is still running. A zombie has stopped, and is waiting only to be
    /// reaped.
    #[cfg(target_os = "linux")]
    fn runs(pid: u32) -> bool {
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
        // The state follows the parenthesized name of the program.
        stat.rsplit_once(") ").is_some_and(|(_, rest)| !rest.starts_with('Z'))
    }

    /// Leaving the permission page drops the request, which must stop the helper.
    #[cfg(target_os = "linux")]
    #[rstest]
    #[tokio::test]
    async fn dropping_a_request_stops_the_helper() {
        let mut command = tokio::process::Command::new("sleep");
        command.arg("60");
        let request = AccessRequest::spawn(command).unwrap();
        let pid = request.child.id().unwrap();
        assert!(runs(pid));

        drop(request);

        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while runs(pid) && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert!(!runs(pid), "the helper still runs");
    }

    /// The helper's stdin stays open while setup waits for the grant, because a helper that
    /// watches stdin would otherwise stop waiting at once.
    #[cfg(unix)]
    #[rstest]
    #[tokio::test]
    async fn stdin_stays_open_while_setup_waits() {
        // `cat` exits once its stdin closes.
        let mut request = AccessRequest::spawn(tokio::process::Command::new("cat")).unwrap();

        let waited =
            tokio::time::timeout(std::time::Duration::from_millis(300), request.granted()).await;

        assert!(waited.is_err(), "the helper exited: {waited:?}");
    }
}
