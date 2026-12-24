//! Hands out the notifications that the platform delivers apart from windows.

use std::time::{Duration, SystemTime};

use tracing::debug;

use super::context::Context;
use super::record::{Content, EncodedTree, Notification, Record};
use super::scrubber::{CleanedNotification, Found};
use crate::backend::{
    AppIdentity, Backend, Completeness, Node, Notice, ProcessApp, ReadStats, Role,
};

/// What the tree of a notification counts as having cost. The text of a notification arrives
/// with the notification, so nothing is read.
const NOTICE_READ: ReadStats = ReadStats {
    nodes: 2,
    completeness: Completeness::Complete,
    unknown_roles: 0,
};

/// The element tree of a notification: a window with one paragraph that holds `body`.
///
/// [`Content::of_notice`] builds the content of a notification with this tree.
#[must_use]
fn notice_tree(body: String) -> Node {
    Node {
        role: Role::Window,
        children: vec![Node {
            role: Role::Paragraph,
            text: Some(body),
            ..Node::default()
        }],
        ..Node::default()
    }
}

impl Found {
    /// The tree of a notification whose text is `body`, as capture reads it.
    fn of_notice(body: String) -> Self {
        Self::new(notice_tree(body), Duration::ZERO, NOTICE_READ)
    }
}

impl Content {
    /// The content of a notification whose text is `body`, in the form that capture hands
    /// out. `body` goes in as it is, so it must already be clean.
    #[must_use]
    pub fn of_notice(body: String) -> Self {
        Self {
            tree: EncodedTree::encode(&notice_tree(body)),
            read_time: Duration::ZERO,
            read: NOTICE_READ,
        }
    }
}

/// Hands out `notice`, unless its application is filtered.
///
/// A notice that doesn't name its application takes the name of the application that runs
/// as its process, or else its app id. A notice whose application stays unknown is handed out
/// only when the filter allows every application.
pub async fn notify<B: Backend>(ctx: &mut Context<B>, notice: Notice) {
    let Notice {
        app,
        pid,
        app_id,
        title,
        body,
    } = notice;
    let Some(app) = kept_name(ctx, Declared { app, app_id }, pid).await else {
        return;
    };
    let CleanedNotification { title, content } =
        ctx.scrubber.clean_notification(title, Found::of_notice(body));
    ctx.records.push_back(Record::Notification(Notification {
        app,
        title,
        at: SystemTime::now(),
        content,
    }));
}

/// The application that a notice declares.
struct Declared {
    /// The name of the application, which is empty when the notice doesn't name one.
    app: String,
    /// The platform app id that the notice names besides `app`, if any.
    app_id: Option<String>,
}

/// The name of the application under which capture keeps a notice, or `None` when the filter
/// leaves the notice out.
///
/// The notice declares `declared`, and the process `pid` sent the notice. The name is empty for a
/// notice whose application is unknown.
async fn kept_name<B: Backend>(
    ctx: &mut Context<B>,
    declared: Declared,
    pid: Option<u32>,
) -> Option<String> {
    let Declared { app, app_id } = declared;
    let app_id = app_id.filter(|id| !id.is_empty());
    if !app.is_empty() || app_id.is_some() {
        if !allows_declared(ctx, &app, app_id.as_deref()).await {
            debug!(app, ?app_id, "ignoring a notification of a filtered application");
            return None;
        }
        // The sender chooses what a notification declares, so the process behind the
        // notification is checked too.
        if let Some(pid) = pid
            && !ctx.allows_sender(pid).await
        {
            debug!(app, pid, "ignoring a notification from a filtered application");
            return None;
        }
        if !app.is_empty() {
            return Some(ctx.scrubber.app_name(app));
        }
    }
    if let Some(pid) = pid
        && let ProcessApp::App(sender) = ctx.app_of_sender(pid).await
    {
        let name = ctx.allowed_app_name(&sender).await.map(str::to_owned);
        if name.is_none() {
            debug!(pid, "ignoring a notification from a filtered application");
        }
        return name;
    }
    if let Some(app_id) = app_id {
        return Some(ctx.scrubber.app_name(app_id));
    }
    if !ctx.config.filter.allows_every_app() {
        debug!("ignoring a notification of an unknown application");
        return None;
    }
    Some(app)
}

/// Whether capture may keep a notice that declares the application name `app` and the optional
/// platform identifier `app_id`.
///
/// `app_id`, and an `app` that looks like a reverse-DNS application id, stand for the names that
/// [`Backend::identify_app_id`] finds and for the running applications of the id. For example, a
/// Flatpak application's notifications reach GNOME Shell under the application's id, such as
/// `org.gnome.Fractal`, and users exclude the application by its name. The notice passes only
/// when capture may read an application that goes by every one of these names.
async fn allows_declared<B: Backend>(
    ctx: &mut Context<B>,
    app: &str,
    app_id: Option<&str>,
) -> bool {
    let mut names = Vec::new();
    let app_as_id = (looks_like_app_id(app) && app_id != Some(app)).then_some(app);
    for id in app_id.into_iter().chain(app_as_id) {
        let AppIdentity {
            names: id_names,
            apps,
        } = ctx.backend.identify_app_id(id).await;
        names.extend(id_names);
        for running in apps {
            if ctx.backend.is_left_out(&running) {
                return false;
            }
            let Ok(name) = ctx.app_name(&running).await.map(str::to_owned) else {
                continue;
            };
            if ctx.backend.is_terminal(&running, &name) {
                return false;
            }
            names.push(name);
        }
    }
    let declared = (!app.is_empty()).then_some(app).into_iter().chain(app_id);
    ctx.allows_app_named(declared.chain(names.iter().map(String::as_str)))
}

/// Whether `name` looks like a reverse-DNS application identifier such as `org.gnome.Fractal`.
fn looks_like_app_id(name: &str) -> bool {
    let valid_part = |part: &str| {
        !part.is_empty()
            && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
    };
    name.contains('.') && name.split('.').all(valid_part)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::flatpak("org.gnome.Fractal", true)]
    #[case::desktop_entry("org.telegram.desktop", true)]
    #[case::hyphen_and_underscore("de.schmidhuberj.Flare-beta_2", true)]
    #[case::plain_name("Firefox", false)]
    #[case::version("Firefox 3.5", false)]
    #[case::empty_part("org..Fractal", false)]
    #[case::trailing_dot("Fractal.", false)]
    #[case::path("../org.gnome.Fractal", false)]
    #[case::empty("", false)]
    fn names_that_look_like_app_ids(#[case] name: &str, #[case] expected: bool) {
        assert_eq!(looks_like_app_id(name), expected);
    }
}
