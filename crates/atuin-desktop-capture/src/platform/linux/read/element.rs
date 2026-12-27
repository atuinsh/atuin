//! What the walk and the listing of a read find out about single elements.

use super::super::bus::{Bus, Object, StateSet};
use super::super::quirks::{self, WebElement};
use super::super::roles::AtspiRole;
use crate::backend::{Completeness, Error, Mark};

/// Why an element did not tell its role.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RoleFailure {
    /// The application took longer than the timeout of a call, as a busy browser does. The
    /// same call can succeed later.
    TimedOut,
    /// The call failed, for example because the element is gone.
    Failed,
}

impl From<Error> for RoleFailure {
    fn from(error: Error) -> Self {
        match error {
            Error::NoAnswer => Self::TimedOut,
            _ => Self::Failed,
        }
    }
}

/// Reads the answer to a call for the role of an element.
pub fn answered_role(answer: Result<AtspiRole, Error>) -> Result<AtspiRole, RoleFailure> {
    answer.map_err(RoleFailure::from)
}

/// Classifies `object`, an element of a document whose role [`quirks::may_be_web_terminal`]
/// accepts, from its CSS `class` attribute.
///
/// Fails like a call for the role when the element doesn't tell its classes, because the
/// element could be a terminal.
pub async fn classify_web_element(bus: &Bus, object: &Object) -> Result<WebElement, RoleFailure> {
    Ok(bus
        .with_attribute(object, "class", |class| {
            class.map_or(WebElement::Normal, quirks::classify_web_element)
        })
        .await?)
}

/// The elements of a read that did not tell their role. The read leaves each of them out with
/// everything below it, because such an element could be a password field.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct UnknownRoles {
    count: usize,
    /// Whether any of the calls for the roles timed out, so that the read can find more later.
    timed_out: bool,
}

impl UnknownRoles {
    pub const fn count(self) -> usize {
        self.count
    }

    /// Whether any of the calls for the roles timed out, so that the read can find more later.
    pub const fn timed_out(self) -> bool {
        self.timed_out
    }

    /// Counts the element whose role call failed with `failure`.
    pub fn add(&mut self, failure: RoleFailure) {
        self.count += 1;
        self.timed_out |= failure == RoleFailure::TimedOut;
    }

    pub fn merge(&mut self, other: Self) {
        self.count += other.count;
        self.timed_out |= other.timed_out;
    }

    /// The completeness of a read that would be `completeness` without these elements.
    ///
    /// A read in which a role call timed out ran out of time for that element.
    pub const fn completeness(self, completeness: Completeness) -> Completeness {
        if self.timed_out {
            Completeness::OutOfTime
        } else {
            completeness
        }
    }
}

/// The mark of a check box or a radio button with `state`.
pub const fn option_mark(state: StateSet) -> Mark {
    if state.is_checked() {
        Mark::Checked
    } else {
        Mark::Unchecked
    }
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use super::*;

    #[rstest]
    #[case::a_timeout(Err(Error::NoAnswer), Err(RoleFailure::TimedOut))]
    #[case::a_failure(Err(Error::Platform("gone".into())), Err(RoleFailure::Failed))]
    #[case::an_answer(Ok(AtspiRole::LABEL), Ok(AtspiRole::LABEL))]
    fn a_timed_out_role_call_is_told_apart(
        #[case] answer: Result<AtspiRole, Error>,
        #[case] expected: Result<AtspiRole, RoleFailure>,
    ) {
        assert_eq!(answered_role(answer), expected);
    }
}
