//! AT-SPI D-Bus signal subscription and zero-allocation body decoding.

use std::fmt;
use std::num::NonZeroUsize;

use futures::future;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, SeqAccess, Visitor};
use zbus::zvariant::DynamicType;
use zbus::{MatchRule, MessageStream, ObjectPath, Signature, Variant, message};

use super::super::bus::{App, DBUS, DBUS_PATH, Object, REGISTRY, ROOT_PATH};
use crate::backend::{Cause, Mark};

/// How many signals wait on the listener connection before the connection stops reading.
const MAX_QUEUED_SIGNALS: NonZeroUsize = NonZeroUsize::new(4096).expect("the size is not zero");

/// An event that capture listens for.
struct ListenedEvent {
    /// The event in the registry's own spelling, which tells applications to send it.
    registry: &'static str,
    interface: &'static str,
    member: &'static str,
    /// The first argument of the signal, which AT-SPI calls the detail. `None` matches every
    /// detail.
    detail: Option<&'static str>,
}

impl ListenedEvent {
    /// The rule that makes the bus deliver the signals of this event.
    fn match_rule(&self) -> zbus::Result<MatchRule<'static>> {
        let rule = MatchRule::builder()
            .msg_type(message::Type::Signal)
            .interface(self.interface)
            .member(self.member);
        match self.detail {
            Some(detail) => rule.arg(0, detail),
            None => rule,
        }
        .build()
    }
}

/// The events that capture interprets.
///
/// The bus delivers only these. An application sends many other events, and closing a large
/// window sends thousands of them within a second.
const LISTENED_EVENTS: [ListenedEvent; 11] = [
    ListenedEvent {
        registry: "Window:Create:",
        interface: "org.a11y.atspi.Event.Window",
        member: "Create",
        detail: None,
    },
    ListenedEvent {
        registry: "Window:Activate:",
        interface: "org.a11y.atspi.Event.Window",
        member: "Activate",
        detail: None,
    },
    ListenedEvent {
        registry: "Window:Deactivate:",
        interface: "org.a11y.atspi.Event.Window",
        member: "Deactivate",
        detail: None,
    },
    ListenedEvent {
        registry: "Object:StateChanged:Active",
        interface: "org.a11y.atspi.Event.Object",
        member: "StateChanged",
        detail: Some("active"),
    },
    ListenedEvent {
        registry: "Object:StateChanged:Checked",
        interface: "org.a11y.atspi.Event.Object",
        member: "StateChanged",
        detail: Some("checked"),
    },
    ListenedEvent {
        registry: "Object:StateChanged:Focused",
        interface: "org.a11y.atspi.Event.Object",
        member: "StateChanged",
        detail: Some("focused"),
    },
    ListenedEvent {
        registry: "Object:StateChanged:Showing",
        interface: "org.a11y.atspi.Event.Object",
        member: "StateChanged",
        detail: Some("showing"),
    },
    ListenedEvent {
        registry: "Object:PropertyChange:AccessibleName",
        interface: "org.a11y.atspi.Event.Object",
        member: "PropertyChange",
        detail: Some("accessible-name"),
    },
    ListenedEvent {
        registry: "Object:TextChanged:",
        interface: "org.a11y.atspi.Event.Object",
        member: "TextChanged",
        detail: None,
    },
    ListenedEvent {
        registry: "Object:ChildrenChanged:",
        interface: "org.a11y.atspi.Event.Object",
        member: "ChildrenChanged",
        detail: None,
    },
    ListenedEvent {
        registry: "Document:LoadComplete:",
        interface: "org.a11y.atspi.Event.Document",
        member: "LoadComplete",
        detail: None,
    },
];

