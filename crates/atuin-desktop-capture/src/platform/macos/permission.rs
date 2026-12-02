//! The Accessibility permission: whether macOS trusts this process to use the AX API, how long
//! the trust lasts, and the alert that asks for it.

use std::process::Stdio;
use std::ptr;

use core_foundation::base::TCFType;
use core_foundation::boolean::CFBoolean;
use core_foundation::dictionary::CFDictionary;
use core_foundation::string::CFString;
use objc2::rc::autoreleasepool;
use objc2_app_kit::NSRunningApplication;
use objc2_foundation::NSString;

use super::element::{Element, Pid};
use super::reader::Reader;
use super::{ffi, quirks};
use crate::readiness::AccessLifetime;
use crate::{Limits, render};

const OPEN: &str = "/usr/bin/open";
const CODESIGN: &str = "/usr/bin/codesign";

/// Whether to show the system's dialog that asks the user for the permission.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Prompt {
    Show,
    Skip,
}

pub fn is_trusted(prompt: Prompt) -> bool {
    match prompt {
        Prompt::Skip => {
            // SAFETY: passing null checks trust without prompting and avoids allocating a
            // dictionary.
            unsafe { ffi::AXIsProcessTrustedWithOptions(ptr::null()) != 0 }
        }
        Prompt::Show => {
            // SAFETY: `kAXTrustedCheckOptionPrompt` is a constant symbol for the life of the
            // process.
            let key_ref = unsafe { ffi::kAXTrustedCheckOptionPrompt };
            // SAFETY: `key_ref` is a valid constant string for the lifetime of the process.
            let key = unsafe { CFString::wrap_under_get_rule(key_ref) };
            let show = CFBoolean::true_value();
            let options = CFDictionary::from_CFType_pairs(&[(key.as_CFType(), show.as_CFType())]);
            // SAFETY: `options` is a live dictionary.
            unsafe { ffi::AXIsProcessTrustedWithOptions(options.as_concrete_TypeRef()) != 0 }
        }
    }
}

/// The settings pane that lists the programs with the Accessibility permission.
const SETTINGS_PANE: &str =
    "x-apple.systempreferences:com.apple.preference.security?Privacy_Accessibility";

/// Opens the settings pane in which the user grants the permission.
pub fn open_settings() {
    let _ = std::process::Command::new(OPEN)
        .arg(SETTINGS_PANE)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
}

/// Reads how long the permission lasts from the code signature of the running executable,
/// which macOS matches a granted permission against.
pub fn access_lifetime() -> AccessLifetime {
    let Ok(exe) = atuin_common::os::process::current_exe() else {
        return AccessLifetime::Unknown;
    };
    let Ok(output) = std::process::Command::new(CODESIGN)
        .args(["-d", "-r-", "--"])
        .arg(exe)
        .stdin(Stdio::null())
        .output()
    else {
        return AccessLifetime::Unknown;
    };
    if !output.status.success() {
        return AccessLifetime::Unknown;
    }
    parse_access_lifetime(&output.stdout, &output.stderr)
}

/// Parses the output streams of `codesign -d -r-` to determine whether the signature is ad-hoc
/// or durable.
///
/// An ad-hoc signature identifies the binary by its `cdhash` requirement.
fn parse_access_lifetime(stdout: &[u8], stderr: &[u8]) -> AccessLifetime {
    // The tool prints the requirement to either stream, depending on its version.
    for stream in [stdout, stderr] {
        let text = String::from_utf8_lossy(stream);
        if let Some(requirement) =
            text.lines().find_map(|line| line.split_once("designated => ").map(|(_, req)| req))
        {
            // An ad-hoc signature identifies the program by the hash of this build.
            return if requirement.contains("cdhash") {
                AccessLifetime::ThisBuild
            } else {
                AccessLifetime::Durable
            };
        }
    }
    AccessLifetime::Unknown
}

/// Closes the alert that asks whether `program` may control the computer, once `program` has the
/// permission.
///
/// Leaves the agent of the alert alone when the agent shows an alert about another program, and
/// when the agent's windows can't be read.
///
/// - **Differs:** the alert stays open after the user grants the permission in System
///   Settings. Setup opens System Settings at the same moment that the alert appears, so the
///   alert waits behind System Settings, and the user finds it later.
/// - **Observed:** on macOS 13.7.4, the alert stayed open after the grant. The agent quits
///   when it is asked to, as other applications do.
pub fn close_permission_alert(program: &str) {
    autoreleasepool(|_| {
        let id = NSString::from_str(quirks::PERMISSION_ALERT);
        let running = NSRunningApplication::runningApplicationsWithBundleIdentifier(&id);
        for index in 0..running.count() {
            let app = running.objectAtIndex(index);
            let mut windows = Element::application(Pid::new(app.processIdentifier()))
                .elements("AXWindows")
                .peekable();
            let about_program = |window: Element| {
                Reader::read_window(&window, Limits::default(), None)
                    .is_some_and(|read| render(&read.root, usize::MAX).text.contains(program))
            };
            // An empty list can also mean that the AX call failed.
            if windows.peek().is_some() && windows.all(about_program) {
                let quit = app.terminate();
                tracing::debug!(quit, "asked the permission alert to quit");
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::adhoc_stdout(
        b"designated => cdhash H\"0123456789abcdef\"\n",
        b"",
        AccessLifetime::ThisBuild
    )]
    #[case::durable_stderr(
        b"",
        b"Executable=/path\ndesignated => identifier \"sh.atuin.desktop-capture\" and certificate leaf = H\"abcd\"\n",
        AccessLifetime::Durable
    )]
    #[case::missing(b"Executable=/path\n", b"", AccessLifetime::Unknown)]
    fn parses_codesign_designated_requirement(
        #[case] stdout: &[u8],
        #[case] stderr: &[u8],
        #[case] expected: AccessLifetime,
    ) {
        assert_eq!(parse_access_lifetime(stdout, stderr), expected);
    }
}
