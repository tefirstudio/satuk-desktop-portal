use crate::locale::{Catalog, Language};

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum SessionKind {
    Wayland,
    X11,
}

impl SessionKind {
    pub const ALL: [SessionKind; 2] = [SessionKind::Wayland, SessionKind::X11];

    pub fn key(self) -> &'static str {
        match self {
            SessionKind::Wayland => "wayland",
            SessionKind::X11 => "x11",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Operation {
    Screenshot,
    Screencast,
}

impl Operation {
    pub const ALL: [Operation; 2] = [Operation::Screenshot, Operation::Screencast];

    pub fn key(self) -> &'static str {
        match self {
            Operation::Screenshot => "screenshot",
            Operation::Screencast => "screencast",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Capability {
    Supported,
    Blocked,
    Unsupported,
}

impl Capability {
    pub fn key(self) -> &'static str {
        match self {
            Capability::Supported => "supported",
            Capability::Blocked => "blocked",
            Capability::Unsupported => "unsupported",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Outcome {
    Supported,
    Blocked,
    Unsupported,
    Failed,
}

impl Outcome {
    pub fn key(self) -> &'static str {
        match self {
            Outcome::Supported => "supported",
            Outcome::Blocked => "blocked",
            Outcome::Unsupported => "unsupported",
            Outcome::Failed => "failed",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Entry {
    pub capability: Capability,
    pub explanation_key: &'static str,
}

pub fn entry(kind: SessionKind, operation: Operation) -> Entry {
    match (kind, operation) {
        (SessionKind::X11, Operation::Screenshot) => Entry {
            capability: Capability::Supported,
            explanation_key: "matrix.x11-screenshot",
        },
        (SessionKind::Wayland, Operation::Screenshot) => Entry {
            capability: Capability::Blocked,
            explanation_key: "matrix.wayland-screenshot",
        },
        (SessionKind::X11, Operation::Screencast) => Entry {
            capability: Capability::Unsupported,
            explanation_key: "matrix.x11-screencast",
        },
        (SessionKind::Wayland, Operation::Screencast) => Entry {
            capability: Capability::Blocked,
            explanation_key: "matrix.wayland-screencast",
        },
    }
}

pub fn cells() -> Vec<(SessionKind, Operation)> {
    let mut out = Vec::new();
    for kind in SessionKind::ALL {
        for operation in Operation::ALL {
            out.push((kind, operation));
        }
    }
    out
}

pub fn explanation(
    kind: SessionKind,
    operation: Operation,
    language: Language,
    catalog: &Catalog,
) -> String {
    catalog.text(language, entry(kind, operation).explanation_key)
}

pub fn runtime_outcome(kind: SessionKind, operation: Operation) -> Outcome {
    match entry(kind, operation).capability {
        Capability::Supported => Outcome::Supported,
        Capability::Blocked => Outcome::Blocked,
        Capability::Unsupported => Outcome::Unsupported,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::locale::Catalog;

    #[test]
    fn capabilities_match_the_capability_matrix() {
        assert_eq!(
            entry(SessionKind::X11, Operation::Screenshot).capability,
            Capability::Supported
        );
        assert_eq!(
            entry(SessionKind::Wayland, Operation::Screenshot).capability,
            Capability::Blocked
        );
        assert_eq!(
            entry(SessionKind::X11, Operation::Screencast).capability,
            Capability::Unsupported
        );
        assert_eq!(
            entry(SessionKind::Wayland, Operation::Screencast).capability,
            Capability::Blocked
        );
    }

    #[test]
    fn every_cell_has_an_explanation_in_both_catalogs() {
        let catalog = Catalog::embedded();
        for (kind, operation) in cells() {
            for language in Language::ALL {
                let text = explanation(kind, operation, language, catalog);
                assert!(!text.trim().is_empty());
                let key = entry(kind, operation).explanation_key;
                assert!(
                    catalog.contains(language, key),
                    "missing {key} for {}",
                    language.code()
                );
            }
        }
    }

    #[test]
    fn every_cell_has_a_distinct_explanation_key() {
        let mut keys = Vec::new();
        for (kind, operation) in cells() {
            let key = entry(kind, operation).explanation_key;
            assert!(!keys.contains(&key));
            keys.push(key);
        }
        assert_eq!(keys.len(), 4);
    }

    #[test]
    fn runtime_outcome_follows_capability() {
        assert_eq!(
            runtime_outcome(SessionKind::X11, Operation::Screenshot),
            Outcome::Supported
        );
        assert_eq!(
            runtime_outcome(SessionKind::Wayland, Operation::Screenshot),
            Outcome::Blocked
        );
        assert_eq!(
            runtime_outcome(SessionKind::X11, Operation::Screencast),
            Outcome::Unsupported
        );
        assert_eq!(
            runtime_outcome(SessionKind::Wayland, Operation::Screencast),
            Outcome::Blocked
        );
        assert_eq!(Outcome::Failed.key(), "failed");
    }

    #[test]
    fn cells_cover_all_kinds_and_operations() {
        let cells = cells();
        assert_eq!(cells.len(), SessionKind::ALL.len() * Operation::ALL.len());
        for kind in SessionKind::ALL {
            for operation in Operation::ALL {
                assert!(cells.contains(&(kind, operation)));
            }
        }
    }
}