/// Opens a dedicated connection to the accessibility bus at `address`, installs all
/// [`LISTENED_EVENTS`] match rules, registers them with the AT-SPI registry, and returns a
/// single FIFO [`MessageStream`].
///
/// Using one stream preserves exact D-Bus arrival order across all event types, so signals
/// such as `Window:Activate` and `Window:Deactivate` are never reordered relative to one
/// another. Using a dedicated connection keeps signal bursts from delaying method replies on
/// the query connection. The stream also yields the replies to the registration calls, which
/// aren't signals.
pub async fn listen(address: &str) -> zbus::Result<MessageStream> {
    let listener =
        zbus::connection::Builder::address(address).max_queued(MAX_QUEUED_SIGNALS).build().await?;
    // The connection drops every message that arrives when no stream is open, so the stream
    // opens before the first match rule lets a signal through.
    let signals = MessageStream::from(&listener);
    future::try_join_all(LISTENED_EVENTS.iter().map(|event| async {
        let rule = event.match_rule()?;
        listener.call_method(Some(DBUS), DBUS_PATH, Some(DBUS), "AddMatch", &rule).await
    }))
    .await?;
    // A fixed-size array would serialize as a struct, which the registry ignores silently.
    let no_properties: &[&str] = &[];
    future::try_join_all(LISTENED_EVENTS.iter().map(|event| {
        let listener = &listener;
        async move {
            listener
                .call_method(
                    Some(REGISTRY),
                    "/org/a11y/atspi/registry",
                    Some(REGISTRY),
                    "RegisterEvent",
                    &(event.registry, no_properties, ""),
                )
                .await
        }
    }))
    .await?;
    Ok(signals)
}

/// The element that a `children-changed:add` signal reports as added inside a window.
///
/// Returns `None` for a signal at a root, because a child that is added at a root is a new
/// window.
pub fn added_child(msg: &zbus::Message, sender: &App) -> Option<Object> {
    // The member is in the header, so other signals skip deserializing their bodies.
    if msg.header().member().is_none_or(|member| member.as_str() != "ChildrenChanged") {
        return None;
    }
    with_fields(msg, sender, |signal| {
        if signal.at_root() {
            None
        } else {
            signal.added_child()
        }
    })
}

/// The kinds of AT-SPI event signals.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EventKind {
    WindowActivate,
    WindowDeactivate,
    WindowCreate,
    WindowOther,
    StateChanged,
    PropertyChange,
    TextChanged,
    ChildrenChanged,
    ObjectOther,
    LoadComplete,
    DocumentOther,
    Other,
}

impl EventKind {
    /// The kind of the signal `member` of the event interface `interface`, without the
    /// interface's `org.a11y.atspi.Event.` prefix.
    fn of(interface: &str, member: &str) -> Self {
        match (interface, member) {
            ("Window", "Activate") => Self::WindowActivate,
            ("Window", "Deactivate") => Self::WindowDeactivate,
            ("Window", "Create") => Self::WindowCreate,
            ("Window", _) => Self::WindowOther,
            ("Object", "StateChanged") => Self::StateChanged,
            ("Object", "PropertyChange") => Self::PropertyChange,
            ("Object", "TextChanged") => Self::TextChanged,
            ("Object", "ChildrenChanged") => Self::ChildrenChanged,
            ("Object", _) => Self::ObjectOther,
            ("Document", "LoadComplete") => Self::LoadComplete,
            ("Document", _) => Self::DocumentOther,
            _ => Self::Other,
        }
    }
}

/// Decoded AT-SPI signal body fields from a `siiv` or `siiva{sv}` payload.
struct SignalBody<'a> {
    detail: &'a str,
    detail1: i32,
    any_data: Option<Variant<'a>>,
}

/// Whether `signature` is a D-Bus structure whose first four fields are `siiv`.
fn is_signal_body_signature(signature: &Signature) -> bool {
    let Signature::Structure(fields) = signature else {
        return false;
    };
    let mut fields = fields.iter();
    matches!(
        (fields.next(), fields.next(), fields.next(), fields.next()),
        (
            Some(Signature::Str),
            Some(Signature::I32),
            Some(Signature::I32),
            Some(Signature::Variant),
        )
    )
}

