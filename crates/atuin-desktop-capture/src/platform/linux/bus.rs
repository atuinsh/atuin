//! The calls that the backend makes on the accessibility bus, and the names that it calls by.

use std::borrow::Borrow;
use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;
use std::time::Duration;

use futures::future;
use serde::de::{DeserializeSeed, Deserializer, IgnoredAny, MapAccess, SeqAccess, Visitor};
use serde::ser::{SerializeMap, Serializer};
use serde::{Deserialize, Serialize};
use zbus::message::Body;
use zbus::zvariant::{DynamicDeserialize, DynamicType};
use zbus::{Connection, ObjectPath, OwnedObjectPath, Signature, Type, Variant};

use super::roles::AtspiRole;
use crate::backend::Error;
use crate::layout::Rect;

const ACCESSIBLE: &str = "org.a11y.atspi.Accessible";
const APPLICATION: &str = "org.a11y.atspi.Application";
const CACHE: &str = "org.a11y.atspi.Cache";
const COLLECTION: &str = "org.a11y.atspi.Collection";
const COMPONENT: &str = "org.a11y.atspi.Component";
const DOCUMENT: &str = "org.a11y.atspi.Document";
const TEXT: &str = "org.a11y.atspi.Text";
const PROPERTIES: &str = "org.freedesktop.DBus.Properties";

/// The bus daemon, which knows the process behind every connection.
pub const DBUS: &str = "org.freedesktop.DBus";
pub const DBUS_PATH: &str = "/org/freedesktop/DBus";

pub const ROOT_PATH: &str = "/org/a11y/atspi/accessible/root";
/// The path that AT-SPI uses for a missing object. A top-level object may report this path as
/// its parent.
pub const NULL_PATH: &str = "/org/a11y/atspi/null";
pub const REGISTRY: &str = "org.a11y.atspi.Registry";
const CACHE_PATH: &str = "/org/a11y/atspi/cache";

/// The longest that one call may take. A hung application doesn't answer any calls.
pub const CALL_TIMEOUT: Duration = Duration::from_secs(1);
/// How many elements are queried at once. More than this gains little speed.
pub const IN_FLIGHT: usize = 32;

/// The relation from an element to the element that labels it.
const RELATION_LABELLED_BY: u32 = 2;
/// The relation from a window to the document that the window shows.
const RELATION_EMBEDS: u32 = 13;
const MATCH_ALL: i32 = 1;
/// The order in which a Collection query walks: depth first, children in their own order.
const SORT_CANONICAL: u32 = 1;
/// The coordinates of the whole screen, as opposed to those of the window.
const SCREEN: u32 = 0;

impl From<zbus::Error> for Error {
    fn from(error: zbus::Error) -> Self {
        Self::Platform(error.into())
    }
}

/// Whether `error` is an application's permanent answer that it lacks the interface, property,
/// or method that a call asked for.
///
/// `UnknownObject` is excluded because a starting application can answer with `UnknownObject`
/// before its root object finishes registering on the bus.
pub fn is_missing(error: &Error) -> bool {
    let Error::Platform(error) = error else {
        return false;
    };
    let Some(zbus::Error::MethodError(name, _, _)) = error.downcast_ref::<zbus::Error>() else {
        return false;
    };
    matches!(
        name.as_str(),
        "org.freedesktop.DBus.Error.UnknownInterface"
            | "org.freedesktop.DBus.Error.UnknownProperty"
            | "org.freedesktop.DBus.Error.UnknownMethod"
            | "org.freedesktop.DBus.Error.InvalidArgs"
            | "org.freedesktop.DBus.Error.NotSupported"
    )
}

/// The state bitset returned by AT-SPI's `GetState` (`au`).
///
/// AT-SPI defines fewer than 64 state bits across two 32-bit words, so this type deserializes
/// onto the stack without allocating a `Vec`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct StateSet([u32; 2]);

impl StateSet {
    const ACTIVE: u32 = 1;
    const BUSY: u32 = 3;
    const CHECKED: u32 = 4;
    const ICONIFIED: u32 = 15;
    const SHOWING: u32 = 25;
    const VISIBLE: u32 = 30;

    /// Creates a state set from its two 32-bit bitmask words.
    #[cfg(test)]
    #[must_use]
    pub const fn from_words(words: [u32; 2]) -> Self {
        Self(words)
    }

    #[must_use]
    const fn has(self, bit: u32) -> bool {
        let index = (bit / 32) as usize;
        index < self.0.len() && (self.0[index] & (1 << (bit % 32))) != 0
    }

    /// Whether the state marks an active, showing, non-iconified window.
    #[must_use]
    pub const fn is_active_window(self) -> bool {
        self.has(Self::ACTIVE) && self.has(Self::SHOWING) && !self.has(Self::ICONIFIED)
    }

    /// Whether the element reports `STATE_BUSY`.
    #[must_use]
    pub const fn is_busy(self) -> bool {
        self.has(Self::BUSY)
    }

    /// Whether the element reports `STATE_CHECKED`.
    #[must_use]
    pub const fn is_checked(self) -> bool {
        self.has(Self::CHECKED)
    }

    /// Whether the element reports `STATE_SHOWING`.
    #[must_use]
    pub const fn is_showing(self) -> bool {
        self.has(Self::SHOWING)
    }

    /// Whether the element reports `STATE_VISIBLE`.
    #[must_use]
    pub const fn is_visible(self) -> bool {
        self.has(Self::VISIBLE)
    }
}

impl Type for StateSet {
    const SIGNATURE: &'static Signature = <&[u32] as Type>::SIGNATURE;
}

impl<'de> Deserialize<'de> for StateSet {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct StateSetVisitor;

        impl<'de> Visitor<'de> for StateSetVisitor {
            type Value = StateSet;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an AT-SPI state array of u32 words")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut words = [0_u32; 2];
                for slot in &mut words {
                    let Some(word) = seq.next_element()? else {
                        return Ok(StateSet(words));
                    };
                    *slot = word;
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(StateSet(words))
            }
        }

        deserializer.deserialize_seq(StateSetVisitor)
    }
}

/// The result of listing every element below an ancestor up to a descendant limit.
pub enum Subtree {
    /// Every element below the ancestor fit within the limit. The first element is the ancestor.
    Complete(Vec<Object>),
    /// The ancestor has more descendants than the limit allows.
    Exceeded,
}

