//! Walks from an element up the chain of its parents.

use super::bus::Object;
use crate::backend::Error;

/// How many elements a walk may stand on, counting the element that it starts from.
pub const MAX_DEPTH: usize = 200;

/// A walk from an element up the chain of its parents, which the caller drives with the
/// parent of each element.
///
/// The walk fails when it goes deeper than [`MAX_DEPTH`] or when the parent chain forms a
/// cycle, so that a walk never mistakes an inner element for a window.
pub struct Climb {
    /// The elements below [`current`](Self::current), from the element that the walk started
    /// from upward.
    passed: Vec<Object>,
    current: Object,
}

impl Climb {
    pub const fn new(start: Object) -> Self {
        Self {
            passed: Vec::new(),
            current: start,
        }
    }

    /// The element that the walk stands on.
    pub const fn current(&self) -> &Object {
        &self.current
    }

    /// Moves the walk up to `parent`, the parent of [`current`](Self::current).
    pub fn up(&mut self, parent: Object) -> Result<(), Error> {
        if parent == self.current || self.passed.contains(&parent) {
            return Err(Error::Platform("the parent chain of an element forms a cycle".into()));
        }
        if self.passed.len() + 1 >= MAX_DEPTH {
            return Err(Error::Platform("the element sits too deep to find its window".into()));
        }
        self.passed.push(std::mem::replace(&mut self.current, parent));
        Ok(())
    }

    pub fn into_current(self) -> Object {
        self.current
    }

    /// Every element that the walk stood on, from the element that it started from upward.
    pub fn into_path(self) -> Vec<Object> {
        let mut path = self.passed;
        path.push(self.current);
        path
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;
    use zbus::ObjectPath;

    use super::super::bus::App;
    use super::*;

    fn obj(path: &str) -> Object {
        Object::new(App::new(":1.1"), ObjectPath::try_from(path).expect("valid path"))
    }

    /// The parent of each element in a chain `/n/0`, `/n/1`, and so on.
    fn next(object: &Object) -> Object {
        let index: usize =
            object.path().strip_prefix("/n/").expect("test path").parse().expect("numeric index");
        obj(&format!("/n/{}", index + 1))
    }

    #[rstest]
    fn a_walk_keeps_its_path_in_order() {
        let mut climb = Climb::new(obj("/n/0"));
        for _ in 0..2 {
            let parent = next(climb.current());
            climb.up(parent).expect("the chain is short");
        }
        assert_eq!(climb.into_path(), [obj("/n/0"), obj("/n/1"), obj("/n/2")]);
    }

    #[rstest]
    #[case::at_max_depth(MAX_DEPTH, true)]
    #[case::beyond_max_depth(MAX_DEPTH + 1, false)]
    fn a_walk_stands_on_at_most_max_depth_elements(#[case] elements: usize, #[case] fits: bool) {
        let mut climb = Climb::new(obj("/n/0"));
        let climbed = (1..elements).try_for_each(|_| {
            let parent = next(climb.current());
            climb.up(parent)
        });
        assert_eq!(climbed.is_ok(), fits);
    }

    #[rstest]
    #[case::self_loop(&[("/a", "/a")])]
    #[case::two_node_cycle(&[("/a", "/b"), ("/b", "/a")])]
    #[case::three_node_cycle(&[("/a", "/b"), ("/b", "/c"), ("/c", "/b")])]
    fn a_walk_fails_on_a_cycle(#[case] edges: &[(&str, &str)]) {
        let mut climb = Climb::new(obj("/a"));
        let climbed = (0..edges.len()).try_for_each(|_| {
            let parent = edges
                .iter()
                .find(|&&(from, _)| from == climb.current().path())
                .map(|&(_, to)| obj(to))
                .expect("edge defined");
            climb.up(parent)
        });
        assert!(climbed.is_err());
    }
}