/// Zero-allocation deserializer seed for AT-SPI `siiv` and `siiva{sv}` signal bodies.
///
/// Reads field 0 as `&str` and field 1 as `i32`, and skips field 2. Decodes field 3 as a
/// [`enum@Variant`] only for `PropertyChange` and `ChildrenChanged` signals that need it, and
/// skips any trailing `properties: a{sv}` via [`IgnoredAny`].
struct SignalBodySeed<'s> {
    signature: &'s Signature,
    kind: EventKind,
}

impl DynamicType for SignalBodySeed<'_> {
    fn signature(&self) -> Signature {
        self.signature.clone()
    }
}

impl<'de> DeserializeSeed<'de> for SignalBodySeed<'_> {
    type Value = SignalBody<'de>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct SignalBodyVisitor {
            kind: EventKind,
        }

        impl<'de> Visitor<'de> for SignalBodyVisitor {
            type Value = SignalBody<'de>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an AT-SPI event signal body")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let detail: &'de str = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                let detail1: i32 = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
                // Skip `detail2`.
                let _: IgnoredAny = seq
                    .next_element()?
                    .ok_or_else(|| serde::de::Error::invalid_length(2, &self))?;
                let needs_any_data = (self.kind == EventKind::PropertyChange
                    && detail == "accessible-name")
                    || (self.kind == EventKind::ChildrenChanged && detail.starts_with("add"));
                let any_data = if needs_any_data {
                    Some(
                        seq.next_element::<Variant<'de>>()?
                            .ok_or_else(|| serde::de::Error::invalid_length(3, &self))?,
                    )
                } else {
                    let _: IgnoredAny = seq
                        .next_element()?
                        .ok_or_else(|| serde::de::Error::invalid_length(3, &self))?;
                    None
                };
                // Skip trailing `properties: a{sv}` when present.
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(SignalBody {
                    detail,
                    detail1,
                    any_data,
                })
            }
        }

        if !is_signal_body_signature(self.signature) {
            return Err(serde::de::Error::custom(
                "AT-SPI signal body signature must start with siiv",
            ));
        }
        deserializer.deserialize_seq(SignalBodyVisitor { kind: self.kind })
    }
}

/// The parts of an AT-SPI signal that capture reads.
pub struct SignalFields<'a> {
    kind: EventKind,
    detail: &'a str,
    detail1: i32,
    any_data: Option<Variant<'a>>,
    pub sender: &'a App,
    path: Option<&'a ObjectPath<'a>>,
}

/// The interface of an AT-SPI event signal without this prefix names the kind of the event.
const EVENT_INTERFACE_PREFIX: &str = "org.a11y.atspi.Event.";

/// Whether `msg` is an AT-SPI event signal, as opposed to a reply or a signal of the bus itself.
pub fn is_event(msg: &zbus::Message) -> bool {
    let header = msg.header();
    header.message_type() == message::Type::Signal
        && header
            .interface()
            .is_some_and(|interface| interface.as_str().starts_with(EVENT_INTERFACE_PREFIX))
}