/// The unique bus name of an application.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct App(Arc<str>);

impl App {
    pub(super) fn new(name: &str) -> Self {
        Self(Arc::from(name))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl Borrow<str> for App {
    fn borrow(&self) -> &str {
        &self.0
    }
}

/// An accessible object inside an application, such as a window.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Object {
    app: App,
    path: OwnedObjectPath,
}

impl Object {
    pub(super) fn new(app: App, path: ObjectPath<'_>) -> Self {
        Self {
            app,
            path: path.into(),
        }
    }

    pub(super) fn root(app: App) -> Self {
        Self::at_static_path(app, ROOT_PATH)
    }

    fn at_static_path(app: App, path: &'static str) -> Self {
        Self {
            app,
            path: OwnedObjectPath::from(ObjectPath::from_static_str_unchecked(path)),
        }
    }

    /// The object that a reference names, which `owner` sent as a bus name and a path.
    ///
    /// An empty bus name stands for `owner`.
    pub(super) fn reference(bus: &str, path: ObjectPath<'_>, owner: &App) -> Self {
        let app = if bus.is_empty() || bus == owner.as_str() {
            owner.clone()
        } else {
            App::new(bus)
        };
        Self {
            app,
            path: path.into(),
        }
    }

    /// Reads a reference that `owner` sent as a structure of a bus name and a path.
    pub(super) fn from_variant(value: &Variant<'_>, owner: &App) -> Option<Self> {
        let Variant::Structure(reference) = value else {
            return None;
        };
        let [Variant::Str(bus), Variant::ObjectPath(path)] = reference.fields() else {
            return None;
        };
        Some(Self::reference(bus.as_str(), path.as_ref(), owner))
    }

    #[must_use]
    pub const fn app(&self) -> &App {
        &self.app
    }

    #[must_use]
    pub fn into_app(self) -> App {
        self.app
    }

    #[must_use]
    pub fn path(&self) -> &str {
        self.path.as_str()
    }

    pub(super) const fn owned_path(&self) -> &OwnedObjectPath {
        &self.path
    }

    pub(super) fn into_path(self) -> OwnedObjectPath {
        self.path
    }

    /// Whether the object is the root of an application or of the registry.
    pub(super) fn is_root(&self) -> bool {
        self.path() == ROOT_PATH
    }

    /// Whether the object stands above every window, as the parent of a window.
    ///
    /// That is the application's root, or the null object, which some applications name as the
    /// parent of a window instead.
    pub(super) fn is_above_windows(&self) -> bool {
        matches!(self.path(), ROOT_PATH | NULL_PATH)
    }
}

/// The UI toolkit of an application.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Toolkit {
    /// The toolkit's name as the application gives it, such as `GTK`, `Qt`, `Gecko`, or
    /// `Chromium`.
    pub name: String,
    pub family: ToolkitFamily,
}

/// The toolkits that the backend tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolkitFamily {
    Gtk {
        major: u32,
    },
    Gecko,
    Chromium,
    Other,
}

impl ToolkitFamily {
    /// The family of the toolkit that an application names `name`, at `version`.
    #[cfg(test)]
    pub fn of(name: &str, version: &str) -> Self {
        Self::of_major(name, parse_major_version(version))
    }

    /// The family of the toolkit that an application names `name`, with parsed major version
    /// `major`.
    pub fn of_major(name: &str, major: Option<u32>) -> Self {
        match name {
            "Gecko" => Self::Gecko,
            "Chromium" => Self::Chromium,
            _ if name.eq_ignore_ascii_case("gtk") => {
                major.map_or(Self::Other, |major| Self::Gtk { major })
            }
            _ => Self::Other,
        }
    }
}

fn parse_major_version(version: &str) -> Option<u32> {
    version.split('.').next().and_then(|first| first.parse().ok())
}

/// A borrowed AT-SPI object reference `(so)`.
#[derive(Deserialize)]
struct ObjectRef<'a> {
    bus: &'a str,
    #[serde(borrow)]
    path: ObjectPath<'a>,
}

/// Serializes a slice of `(key, value)` pairs as a D-Bus `a{ss}` dictionary without allocating
/// a `HashMap`.
struct AttrMap<'a>(&'a [(&'a str, &'a str)]);

impl Type for AttrMap<'_> {
    const SIGNATURE: &'static Signature = <HashMap<&str, &str> as Type>::SIGNATURE;
}

impl Serialize for AttrMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for &(key, value) in self.0 {
            map.serialize_entry(key, value)?;
        }
        map.end()
    }
}

/// The match rule argument of `org.a11y.atspi.Collection.GetMatches`.
///
/// The fields are states, attributes, roles, and interfaces, each paired with its match type,
/// followed by whether to invert the result. Slices serialize as D-Bus arrays, whereas
/// fixed-size arrays would serialize as structures.
#[derive(Serialize, Type)]
struct CollectionMatchRule<'a> {
    states: &'a [i32],
    state_match: i32,
    attributes: AttrMap<'a>,
    attribute_match: i32,
    roles: &'a [i32],
    role_match: i32,
    interfaces: &'a [&'a str],
    interface_match: i32,
    invert: bool,
}

impl<'a> CollectionMatchRule<'a> {
    const NO_STATES: &'static [i32] = &[0; 2];
    const NO_ROLES: &'static [i32] = &[0; 4];
    const NO_INTERFACES: &'static [&'static str] = &[];

    const fn by_attributes(attributes: &'a [(&'a str, &'a str)]) -> Self {
        Self {
            states: Self::NO_STATES,
            state_match: MATCH_ALL,
            attributes: AttrMap(attributes),
            attribute_match: MATCH_ALL,
            roles: Self::NO_ROLES,
            role_match: MATCH_ALL,
            interfaces: Self::NO_INTERFACES,
            interface_match: MATCH_ALL,
            invert: false,
        }
    }
}

/// Deserializes `body` with `seed` after checking that `body`'s signature matches `seed`.
fn deserialize_seed<'a, S>(body: &'a Body, seed: S) -> zbus::Result<S::Value>
where
    S: DeserializeSeed<'a> + DynamicType,
{
    let expected = seed.signature();
    if *body.signature() != expected {
        return Err(zbus::Error::SignatureMismatch(body.signature().clone(), expected.to_string()));
    }
    Ok(body.data().deserialize_with_seed(seed)?.0)
}

/// Deserializes an `a(so)` array directly into `Vec<Object>` without an intermediate `Vec`.
struct ChildrenSeed<'a> {
    owner: &'a App,
}

impl DynamicType for ChildrenSeed<'_> {
    fn signature(&self) -> Signature {
        <&[(&str, ObjectPath<'_>)] as Type>::SIGNATURE.clone()
    }
}

impl<'de> DeserializeSeed<'de> for ChildrenSeed<'_> {
    type Value = Vec<Object>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct ChildrenVisitor<'a> {
            owner: &'a App,
        }

        impl<'de> Visitor<'de> for ChildrenVisitor<'_> {
            type Value = Vec<Object>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of AT-SPI object references")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut objects = Vec::with_capacity(seq.size_hint().unwrap_or(0));
                while let Some(reference) = seq.next_element::<ObjectRef<'de>>()? {
                    objects.push(Object::reference(reference.bus, reference.path, self.owner));
                }
                Ok(objects)
            }
        }

        deserializer.deserialize_seq(ChildrenVisitor { owner: self.owner })
    }
}

/// Checks whether an `a(so)` array contains at least one entry without allocating.
struct HasAnyObjectSeed;

impl DynamicType for HasAnyObjectSeed {
    fn signature(&self) -> Signature {
        <&[(&str, ObjectPath<'_>)] as Type>::SIGNATURE.clone()
    }
}

impl<'de> DeserializeSeed<'de> for HasAnyObjectSeed {
    type Value = bool;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct HasAnyVisitor;

        impl<'de> Visitor<'de> for HasAnyVisitor {
            type Value = bool;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of AT-SPI object references")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                if seq.next_element::<IgnoredAny>()?.is_none() {
                    return Ok(false);
                }
                while seq.next_element::<IgnoredAny>()?.is_some() {}
                Ok(true)
            }
        }

        deserializer.deserialize_seq(HasAnyVisitor)
    }
}

/// Deserializes a `GetMatches` `a(so)` reply into [`Subtree`], returning [`Subtree::Exceeded`]
/// if the reply contains at least `cap` descendants.
struct SubtreeSeed<'a> {
    ancestor: &'a Object,
    cap: usize,
}

impl DynamicType for SubtreeSeed<'_> {
    fn signature(&self) -> Signature {
        <&[(&str, ObjectPath<'_>)] as Type>::SIGNATURE.clone()
    }
}

impl<'de> DeserializeSeed<'de> for SubtreeSeed<'_> {
    type Value = Subtree;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct SubtreeVisitor<'a> {
            ancestor: &'a Object,
            cap: usize,
        }

        impl<'de> Visitor<'de> for SubtreeVisitor<'_> {
            type Value = Subtree;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of AT-SPI object references")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut objects = Vec::with_capacity(seq.size_hint().unwrap_or(0).min(self.cap));
                objects.push(self.ancestor.clone());
                while let Some(reference) = seq.next_element::<ObjectRef<'de>>()? {
                    if objects.len() >= self.cap {
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        return Ok(Subtree::Exceeded);
                    }
                    objects.push(Object::reference(
                        reference.bus,
                        reference.path,
                        &self.ancestor.app,
                    ));
                }
                Ok(Subtree::Complete(objects))
            }
        }

        deserializer.deserialize_seq(SubtreeVisitor {
            ancestor: self.ancestor,
            cap: self.cap,
        })
    }
}

/// Extracts the first target object of relation `kind` from a `GetRelationSet` `a(ua(so))`
/// reply without allocating intermediate vectors.
struct RelationTargetSeed<'a> {
    kind: u32,
    owner: &'a App,
}

impl DynamicType for RelationTargetSeed<'_> {
    fn signature(&self) -> Signature {
        <&[(u32, &[(&str, ObjectPath<'_>)])] as Type>::SIGNATURE.clone()
    }
}

impl<'de> DeserializeSeed<'de> for RelationTargetSeed<'_> {
    type Value = Option<Object>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct RelationsVisitor<'a> {
            kind: u32,
            owner: &'a App,
        }

        struct FirstObjectSeed<'a> {
            owner: &'a App,
        }

        impl<'de> DeserializeSeed<'de> for FirstObjectSeed<'_> {
            type Value = Option<Object>;

            fn deserialize<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct FirstObjectVisitor<'a> {
                    owner: &'a App,
                }

                impl<'de> Visitor<'de> for FirstObjectVisitor<'_> {
                    type Value = Option<Object>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("an array of relation target references")
                    }

                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<Self::Value, A::Error> {
                        let Some(reference) = seq.next_element::<ObjectRef<'de>>()? else {
                            return Ok(None);
                        };
                        let first = Object::reference(reference.bus, reference.path, self.owner);
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        Ok(Some(first))
                    }
                }

                deserializer.deserialize_seq(FirstObjectVisitor { owner: self.owner })
            }
        }

        struct RelationEntrySeed<'a> {
            kind: u32,
            owner: &'a App,
        }

        impl<'de> DeserializeSeed<'de> for RelationEntrySeed<'_> {
            type Value = Option<Object>;

            fn deserialize<D: Deserializer<'de>>(
                self,
                deserializer: D,
            ) -> Result<Self::Value, D::Error> {
                struct EntryVisitor<'a> {
                    kind: u32,
                    owner: &'a App,
                }

                impl<'de> Visitor<'de> for EntryVisitor<'_> {
                    type Value = Option<Object>;

                    fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                        formatter.write_str("an AT-SPI relation tuple")
                    }

                    fn visit_seq<A: SeqAccess<'de>>(
                        self,
                        mut seq: A,
                    ) -> Result<Self::Value, A::Error> {
                        let relation: u32 = seq
                            .next_element()?
                            .ok_or_else(|| serde::de::Error::invalid_length(0, &self))?;
                        let target = if relation == self.kind {
                            seq.next_element_seed(FirstObjectSeed { owner: self.owner })?
                                .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?
                        } else {
                            let _: IgnoredAny = seq
                                .next_element()?
                                .ok_or_else(|| serde::de::Error::invalid_length(1, &self))?;
                            None
                        };
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        Ok(target)
                    }
                }

                deserializer.deserialize_seq(EntryVisitor {
                    kind: self.kind,
                    owner: self.owner,
                })
            }
        }

        impl<'de> Visitor<'de> for RelationsVisitor<'_> {
            type Value = Option<Object>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("an array of AT-SPI relations")
            }

            fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<Self::Value, A::Error> {
                let mut found = None;
                while let Some(target) = seq.next_element_seed(RelationEntrySeed {
                    kind: self.kind,
                    owner: self.owner,
                })? {
                    if target.is_some() {
                        found = target;
                        while seq.next_element::<IgnoredAny>()?.is_some() {}
                        break;
                    }
                }
                Ok(found)
            }
        }

        deserializer.deserialize_seq(RelationsVisitor {
            kind: self.kind,
            owner: self.owner,
        })
    }
}