/// Parses `msg`, which `sender` sent, and hands its parts to `read`.
///
/// Returns `None` for a message that isn't an AT-SPI event signal.
pub fn with_fields<T>(
    msg: &zbus::Message,
    sender: &App,
    read: impl FnOnce(SignalFields<'_>) -> Option<T>,
) -> Option<T> {
    let header = msg.header();
    if header.message_type() != message::Type::Signal {
        return None;
    }
    let interface = header.interface()?.as_str().strip_prefix(EVENT_INTERFACE_PREFIX)?;
    let kind = EventKind::of(interface, header.member()?.as_str());
    let body = msg.body();
    let signature = body.signature();
    if !is_signal_body_signature(signature) {
        return None;
    }
    let (decoded, _) =
        body.data().deserialize_with_seed(SignalBodySeed { signature, kind }).ok()?;
    read(SignalFields {
        kind,
        detail: decoded.detail,
        detail1: decoded.detail1,
        any_data: decoded.any_data,
        sender,
        path: header.path(),
    })
}

/// What a signal says, before the state of the queue weighs in.
#[derive(Debug, PartialEq, Eq)]
pub enum Meaning {
    Activated,
    Deactivated,
    Retitled(String),
    FocusMoved,
    Opened,
    /// A root gained a child: a window, or, in the case of the registry's root, an
    /// application. Some toolkits announce new windows only this way.
    RootGained(Object),
    /// An element inside a window gained or lost children.
    Rearranged,
    Changed(Cause),
    /// An option became checked, or unchecked.
    Marked(Mark),
    /// Elements were shown or hidden.
    Shown,
}

impl SignalFields<'_> {
    pub fn meaning(&self) -> Option<Meaning> {
        let gained = self.gained();
        Some(match (self.kind, self.detail) {
            (EventKind::WindowActivate, _) => Meaning::Activated,
            (EventKind::StateChanged, "active") if gained => Meaning::Activated,
            (EventKind::WindowDeactivate, _) | (EventKind::StateChanged, "active") => {
                Meaning::Deactivated
            }
            (EventKind::PropertyChange, "accessible-name") => {
                Meaning::Retitled(self.title()?.to_owned())
            }
            (EventKind::StateChanged, "focused") if gained => Meaning::FocusMoved,
            (EventKind::WindowCreate, _) => Meaning::Opened,
            (EventKind::ChildrenChanged, added) if added.starts_with("add") && self.at_root() => {
                Meaning::RootGained(self.added_child()?)
            }
            // Ignore root removals so that they stay separate from window content changes.
            // For example, a window closing or an application leaving the registry emits a
            // removal at a root.
            (EventKind::ChildrenChanged, _) if self.at_root() => return None,
            (EventKind::LoadComplete, _) => Meaning::Changed(Cause::Loaded),
            (EventKind::TextChanged, _) => Meaning::Changed(Cause::Edited),
            (EventKind::ChildrenChanged, _) => Meaning::Rearranged,
            (EventKind::StateChanged, "checked") => Meaning::Marked(if gained {
                Mark::Checked
            } else {
                Mark::Unchecked
            }),
            (EventKind::StateChanged, "showing") => Meaning::Shown,
            _ => return None,
        })
    }

    /// The element that sent the signal.
    pub fn source(&self) -> Object {
        let path = self.path.expect("signals carry a path");
        Object::new(self.sender.clone(), path.clone())
    }

    /// Whether the element gained the state that a state change names.
    const fn gained(&self) -> bool {
        self.detail1 == 1
    }

    pub fn at_root(&self) -> bool {
        self.path.is_some_and(|path| path.as_str() == ROOT_PATH)
    }

    /// The element that a `children-changed:add` signal reports as added.
    pub fn added_child(&self) -> Option<Object> {
        if self.kind != EventKind::ChildrenChanged || !self.detail.starts_with("add") {
            return None;
        }
        Object::from_variant(self.any_data.as_ref()?, self.sender)
    }

    /// The new name that a property change of the name reports.
    fn title(&self) -> Option<&str> {
        match self.any_data.as_ref()? {
            Variant::Str(title) => Some(title.as_str()),
            _ => None,
        }
    }
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::sync::LazyLock;

    use futures::StreamExt as _;
    use rstest::rstest;
    use zbus::wire::serialized::Context;
    use zbus::wire::{LE, to_bytes};
    use zbus::{Structure, Type};

    use super::super::super::test_bus::{TestBus, WINDOW_PATH};
    use super::*;

    #[rstest]
    #[tokio::test]
    async fn a_signal_that_arrives_during_registration_reaches_the_stream() {
        let bus = TestBus::start();
        bus.serve_registry().await;
        let mut signals = listen(bus.address()).await.expect("the registration succeeds");
        let activation = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            while let Some(msg) = signals.next().await {
                let msg = msg.expect("the message reads");
                if is_event(&msg) {
                    return msg;
                }
            }
            panic!("the stream ended");
        })
        .await
        .expect("the signal arrives");
        let header = activation.header();
        assert_eq!(header.member().map(|member| member.as_str()), Some("Activate"));
        assert_eq!(header.path().map(|path| path.as_str()), Some(WINDOW_PATH));
    }

    fn sender() -> &'static App {
        static SENDER: LazyLock<App> = LazyLock::new(|| App::new(":1.42"));
        &SENDER
    }

    fn element() -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked("/org/a11y/atspi/accessible/7")
    }

    fn root() -> ObjectPath<'static> {
        ObjectPath::from_static_str_unchecked(ROOT_PATH)
    }

    fn child_variant(path: &str) -> Variant<'static> {
        let reference = Structure::builder()
            .add_field("")
            .add_field(ObjectPath::try_from(path.to_owned()).expect("a valid path"))
            .build()
            .expect("a reference");
        Variant::Structure(reference)
    }

    fn fields<'a>(
        kind: EventKind,
        detail: &'a str,
        detail1: i32,
        any_data: Option<Variant<'a>>,
        path: &'a ObjectPath<'a>,
    ) -> SignalFields<'a> {
        SignalFields {
            kind,
            detail,
            detail1,
            any_data,
            sender: sender(),
            path: Some(path),
        }
    }

    #[rstest]
    #[case::activation(EventKind::WindowActivate, "", 0, Some(Meaning::Activated))]
    #[case::gained_active(EventKind::StateChanged, "active", 1, Some(Meaning::Activated))]
    #[case::lost_active(EventKind::StateChanged, "active", 0, Some(Meaning::Deactivated))]
    #[case::deactivation(EventKind::WindowDeactivate, "", 0, Some(Meaning::Deactivated))]
    #[case::gained_focus(EventKind::StateChanged, "focused", 1, Some(Meaning::FocusMoved))]
    #[case::lost_focus(EventKind::StateChanged, "focused", 0, None)]
    #[case::window_created(EventKind::WindowCreate, "", 0, Some(Meaning::Opened))]
    #[case::loaded(EventKind::LoadComplete, "", 0, Some(Meaning::Changed(Cause::Loaded)))]
    #[case::edited(EventKind::TextChanged, "insert", 0, Some(Meaning::Changed(Cause::Edited)))]
    #[case::rearranged(EventKind::ChildrenChanged, "add", 0, Some(Meaning::Rearranged))]
    #[case::checked(EventKind::StateChanged, "checked", 1, Some(Meaning::Marked(Mark::Checked)))]
    #[case::unchecked(
        EventKind::StateChanged,
        "checked",
        0,
        Some(Meaning::Marked(Mark::Unchecked))
    )]
    #[case::shown(EventKind::StateChanged, "showing", 0, Some(Meaning::Shown))]
    #[case::ignored(EventKind::StateChanged, "selected", 1, None)]
    fn signals_mean_what_capture_needs(
        #[case] kind: EventKind,
        #[case] detail: &str,
        #[case] gained: i32,
        #[case] expected: Option<Meaning>,
    ) {
        let path = element();
        assert_eq!(fields(kind, detail, gained, None, &path).meaning(), expected);
    }

    #[rstest]
    fn root_removal_is_ignored() {
        let path = root();
        assert_eq!(fields(EventKind::ChildrenChanged, "remove", 0, None, &path).meaning(), None);
    }

    #[rstest]
    fn a_root_that_gains_a_child_gains_a_window() {
        let path = root();
        let Some(Meaning::RootGained(window)) =
            fields(EventKind::ChildrenChanged, "add", 0, Some(child_variant("/w/1")), &path)
                .meaning()
        else {
            panic!("no window");
        };
        assert_eq!(window.app().as_str(), ":1.42");
        assert_eq!(window.path(), "/w/1");
    }

    #[rstest]
    #[case::inside_a_window(element(), Some("/w/1"))]
    #[case::at_a_root(root(), None)]
    fn only_a_child_inside_a_window_can_be_an_added_dialog(
        #[case] path: ObjectPath<'static>,
        #[case] expected: Option<&str>,
    ) {
        let signal =
            fields(EventKind::ChildrenChanged, "add", 0, Some(child_variant("/w/1")), &path);
        let added = (!signal.at_root()).then(|| signal.added_child()).flatten();
        assert_eq!(added.as_ref().map(Object::path), expected);
    }

    #[rstest]
    fn a_name_change_carries_the_title() {
        let path = element();
        assert_eq!(
            fields(
                EventKind::PropertyChange,
                "accessible-name",
                0,
                Some(Variant::from("Report.odt")),
                &path,
            )
            .meaning(),
            Some(Meaning::Retitled("Report.odt".to_owned()))
        );
    }

    #[rstest]
    fn body_seed_decodes_four_field_siiv_bodies() {
        type Siiv<'a> = (&'a str, i32, i32, Variant<'a>);
        let payload: Siiv<'_> = ("accessible-name", 0, 0, Variant::from("Report.odt"));
        let data = to_bytes(Context::new(LE, 0), &payload).expect("siiv serializes");
        let (decoded, _) = data
            .deserialize_with_seed(SignalBodySeed {
                signature: Siiv::SIGNATURE,
                kind: EventKind::PropertyChange,
            })
            .expect("siiv deserializes");
        assert_eq!(decoded.detail, "accessible-name");
        assert_eq!(decoded.detail1, 0);
        assert_eq!(decoded.any_data, Some(Variant::from("Report.odt")));

        // StateChanged skips `any_data` without decoding it.
        let state_payload: Siiv<'_> = ("active", 1, 0, Variant::from("unused"));
        let state_data = to_bytes(Context::new(LE, 0), &state_payload).expect("siiv serializes");
        let (decoded, _) = state_data
            .deserialize_with_seed(SignalBodySeed {
                signature: Siiv::SIGNATURE,
                kind: EventKind::StateChanged,
            })
            .expect("state siiv deserializes");
        assert_eq!(decoded.detail, "active");
        assert_eq!(decoded.detail1, 1);
        assert_eq!(decoded.any_data, None);
    }

    #[rstest]
    fn body_seed_decodes_five_field_siiva_sv_bodies() {
        type SiivaSv<'a> = (&'a str, i32, i32, Variant<'a>, HashMap<&'a str, Variant<'a>>);
        let props =
            HashMap::from([("name", Variant::from("ignored")), ("role", Variant::from(7_u32))]);
        let payload: SiivaSv<'_> = ("add", 0, 0, child_variant("/w/9"), props);
        let data = to_bytes(Context::new(LE, 0), &payload).expect("siiva{sv} serializes");
        let (decoded, _) = data
            .deserialize_with_seed(SignalBodySeed {
                signature: SiivaSv::SIGNATURE,
                kind: EventKind::ChildrenChanged,
            })
            .expect("siiva{sv} deserializes");
        assert_eq!(decoded.detail, "add");
        assert_eq!(decoded.detail1, 0);
        let obj = Object::from_variant(decoded.any_data.as_ref().expect("child present"), sender())
            .expect("valid object ref");
        assert_eq!(obj.path(), "/w/9");
    }

    #[rstest]
    #[case::four_field(false)]
    #[case::five_field_with_properties(true)]
    fn with_fields_parses_dbus_signal_messages(#[case] with_properties: bool) {
        let builder =
            zbus::Message::signal(element(), "org.a11y.atspi.Event.Object", "PropertyChange");
        let msg = if with_properties {
            let props: HashMap<&str, Variant<'_>> =
                HashMap::from([("extra", Variant::from(42_i32))]);
            builder
                .build(&("accessible-name", 0_i32, 0_i32, Variant::from("Budget.ods"), props))
                .expect("message builds")
        } else {
            builder
                .build(&("accessible-name", 0_i32, 0_i32, Variant::from("Budget.ods")))
                .expect("message builds")
        };
        let meaning = with_fields(&msg, sender(), |signal| signal.meaning());
        assert_eq!(meaning, Some(Meaning::Retitled("Budget.ods".to_owned())));
    }

    #[rstest]
    fn with_fields_ignores_non_signal_messages_and_non_atspi_interfaces() {
        let method_call = zbus::Message::method_call(element(), "Activate")
            .interface("org.a11y.atspi.Event.Window")
            .build(&("", 0_i32, 0_i32, Variant::from(0)))
            .expect("method call builds");
        assert_eq!(with_fields(&method_call, sender(), |signal| signal.meaning()), None);

        let non_atspi =
            zbus::Message::signal(element(), "org.freedesktop.DBus", "NameOwnerChanged")
                .build(&("", 0_i32, 0_i32, Variant::from(0)))
                .expect("signal builds");
        assert_eq!(with_fields(&non_atspi, sender(), |signal| signal.meaning()), None);
    }

    #[rstest]
    fn with_fields_and_seed_reject_malformed_signatures() {
        let suiv = zbus::Message::signal(element(), "org.a11y.atspi.Event.Window", "Activate")
            .build(&("", 1_u32, 0_i32, Variant::from(0)))
            .expect("suiv message builds");
        assert_eq!(with_fields(&suiv, sender(), |signal| signal.meaning()), None);
        assert!(
            suiv.body()
                .data()
                .deserialize_with_seed(SignalBodySeed {
                    signature: suiv.body().signature(),
                    kind: EventKind::WindowActivate,
                })
                .is_err()
        );

        let ss = zbus::Message::signal(element(), "org.a11y.atspi.Event.Window", "Activate")
            .build(&("a", "b"))
            .expect("ss message builds");
        assert_eq!(with_fields(&ss, sender(), |signal| signal.meaning()), None);
        assert!(
            ss.body()
                .data()
                .deserialize_with_seed(SignalBodySeed {
                    signature: ss.body().signature(),
                    kind: EventKind::WindowActivate,
                })
                .is_err()
        );

        let sii = zbus::Message::signal(element(), "org.a11y.atspi.Event.Window", "Activate")
            .build(&("a", 1_i32, 0_i32))
            .expect("sii message builds");
        assert_eq!(with_fields(&sii, sender(), |signal| signal.meaning()), None);
        assert!(
            sii.body()
                .data()
                .deserialize_with_seed(SignalBodySeed {
                    signature: sii.body().signature(),
                    kind: EventKind::WindowActivate,
                })
                .is_err()
        );

        let empty = zbus::Message::signal(element(), "org.a11y.atspi.Event.Window", "Activate")
            .build(&())
            .expect("empty message builds");
        assert_eq!(with_fields(&empty, sender(), |signal| signal.meaning()), None);
    }

    #[rstest]
    #[case::add_inside_window(element(), "ChildrenChanged", "add", Some("/d/1"))]
    #[case::add_system_inside_window(element(), "ChildrenChanged", "add:system", Some("/d/1"))]
    #[case::add_at_root(root(), "ChildrenChanged", "add", None)]
    #[case::add_system_at_root(root(), "ChildrenChanged", "add:system", None)]
    #[case::remove_inside_window(element(), "ChildrenChanged", "remove", None)]
    #[case::other_member(element(), "StateChanged", "add", None)]
    fn added_child_extracts_only_added_non_root_children(
        #[case] path: ObjectPath<'static>,
        #[case] member: &'static str,
        #[case] detail: &str,
        #[case] expected_path: Option<&str>,
    ) {
        let msg = zbus::Message::signal(path, "org.a11y.atspi.Event.Object", member)
            .build(&(detail, 0_i32, 0_i32, child_variant("/d/1")))
            .expect("signal builds");
        let child = added_child(&msg, sender());
        assert_eq!(child.as_ref().map(Object::path), expected_path);
    }

    #[rstest]
    fn add_system_detail_at_root_and_window_parses_through_with_fields() {
        let root_msg =
            zbus::Message::signal(root(), "org.a11y.atspi.Event.Object", "ChildrenChanged")
                .build(&("add:system", 0_i32, 0_i32, child_variant("/w/sys")))
                .expect("signal builds");
        let root_meaning = with_fields(&root_msg, sender(), |signal| signal.meaning());
        assert_eq!(
            root_meaning,
            Some(Meaning::RootGained(Object::new(
                sender().clone(),
                ObjectPath::from_static_str_unchecked("/w/sys"),
            )))
        );

        let win_msg =
            zbus::Message::signal(element(), "org.a11y.atspi.Event.Object", "ChildrenChanged")
                .build(&("add:system", 0_i32, 0_i32, child_variant("/w/child")))
                .expect("signal builds");
        let win_meaning = with_fields(&win_msg, sender(), |signal| signal.meaning());
        assert_eq!(win_meaning, Some(Meaning::Rearranged));
    }

    #[rstest]
    #[case::two_fields_needs_data(2, EventKind::ChildrenChanged)]
    #[case::three_fields_needs_data(3, EventKind::ChildrenChanged)]
    #[case::two_fields_skips_data(2, EventKind::StateChanged)]
    #[case::three_fields_skips_data(3, EventKind::StateChanged)]
    fn body_seed_never_polls_seq_after_none_on_short_payload(
        #[case] fields: usize,
        #[case] kind: EventKind,
    ) {
        type Siiv<'a> = (&'a str, i32, i32, Variant<'a>);

        /// A `SeqAccess` deserializer that panics if `next_element` is called after `None`.
        struct ShortSeq {
            next: usize,
            len: usize,
            exhausted: bool,
        }

        impl<'de> SeqAccess<'de> for ShortSeq {
            type Error = serde::de::value::Error;

            fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
            where
                T: DeserializeSeed<'de>,
            {
                assert!(!self.exhausted, "SeqAccess::next_element called after returning None");
                if self.next >= self.len {
                    self.exhausted = true;
                    return Ok(None);
                }
                let idx = self.next;
                self.next += 1;
                match idx {
                    0 => seed.deserialize(serde::de::IntoDeserializer::into_deserializer("add")),
                    _ => seed.deserialize(serde::de::IntoDeserializer::into_deserializer(0_i32)),
                }
                .map(Some)
            }
        }

        impl<'de> Deserializer<'de> for ShortSeq {
            type Error = serde::de::value::Error;

            fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
                visitor.visit_seq(self)
            }

            serde::forward_to_deserialize_any! {
                bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
                bytes byte_buf option unit unit_struct newtype_struct seq tuple
                tuple_struct map struct enum identifier ignored_any
            }
        }

        let result = SignalBodySeed {
            signature: Siiv::SIGNATURE,
            kind,
        }
        .deserialize(ShortSeq {
            next: 0,
            len: fields,
            exhausted: false,
        });
        assert!(result.is_err());
    }

    /// Spells `event` the way that the registry does, from the fields of its match rule.
    fn registry_spelling(event: &ListenedEvent) -> String {
        let interface = event.interface.strip_prefix("org.a11y.atspi.Event.").unwrap_or_default();
        let detail: String = event
            .detail
            .unwrap_or_default()
            .split('-')
            .flat_map(|word| {
                let mut chars = word.chars();
                chars.next().map(|first| first.to_ascii_uppercase()).into_iter().chain(chars)
            })
            .collect();
        format!("{interface}:{}:{detail}", event.member)
    }

    #[rstest]
    fn each_listened_event_registers_what_its_rule_matches() {
        for event in &LISTENED_EVENTS {
            assert_eq!(event.registry, registry_spelling(event));
            assert!(event.match_rule().is_ok(), "{} did not build a rule", event.registry);
        }
    }

    #[rstest]
    fn each_listened_event_has_a_kind_of_its_own() {
        for event in &LISTENED_EVENTS {
            let interface =
                event.interface.strip_prefix("org.a11y.atspi.Event.").unwrap_or_default();
            let kind = EventKind::of(interface, event.member);
            assert!(
                !matches!(
                    kind,
                    EventKind::WindowOther
                        | EventKind::ObjectOther
                        | EventKind::DocumentOther
                        | EventKind::Other
                ),
                "{} did not map to a specific kind",
                event.registry
            );
        }
    }
}