/// Scans a D-Bus `a{ss}` attribute dictionary without allocating a `HashMap`.
///
/// Passes `Some(value)` to `read` when `key` is present, or `None` when `key` is absent.
struct ReadAttr<'k, F> {
    key: &'k str,
    read: F,
}

impl<F> DynamicType for ReadAttr<'_, F> {
    fn signature(&self) -> Signature {
        <HashMap<&str, &str> as Type>::SIGNATURE.clone()
    }
}

impl<'de, T, F: FnOnce(Option<&str>) -> T> DeserializeSeed<'de> for ReadAttr<'_, F> {
    type Value = T;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<T, D::Error> {
        struct AttrVisitor<'k, F> {
            key: &'k str,
            read: F,
        }

        impl<'de, T, F: FnOnce(Option<&str>) -> T> Visitor<'de> for AttrVisitor<'_, F> {
            type Value = T;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string attribute dictionary")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<T, A::Error> {
                let mut found: Option<&'de str> = None;
                while let Some(key) = map.next_key::<&'de str>()? {
                    if key == self.key {
                        found = Some(map.next_value::<&'de str>()?);
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok((self.read)(found))
            }
        }

        deserializer.deserialize_map(AttrVisitor {
            key: self.key,
            read: self.read,
        })
    }
}

/// Scans a D-Bus `a{ss}` attribute dictionary without allocating a `HashMap`, returning the
/// first non-empty value according to the preference order in `keys`.
struct FirstNonEmptyAttr<'k> {
    keys: &'k [&'k str],
}

impl DynamicType for FirstNonEmptyAttr<'_> {
    fn signature(&self) -> Signature {
        <HashMap<&str, &str> as Type>::SIGNATURE.clone()
    }
}

impl<'de> DeserializeSeed<'de> for FirstNonEmptyAttr<'_> {
    type Value = Option<String>;

    fn deserialize<D: Deserializer<'de>>(self, deserializer: D) -> Result<Self::Value, D::Error> {
        struct FirstAttrVisitor<'k> {
            keys: &'k [&'k str],
        }

        impl<'de> Visitor<'de> for FirstAttrVisitor<'_> {
            type Value = Option<String>;

            fn expecting(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
                formatter.write_str("a string attribute dictionary")
            }

            fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<Self::Value, A::Error> {
                let mut best_rank = self.keys.len();
                let mut best_value: Option<&'de str> = None;
                while let Some(key) = map.next_key::<&'de str>()? {
                    if let Some(rank) = self.keys.iter().position(|&wanted| wanted == key)
                        && rank < best_rank
                    {
                        let value = map.next_value::<&'de str>()?;
                        if !value.is_empty() {
                            best_rank = rank;
                            best_value = Some(value);
                        }
                    } else {
                        map.next_value::<IgnoredAny>()?;
                    }
                }
                Ok(best_value.map(str::to_owned))
            }
        }

        deserializer.deserialize_map(FirstAttrVisitor { keys: self.keys })
    }
}

/// The accessibility bus, through one connection. Clones share the connection.
#[derive(Clone)]
pub struct Bus {
    conn: Connection,
}

impl Bus {
    pub const fn new(conn: Connection) -> Self {
        Self { conn }
    }

    /// Calls `method` on `object`, and hands the body of the reply to `read`, which can
    /// deserialize values that borrow from it.
    async fn call_with<B, T>(
        &self,
        object: &Object,
        interface: &str,
        method: &str,
        body: &B,
        read: impl FnOnce(&Body) -> zbus::Result<T>,
    ) -> Result<T, Error>
    where
        B: serde::Serialize + DynamicType + Sync,
    {
        let call = self.conn.call_method(
            Some(object.app.as_str()),
            object.path(),
            Some(interface),
            method,
            body,
        );
        let reply =
            tokio::time::timeout(CALL_TIMEOUT, call).await.map_err(|_| Error::NoAnswer)??;
        Ok(read(&reply.body())?)
    }

    async fn call<B, R>(
        &self,
        object: &Object,
        interface: &str,
        method: &str,
        body: &B,
    ) -> Result<R, Error>
    where
        B: serde::Serialize + DynamicType + Sync,
        R: for<'d> DynamicDeserialize<'d>,
    {
        self.call_with(object, interface, method, body, |body| body.deserialize()).await
    }

    /// Reads the property `name` of `interface` on `object`, borrowing the reply's
    /// [`enum@Variant`].
    async fn get_with<T>(
        &self,
        object: &Object,
        interface: &str,
        name: &str,
        read: impl FnOnce(Variant<'_>) -> zbus::Result<T>,
    ) -> Result<T, Error> {
        self.call_with(object, PROPERTIES, "Get", &(interface, name), |body| {
            read(body.deserialize::<Variant<'_>>()?)
        })
        .await
    }

    pub async fn name(&self, object: &Object) -> Result<String, Error> {
        self.get_with(object, ACCESSIBLE, "Name", |value| {
            <&str>::try_from(&value).map(str::to_owned)
        })
        .await
    }

    /// The toolkit of `app`. An application that doesn't tell the version of its toolkit counts
    /// as one with an unknown version.
    pub async fn toolkit(&self, app: &App) -> Result<Toolkit, Error> {
        let root = Object::root(app.clone());
        let (name, major_version) = future::join(
            self.get_with(&root, APPLICATION, "ToolkitName", |value| {
                <&str>::try_from(&value).map(str::to_owned)
            }),
            self.get_with(&root, APPLICATION, "Version", |value| {
                let version = <&str>::try_from(&value)?;
                Ok(parse_major_version(version))
            }),
        )
        .await;
        let name = name?;
        let major = match major_version {
            Ok(major) => major,
            Err(error) if is_missing(&error) => None,
            Err(error) => return Err(error),
        };
        Ok(Toolkit {
            family: ToolkitFamily::of_major(&name, major),
            name,
        })
    }

    /// The id of the process that owns the connection of `app`.
    pub async fn connection_pid(&self, app: &App) -> Option<u32> {
        connection_pid(&self.conn, app.as_str(), CALL_TIMEOUT).await
    }

    /// The unique bus name that owns the well-known name `name`.
    pub async fn owner_of(&self, name: &str) -> Option<App> {
        name_owner_with(&self.conn, name, CALL_TIMEOUT, App::new).await
    }

    /// Calls `org.a11y.atspi.Cache.GetItems` on `app` and deserializes the reply into `T`.
    pub async fn cache_items<T>(&self, app: &App) -> Result<T, Error>
    where
        T: for<'d> DynamicDeserialize<'d>,
    {
        let cache = Object::at_static_path(app.clone(), CACHE_PATH);
        self.call(&cache, CACHE, "GetItems", &()).await
    }

    pub async fn children(&self, object: &Object) -> Result<Vec<Object>, Error> {
        self.call_with(object, ACCESSIBLE, "GetChildren", &(), |body| {
            deserialize_seed(body, ChildrenSeed { owner: &object.app })
        })
        .await
    }

    pub async fn state(&self, object: &Object) -> Result<StateSet, Error> {
        self.call(object, ACCESSIBLE, "GetState", &()).await
    }

    pub async fn parent(&self, object: &Object) -> Result<Object, Error> {
        let parent = self
            .get_with(object, ACCESSIBLE, "Parent", |value| {
                Ok(Object::from_variant(&value, &object.app))
            })
            .await?;
        parent.ok_or_else(|| Error::Platform("the parent isn't a reference to an object".into()))
    }

    pub async fn role(&self, object: &Object) -> Result<AtspiRole, Error> {
        self.call(object, ACCESSIBLE, "GetRole", &()).await.map(AtspiRole)
    }

    /// The role's name in the toolkit's own words, such as `menu item radio`.
    pub async fn role_name(&self, object: &Object) -> Result<String, Error> {
        self.call(object, ACCESSIBLE, "GetRoleName", &()).await
    }

    /// The first target of the relation `kind` from `object`.
    async fn relation_target(&self, object: &Object, kind: u32) -> Option<Object> {
        self.call_with(object, ACCESSIBLE, "GetRelationSet", &(), |body| {
            deserialize_seed(body, RelationTargetSeed {
                kind,
                owner: &object.app,
            })
        })
        .await
        .ok()
        .flatten()
    }

    /// The text of the element that labels `object`, for an element whose own name is empty.
    pub async fn label(&self, object: &Object) -> Option<String> {
        let label = self.relation_target(object, RELATION_LABELLED_BY).await?;
        match self.text(&label).await {
            Ok(text) if !text.trim().is_empty() => Some(text),
            _ => self.name(&label).await.ok(),
        }
    }

    /// Fetches the whole text of `object`.
    ///
    /// Firefox answers an end offset of -1 with an empty string, so the range is explicit.
    pub async fn text(&self, object: &Object) -> Result<String, Error> {
        let count = self.character_count(object).await?;
        if count <= 0 {
            return Ok(String::new());
        }
        self.call(object, TEXT, "GetText", &(0i32, count)).await
    }

    pub async fn character_count(&self, object: &Object) -> Result<i32, Error> {
        self.get_with(object, TEXT, "CharacterCount", |value| i32::try_from(&value)).await
    }

    /// Finds the document that `window` shows. A browser points at the document of its active
    /// tab this way.
    ///
    /// The call is also what makes an application that builds its pages on request start
    /// doing so. See [`quirks::PAGE_BUILD_TIME`](super::quirks::PAGE_BUILD_TIME).
    pub async fn embedded_document(&self, window: &Object) -> Option<Object> {
        self.relation_target(window, RELATION_EMBEDS).await
    }

    /// Calls `GetMatches` on `ancestor` for elements matching `attributes`, deserializing the
    /// reply body with `read`.
    async fn get_matches<T>(
        &self,
        ancestor: &Object,
        attributes: &[(&str, &str)],
        count: i32,
        read: impl FnOnce(&Body) -> zbus::Result<T>,
    ) -> Result<T, Error> {
        let rule = CollectionMatchRule::by_attributes(attributes);
        let traverse = true;
        self.call_with(
            ancestor,
            COLLECTION,
            "GetMatches",
            &(rule, SORT_CANONICAL, count, traverse),
            read,
        )
        .await
    }

    /// Whether an element below `ancestor` has the attribute `key` with the value `value`.
    pub async fn has_attribute_below(
        &self,
        ancestor: &Object,
        key: &str,
        value: &str,
    ) -> Result<bool, Error> {
        self.get_matches(ancestor, &[(key, value)], 1, |body| {
            deserialize_seed(body, HasAnyObjectSeed)
        })
        .await
    }

    /// Lists `ancestor` and every element below it in depth-first order when at most
    /// `max_descendants` elements lie below `ancestor`.
    pub async fn subtree(
        &self,
        ancestor: &Object,
        max_descendants: usize,
    ) -> Result<Subtree, Error> {
        // Request one more than `max_descendants` so a reply of `count` elements proves truncation.
        // A count of 0 in AT-SPI Collection means unlimited, so keep `count >= 1`.
        let limit = max_descendants.saturating_add(1);
        let count = i32::try_from(limit).unwrap_or(i32::MAX);
        let cap = usize::try_from(count).expect("count is positive");
        self.get_matches(ancestor, &[], count, |body| {
            deserialize_seed(body, SubtreeSeed { ancestor, cap })
        })
        .await
    }

    pub async fn child_count(&self, object: &Object) -> Result<usize, Error> {
        let count =
            self.get_with(object, ACCESSIBLE, "ChildCount", |value| i32::try_from(&value)).await?;
        Ok(usize::try_from(count).unwrap_or(0))
    }

    /// Fetches the position of `object` on the screen, when it has one.
    pub async fn extents(&self, object: &Object) -> Option<Rect> {
        let (x, y, width, height): (i32, i32, i32, i32) =
            self.call(object, COMPONENT, "GetExtents", &SCREEN).await.ok()?;
        // GTK answers with the smallest integer for an element that doesn't have a position,
        // and offscreen or unallocated elements can report negative dimensions.
        if x == i32::MIN || y == i32::MIN || width < 0 || height < 0 {
            return None;
        }
        Some(Rect {
            x,
            y,
            width,
            height,
        })
    }

    /// The box of the character at `offset` in the text of `object`, in screen coordinates.
    pub async fn character_extents(&self, object: &Object, offset: usize) -> Option<Rect> {
        let offset = i32::try_from(offset).ok()?;
        let (x, y, width, height): (i32, i32, i32, i32) =
            self.call(object, TEXT, "GetCharacterExtents", &(offset, SCREEN)).await.ok()?;
        (width > 0 && height > 0).then_some(Rect {
            x,
            y,
            width,
            height,
        })
    }

    /// Reads attribute `key` on `object` and passes its borrowed value to `read` without
    /// allocating a map for the reply.
    ///
    /// Passes `None` when `key` is absent.
    pub async fn with_attribute<T>(
        &self,
        object: &Object,
        key: &str,
        read: impl FnOnce(Option<&str>) -> T,
    ) -> Result<T, Error> {
        self.call_with(object, ACCESSIBLE, "GetAttributes", &(), |body| {
            deserialize_seed(body, ReadAttr { key, read })
        })
        .await
    }

    pub async fn heading_level(&self, object: &Object) -> Option<u8> {
        self.with_attribute(object, "level", |level| level.and_then(|value| value.parse().ok()))
            .await
            .ok()
            .flatten()
    }

    /// Reads the first non-empty attribute among `keys` from `org.a11y.atspi.Document`.
    pub async fn document_url(&self, object: &Object, keys: &[&str]) -> Option<String> {
        self.call_with(object, DOCUMENT, "GetAttributes", &(), |body| {
            deserialize_seed(body, FirstNonEmptyAttr { keys })
        })
        .await
        .ok()
        .flatten()
    }
}

/// The id of the process that owns the connection with the unique name `name`, on the bus of
/// `conn`.
///
/// Returns `None` when the bus doesn't answer within `timeout`, or when the connection already
/// left the bus.
pub async fn connection_pid(conn: &Connection, name: &str, timeout: Duration) -> Option<u32> {
    let call =
        conn.call_method(Some(DBUS), DBUS_PATH, Some(DBUS), "GetConnectionUnixProcessID", &name);
    let reply = tokio::time::timeout(timeout, call).await.ok()?.ok()?;
    reply.body().deserialize().ok()
}

/// Passes the unique bus name that owns the well-known name `name` on `conn` to `read`.
///
/// Returns `None` when the bus doesn't answer within `timeout` or when `name` doesn't have an
/// owner.
pub async fn name_owner_with<T>(
    conn: &Connection,
    name: &str,
    timeout: Duration,
    read: impl FnOnce(&str) -> T,
) -> Option<T> {
    let call = conn.call_method(Some(DBUS), DBUS_PATH, Some(DBUS), "GetNameOwner", &name);
    let reply = tokio::time::timeout(timeout, call).await.ok()?.ok()?;
    reply.body().deserialize::<&str>().ok().map(read)
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zbus::names::OwnedErrorName;
    use zbus::wire::serialized::{Context, Data};
    use zbus::wire::{LE, to_bytes};

    use super::*;

    fn serialized<T: Serialize + Type>(value: &T) -> Data<'static, 'static> {
        to_bytes(Context::new(LE, 0), value).expect("the value serializes")
    }

    #[rstest]
    #[case::showing(&[1 << StateSet::SHOWING, 0], StateSet::SHOWING, true)]
    #[case::not_showing(&[1 << 24, 0], StateSet::SHOWING, false)]
    #[case::second_word(&[0, 1 << 3], 35, true)]
    #[case::short_state(&[], StateSet::ACTIVE, false)]
    #[case::extra_words(&[1 << StateSet::SHOWING, 0, u32::MAX], StateSet::SHOWING, true)]
    fn state_set_deserializes_words_from_dbus(
        #[case] words: &[u32],
        #[case] bit: u32,
        #[case] expected: bool,
    ) {
        let data = serialized(&words);
        let (state, _) = data.deserialize::<StateSet>().expect("state set deserializes");
        assert_eq!(state.has(bit), expected);
    }

    #[rstest]
    #[case::active(&[StateSet::ACTIVE, StateSet::SHOWING], true)]
    #[case::inactive(&[StateSet::SHOWING], false)]
    #[case::hidden(&[StateSet::ACTIVE], false)]
    #[case::minimized(&[StateSet::ACTIVE, StateSet::SHOWING, StateSet::ICONIFIED], false)]
    fn only_a_showing_non_iconified_window_is_active(#[case] bits: &[u32], #[case] active: bool) {
        let state = StateSet::from_words([bits.iter().fold(0, |word, bit| word | (1 << bit)), 0]);
        assert_eq!(state.is_active_window(), active);
    }

    #[rstest]
    #[case::unknown_object("org.freedesktop.DBus.Error.UnknownObject", false)]
    #[case::unknown_interface("org.freedesktop.DBus.Error.UnknownInterface", true)]
    #[case::unknown_property("org.freedesktop.DBus.Error.UnknownProperty", true)]
    #[case::unknown_method("org.freedesktop.DBus.Error.UnknownMethod", true)]
    #[case::invalid_args("org.freedesktop.DBus.Error.InvalidArgs", true)]
    #[case::not_supported("org.freedesktop.DBus.Error.NotSupported", true)]
    #[case::no_reply("org.freedesktop.DBus.Error.NoReply", false)]
    fn is_missing_rejects_transient_unknown_object(#[case] name: &str, #[case] expected: bool) {
        let error_name = OwnedErrorName::try_from(name).expect("valid D-Bus error name");
        let zbus_err = zbus::Error::MethodError(
            error_name,
            None,
            zbus::Message::method_call("/", "M").build(&()).unwrap(),
        );
        let err = Error::from(zbus_err);
        assert_eq!(is_missing(&err), expected);
    }

    #[rstest]
    #[case::empty_name("", ":1.7")]
    #[case::same_name(":1.7", ":1.7")]
    #[case::other_name(":1.9", ":1.9")]
    fn a_reference_names_its_application(#[case] bus: &str, #[case] expected: &str) {
        let owner = App::new(":1.7");
        let path = ObjectPath::from_static_str_unchecked("/a11y/1");
        let object = Object::reference(bus, path, &owner);
        assert_eq!(object.app().as_str(), expected);
        assert_eq!(object.path(), "/a11y/1");
    }

    #[rstest]
    fn a_reference_shares_the_name_of_its_owner() {
        let owner = App::new(":1.7");
        let object =
            Object::reference(":1.7", ObjectPath::from_static_str_unchecked("/a11y/1"), &owner);
        assert!(Arc::ptr_eq(&object.app().0, &owner.0));
    }

    #[rstest]
    #[case::gtk3("GTK", "3.24.49", ToolkitFamily::Gtk { major: 3 })]
    #[case::gtk4("gtk", "4.18.6", ToolkitFamily::Gtk { major: 4 })]
    #[case::gtk40("GTK", "40.1", ToolkitFamily::Gtk { major: 40 })]
    #[case::gtk_without_a_version("GTK", "", ToolkitFamily::Other)]
    #[case::qt("Qt", "6.8", ToolkitFamily::Other)]
    #[case::gecko("Gecko", "153.0", ToolkitFamily::Gecko)]
    #[case::chromium("Chromium", "156.0", ToolkitFamily::Chromium)]
    #[case::other("Elementary", "1.0", ToolkitFamily::Other)]
    fn toolkits_belong_to_their_family(
        #[case] name: &str,
        #[case] version: &str,
        #[case] expected: ToolkitFamily,
    ) {
        assert_eq!(ToolkitFamily::of(name, version), expected);
    }

    #[rstest]
    fn read_attr_finds_requested_key_without_allocating_map() {
        let attrs = HashMap::from([("id", "main"), ("class", "xterm terminal"), ("level", "3")]);
        let data = serialized(&attrs);
        let (class, _) = data
            .deserialize_with_seed(ReadAttr {
                key: "class",
                read: |value: Option<&str>| value.map(str::to_owned),
            })
            .expect("attributes deserialize");
        assert_eq!(class.as_deref(), Some("xterm terminal"));

        let (missing, _) = data
            .deserialize_with_seed(ReadAttr {
                key: "absent",
                read: |value: Option<&str>| value.is_some(),
            })
            .expect("attributes deserialize");
        assert!(!missing);
    }

    #[rstest]
    #[case::prefers_first_key(&[("URI", "https://uri.example/"), ("DocURL", "https://doc.example/")], Some("https://doc.example/"))]
    #[case::skips_empty_first_key(&[("DocURL", ""), ("URI", "https://uri.example/")], Some("https://uri.example/"))]
    #[case::only_second_key(&[("URI", "https://uri.example/")], Some("https://uri.example/"))]
    #[case::none_present(&[("class", "body")], None)]
    fn first_non_empty_attr_respects_key_order(
        #[case] entries: &[(&str, &str)],
        #[case] expected: Option<&str>,
    ) {
        let attrs: HashMap<&str, &str> = entries.iter().copied().collect();
        let data = serialized(&attrs);
        let (found, _) = data
            .deserialize_with_seed(FirstNonEmptyAttr {
                keys: &["DocURL", "URI"],
            })
            .expect("attributes deserialize");
        assert_eq!(found.as_deref(), expected);
    }

    #[rstest]
    fn children_seed_deserializes_object_references() {
        let owner = App::new(":1.5");
        let raw: &[(&str, ObjectPath<'_>)] = &[
            ("", ObjectPath::from_static_str_unchecked("/a/1")),
            (":1.9", ObjectPath::from_static_str_unchecked("/a/2")),
        ];
        let data = serialized(&raw);
        let (children, _) = data
            .deserialize_with_seed(ChildrenSeed { owner: &owner })
            .expect("children deserialize");
        assert_eq!(children.len(), 2);
        assert_eq!(children[0].app().as_str(), ":1.5");
        assert_eq!(children[0].path(), "/a/1");
        assert_eq!(children[1].app().as_str(), ":1.9");
        assert_eq!(children[1].path(), "/a/2");
    }

    #[rstest]
    #[case::zero_limit_zero_descendants(0, 0, Some(1))]
    #[case::zero_limit_one_descendant(0, 1, None)]
    #[case::zero_limit_with_trailing_entries(0, 4, None)]
    #[case::exact_fit(2, 2, Some(3))]
    #[case::exceeded_by_one(2, 3, None)]
    #[case::exceeded_with_trailing_entries(2, 6, None)]
    fn subtree_seed_detects_truncation(
        #[case] max_descendants: usize,
        #[case] returned_descendants: usize,
        #[case] expected_len: Option<usize>,
    ) {
        let owner = App::new(":1.5");
        let ancestor = Object::new(owner, ObjectPath::from_static_str_unchecked("/doc"));
        let paths: Vec<ObjectPath<'static>> = (0..returned_descendants)
            .map(|i| ObjectPath::try_from(format!("/el/{i}")).expect("valid path"))
            .collect();
        let raw: Vec<(&str, ObjectPath<'_>)> =
            paths.iter().map(|path| ("", path.as_ref())).collect();
        let data = serialized(&raw);
        let cap = max_descendants + 1;
        let (subtree, consumed) = data
            .deserialize_with_seed(SubtreeSeed {
                ancestor: &ancestor,
                cap,
            })
            .expect("subtree deserializes");
        assert_eq!(consumed, data.bytes().len(), "all trailing entries must be consumed");
        match (subtree, expected_len) {
            (Subtree::Complete(objects), Some(len)) => {
                assert_eq!(objects.len(), len);
                assert_eq!(objects[0], ancestor);
            }
            (Subtree::Exceeded, None) => {}
            _ => panic!("unexpected subtree outcome"),
        }
    }

    #[rstest]
    fn relation_target_seed_returns_first_matching_target_and_drains_trailing_entries() {
        let owner = App::new(":1.5");
        let p1 = ObjectPath::from_static_str_unchecked("/other");
        let p2 = ObjectPath::from_static_str_unchecked("/doc/1");
        let p3 = ObjectPath::from_static_str_unchecked("/doc/2");
        let p4 = ObjectPath::from_static_str_unchecked("/doc/3");
        let p5 = ObjectPath::from_static_str_unchecked("/trailing/1");
        let p6 = ObjectPath::from_static_str_unchecked("/trailing/2");
        let relations: Vec<(u32, Vec<(&str, ObjectPath<'_>)>)> = vec![
            (RELATION_LABELLED_BY, vec![("", p1)]),
            (RELATION_EMBEDS, vec![]),
            (RELATION_EMBEDS, vec![("", p2), ("", p3), ("", p4)]),
            (RELATION_LABELLED_BY, vec![("", p5)]),
            (99, vec![("", p6)]),
        ];
        let data = serialized(&relations);
        let (target, consumed) = data
            .deserialize_with_seed(RelationTargetSeed {
                kind: RELATION_EMBEDS,
                owner: &owner,
            })
            .expect("relations deserialize");
        assert_eq!(consumed, data.bytes().len(), "all trailing relations must be consumed");
        assert_eq!(target.as_ref().map(Object::path), Some("/doc/1"));

        let (missing, consumed) = data
            .deserialize_with_seed(RelationTargetSeed {
                kind: 123,
                owner: &owner,
            })
            .expect("relations deserialize");
        assert_eq!(consumed, data.bytes().len());
        assert!(missing.is_none());
    }

    #[rstest]
    fn collection_match_rule_matches_expected_wire_encoding() {
        let no_states: &[i32] = &[0; 2];
        let no_roles: &[i32] = &[0; 4];
        let no_interfaces: &[&str] = &[];
        let expected_tuple = (
            no_states,
            MATCH_ALL,
            HashMap::from([("id", "private-browsing")]),
            MATCH_ALL,
            no_roles,
            MATCH_ALL,
            no_interfaces,
            MATCH_ALL,
            false,
        );
        let rule = CollectionMatchRule::by_attributes(&[("id", "private-browsing")]);
        assert_eq!(
            serialized(&rule).bytes(),
            serialized(&expected_tuple).bytes(),
            "struct match rule must serialize identically to AT-SPI MatchRule"
        );
    }

    #[rstest]
    #[case::empty(0, false)]
    #[case::non_empty(2, true)]
    fn has_any_object_seed_checks_emptiness(#[case] count: usize, #[case] expected: bool) {
        let path = ObjectPath::from_static_str_unchecked("/x");
        let raw: Vec<(&str, ObjectPath<'_>)> = (0..count).map(|_| ("", path.as_ref())).collect();
        let data = serialized(&raw);
        let (has_any, consumed) =
            data.deserialize_with_seed(HasAnyObjectSeed).expect("objects deserialize");
        assert_eq!(consumed, data.bytes().len());
        assert_eq!(has_any, expected);
    }

    /// A `SeqAccess` deserializer that panics if `next_element` is called after `None`.
    struct StrictSeq<I>(I);

    struct StrictSeqAccess<I> {
        iter: I,
        exhausted: bool,
    }

    impl<'de, I, D> SeqAccess<'de> for StrictSeqAccess<I>
    where
        I: Iterator<Item = D>,
        D: Deserializer<'de, Error = serde::de::value::Error>,
    {
        type Error = serde::de::value::Error;

        fn next_element_seed<T>(&mut self, seed: T) -> Result<Option<T::Value>, Self::Error>
        where
            T: DeserializeSeed<'de>,
        {
            assert!(!self.exhausted, "SeqAccess::next_element called after returning None");
            match self.iter.next() {
                Some(item) => seed.deserialize(item).map(Some),
                None => {
                    self.exhausted = true;
                    Ok(None)
                }
            }
        }
    }

    impl<'de, I, D> Deserializer<'de> for StrictSeq<I>
    where
        I: Iterator<Item = D>,
        D: Deserializer<'de, Error = serde::de::value::Error>,
    {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            visitor.visit_seq(StrictSeqAccess {
                iter: self.0,
                exhausted: false,
            })
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    enum StrictRelationField {
        Kind(u32),
        EmptyTargets,
    }

    impl<'de> Deserializer<'de> for StrictRelationField {
        type Error = serde::de::value::Error;

        fn deserialize_any<V: Visitor<'de>>(self, visitor: V) -> Result<V::Value, Self::Error> {
            match self {
                Self::Kind(kind) => visitor.visit_u32(kind),
                Self::EmptyTargets => visitor.visit_seq(StrictSeqAccess {
                    iter: std::iter::empty::<serde::de::value::U32Deserializer<Self::Error>>(),
                    exhausted: false,
                }),
            }
        }

        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string
            bytes byte_buf option unit unit_struct newtype_struct seq tuple
            tuple_struct map struct enum identifier ignored_any
        }
    }

    #[rstest]
    #[case::empty(&[], StateSet::from_words([0, 0]))]
    #[case::one_word(&[1 << StateSet::SHOWING], StateSet::from_words([1 << StateSet::SHOWING, 0]))]
    #[case::two_words(&[1, 2], StateSet::from_words([1, 2]))]
    #[case::extra_words(&[1, 2, 3, 4], StateSet::from_words([1, 2]))]
    fn state_set_visitor_never_polls_seq_after_none(
        #[case] words: &[u32],
        #[case] expected: StateSet,
    ) {
        let seq =
            StrictSeq(words.iter().copied().map(serde::de::IntoDeserializer::into_deserializer));
        let state = StateSet::deserialize(seq).expect("strict seq deserializes");
        assert_eq!(state, expected);
    }

    #[rstest]
    #[case::empty(0, false)]
    #[case::one(1, true)]
    #[case::several(3, true)]
    fn has_any_visitor_never_polls_seq_after_none(#[case] count: usize, #[case] expected: bool) {
        let seq = StrictSeq(
            (0..count)
                .map(|_| serde::de::value::UnitDeserializer::<serde::de::value::Error>::new()),
        );
        let has_any = HasAnyObjectSeed.deserialize(seq).expect("strict seq deserializes");
        assert_eq!(has_any, expected);
    }

    #[rstest]
    fn relation_first_object_visitor_never_polls_empty_targets_after_none() {
        let owner = App::new(":1.5");
        let entry = StrictSeq(
            [StrictRelationField::Kind(RELATION_EMBEDS), StrictRelationField::EmptyTargets]
                .into_iter(),
        );
        let seq = StrictSeq([entry].into_iter());
        let found = RelationTargetSeed {
            kind: RELATION_EMBEDS,
            owner: &owner,
        }
        .deserialize(seq)
        .expect("strict relation seq deserializes");
        assert_eq!(found, None);
    }
}
