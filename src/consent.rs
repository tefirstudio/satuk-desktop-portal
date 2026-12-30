use std::collections::BTreeMap;
use std::fmt;
use std::time::Instant;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Kind {
    Screenshot,
}

impl Kind {
    pub fn key(self) -> &'static str {
        match self {
            Kind::Screenshot => "screenshot",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub enum Target {
    Output,
    Window,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum State {
    Requested,
    Prompting,
    Granted,
    Capturing,
    Delivered,
    Denied,
    Cancelled,
    Revoked,
}

impl State {
    pub fn is_terminal(self) -> bool {
        matches!(
            self,
            State::Delivered | State::Denied | State::Cancelled | State::Revoked
        )
    }

    pub fn key(self) -> &'static str {
        match self {
            State::Requested => "requested",
            State::Prompting => "prompting",
            State::Granted => "granted",
            State::Capturing => "capturing",
            State::Delivered => "delivered",
            State::Denied => "denied",
            State::Cancelled => "cancelled",
            State::Revoked => "revoked",
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Event {
    Prompt,
    Grant,
    StartCapture,
    Deliver,
    Deny,
    Fail,
    Stop,
    Lock,
    Unlock,
    RequesterGone,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum TransitionError {
    UnknownRequest,
    InvalidTransition { from: State, event: Event },
}

impl fmt::Display for TransitionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            TransitionError::UnknownRequest => write!(f, "unknown request"),
            TransitionError::InvalidTransition { from, event } => {
                write!(f, "event {:?} is invalid in state {:?}", event, from)
            }
        }
    }
}

impl std::error::Error for TransitionError {}

pub fn transition(state: State, event: Event) -> Result<State, TransitionError> {
    if state.is_terminal() {
        return match event {
            Event::Lock | Event::Unlock => Ok(state),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        };
    }
    match event {
        Event::Prompt => match state {
            State::Requested => Ok(State::Prompting),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Grant => match state {
            State::Requested | State::Prompting => Ok(State::Granted),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::StartCapture => match state {
            State::Granted => Ok(State::Capturing),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Deliver => match state {
            State::Capturing => Ok(State::Delivered),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Deny => Ok(State::Denied),
        Event::Fail => match state {
            State::Granted | State::Capturing => Ok(State::Denied),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Stop => match state {
            State::Granted | State::Capturing => Ok(State::Revoked),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Lock => match state {
            State::Requested | State::Prompting => Ok(State::Denied),
            State::Granted | State::Capturing => Ok(State::Revoked),
            _ => Err(TransitionError::InvalidTransition { from: state, event }),
        },
        Event::Unlock => Ok(state),
        Event::RequesterGone => Ok(State::Cancelled),
    }
}

#[derive(Clone, Debug)]
pub struct Request {
    pub id: u64,
    pub owner: String,
    pub kind: Kind,
    pub target: Target,
    pub state: State,
    pub started: Instant,
    pub stopped: bool,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum RegisterError {
    PendingDuplicate { pending_id: u64 },
}

pub struct StateChange {
    pub id: u64,
    pub from: State,
    pub to: State,
}

#[derive(Default)]
pub struct Registry {
    next_id: u64,
    requests: BTreeMap<u64, Request>,
}

impl Registry {
    pub fn new() -> Registry {
        Registry {
            next_id: 1,
            requests: BTreeMap::new(),
        }
    }

    pub fn register(
        &mut self,
        owner: &str,
        kind: Kind,
        target: Target,
    ) -> Result<u64, RegisterError> {
        let pending = self
            .requests
            .values()
            .find(|request| request.owner == owner && !request.state.is_terminal());
        if let Some(pending) = pending {
            return Err(RegisterError::PendingDuplicate {
                pending_id: pending.id,
            });
        }
        let id = self.next_id;
        self.next_id += 1;
        self.requests.insert(
            id,
            Request {
                id,
                owner: owner.to_owned(),
                kind,
                target,
                state: State::Requested,
                started: Instant::now(),
                stopped: false,
            },
        );
        Ok(id)
    }

    pub fn apply(&mut self, id: u64, event: Event) -> Result<StateChange, TransitionError> {
        let request = self
            .requests
            .get_mut(&id)
            .ok_or(TransitionError::UnknownRequest)?;
        let next = transition(request.state, event)?;
        let change = StateChange {
            id,
            from: request.state,
            to: next,
        };
        request.state = next;
        request.stopped = event == Event::Stop;
        Ok(change)
    }

    pub fn apply_lock(&mut self) -> Vec<StateChange> {
        let ids: Vec<u64> = self
            .requests
            .values()
            .filter(|request| !request.state.is_terminal())
            .map(|request| request.id)
            .collect();
        let mut changes = Vec::new();
        for id in ids {
            if let Ok(change) = self.apply(id, Event::Lock) {
                changes.push(change);
            }
        }
        changes
    }

    pub fn apply_owner_gone(&mut self, owner: &str) -> Vec<StateChange> {
        let ids: Vec<u64> = self
            .requests
            .values()
            .filter(|request| request.owner == owner && !request.state.is_terminal())
            .map(|request| request.id)
            .collect();
        let mut changes = Vec::new();
        for id in ids {
            if let Ok(change) = self.apply(id, Event::RequesterGone) {
                changes.push(change);
            }
        }
        changes
    }

    pub fn apply_stop(&mut self) -> Vec<StateChange> {
        let ids: Vec<u64> = self
            .requests
            .values()
            .filter(|request| matches!(request.state, State::Granted | State::Capturing))
            .map(|request| request.id)
            .collect();
        let mut changes = Vec::new();
        for id in ids {
            if let Ok(change) = self.apply(id, Event::Stop) {
                changes.push(change);
            }
        }
        changes
    }

    pub fn apply_termination(&mut self) -> Vec<StateChange> {
        let ids: Vec<u64> = self
            .requests
            .values()
            .filter(|request| !request.state.is_terminal())
            .map(|request| request.id)
            .collect();
        let mut changes = Vec::new();
        for id in ids {
            let event = match self.get(id).map(|request| request.state) {
                Some(State::Granted) | Some(State::Capturing) => Event::Stop,
                Some(_) => Event::RequesterGone,
                None => continue,
            };
            if let Ok(change) = self.apply(id, event) {
                changes.push(change);
            }
        }
        changes
    }

    pub fn get(&self, id: u64) -> Option<&Request> {
        self.requests.get(&id)
    }

    pub fn request_owner(&self, id: u64) -> Option<&str> {
        self.requests.get(&id).map(|request| request.owner.as_str())
    }

    pub fn has_owner(&self, owner: &str) -> bool {
        self.requests
            .values()
            .any(|request| request.owner == owner && !request.state.is_terminal())
    }

    pub fn requests(&self) -> impl Iterator<Item = &Request> {
        self.requests.values()
    }

    pub fn len(&self) -> usize {
        self.requests.len()
    }

    pub fn is_empty(&self) -> bool {
        self.requests.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn registry_with(owner: &str) -> (Registry, u64) {
        let mut registry = Registry::new();
        let id = registry
            .register(owner, Kind::Screenshot, Target::Output)
            .expect("register");
        (registry, id)
    }

    fn state_of(registry: &Registry, id: u64) -> State {
        registry.get(id).expect("request").state
    }

    #[test]
    fn allow_lifecycle_reaches_delivered() {
        let mut registry = Registry::new();
        let id = registry
            .register(":1.2", Kind::Screenshot, Target::Output)
            .expect("register");
        assert_eq!(state_of(&registry, id), State::Requested);
        registry.apply(id, Event::Grant).expect("grant");
        assert_eq!(state_of(&registry, id), State::Granted);
        registry.apply(id, Event::StartCapture).expect("capture");
        assert_eq!(state_of(&registry, id), State::Capturing);
        registry.apply(id, Event::Deliver).expect("deliver");
        assert_eq!(state_of(&registry, id), State::Delivered);
    }

    #[test]
    fn prompt_moves_to_prompting_then_grant() {
        let (mut registry, id) = registry_with(":1.3");
        registry.apply(id, Event::Prompt).expect("prompt");
        assert_eq!(state_of(&registry, id), State::Prompting);
        registry.apply(id, Event::Grant).expect("grant");
        assert_eq!(state_of(&registry, id), State::Granted);
    }

    #[test]
    fn prompt_is_invalid_after_grant() {
        let (mut registry, id) = registry_with(":1.3");
        registry.apply(id, Event::Grant).expect("grant");
        assert!(registry.apply(id, Event::Prompt).is_err());
    }

    #[test]
    fn explicit_deny_is_final() {
        let (mut registry, id) = registry_with(":1.4");
        registry.apply(id, Event::Prompt).expect("prompt");
        registry.apply(id, Event::Deny).expect("deny");
        assert_eq!(state_of(&registry, id), State::Denied);
        assert!(registry.apply(id, Event::Deny).is_err());
        assert!(registry.apply(id, Event::Grant).is_err());
        assert!(registry.apply(id, Event::Deliver).is_err());
    }

    #[test]
    fn deliver_requires_capturing() {
        let (mut registry, id) = registry_with(":1.5");
        assert!(registry.apply(id, Event::Deliver).is_err());
        registry.apply(id, Event::Grant).expect("grant");
        assert!(registry.apply(id, Event::Deliver).is_err());
    }

    #[test]
    fn lock_denies_prompting_and_requested() {
        for setup in [false, true] {
            let (mut registry, id) = registry_with(":1.6");
            if setup {
                registry.apply(id, Event::Prompt).expect("prompt");
            }
            let changes = registry.apply_lock();
            assert_eq!(changes.len(), 1);
            assert_eq!(
                changes[0].from,
                if setup {
                    State::Prompting
                } else {
                    State::Requested
                }
            );
            assert_eq!(changes[0].to, State::Denied);
            assert_eq!(state_of(&registry, id), State::Denied);
        }
    }

    #[test]
    fn lock_revokes_granted_and_capturing() {
        for setup in [false, true] {
            let (mut registry, id) = registry_with(":1.7");
            registry.apply(id, Event::Grant).expect("grant");
            if setup {
                registry.apply(id, Event::StartCapture).expect("capture");
            }
            let changes = registry.apply_lock();
            assert_eq!(changes[0].to, State::Revoked);
            assert_eq!(state_of(&registry, id), State::Revoked);
        }
    }

    #[test]
    fn unlock_restores_nothing() {
        let (mut registry, id) = registry_with(":1.8");
        registry.apply(id, Event::Grant).expect("grant");
        registry.apply_lock();
        registry.apply(id, Event::Unlock).expect("unlock");
        assert_eq!(state_of(&registry, id), State::Revoked);
        let (mut registry, id) = registry_with(":1.9");
        registry.apply(id, Event::Prompt).expect("prompt");
        registry.apply(id, Event::Unlock).expect("unlock");
        assert_eq!(state_of(&registry, id), State::Prompting);
    }

    #[test]
    fn lock_on_terminal_states_is_a_no_op() {
        let (mut registry, id) = registry_with(":1.10");
        registry.apply(id, Event::Deny).expect("deny");
        registry.apply(id, Event::Lock).expect("lock");
        assert_eq!(state_of(&registry, id), State::Denied);
    }

    #[test]
    fn requester_gone_cancels_every_active_state() {
        let expected = [
            State::Requested,
            State::Prompting,
            State::Granted,
            State::Capturing,
        ];
        for target_state in expected {
            let mut registry = Registry::new();
            let first = registry
                .register(":1.11", Kind::Screenshot, Target::Output)
                .expect("register");
            match target_state {
                State::Requested => {}
                State::Prompting => {
                    registry.apply(first, Event::Prompt).expect("prompt");
                }
                State::Granted => {
                    registry.apply(first, Event::Grant).expect("grant");
                }
                State::Capturing => {
                    registry.apply(first, Event::Grant).expect("grant");
                    registry.apply(first, Event::StartCapture).expect("capture");
                }
                _ => {}
            }
            let changes = registry.apply_owner_gone(":1.11");
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].to, State::Cancelled);
            assert_eq!(state_of(&registry, first), State::Cancelled);
        }
    }

    #[test]
    fn second_request_from_same_owner_is_rejected() {
        let (mut registry, id) = registry_with(":1.12");
        let error = registry
            .register(":1.12", Kind::Screenshot, Target::Output)
            .expect_err("duplicate");
        assert_eq!(error, RegisterError::PendingDuplicate { pending_id: id });
    }

    #[test]
    fn new_request_allowed_after_terminal_state() {
        let (mut registry, id) = registry_with(":1.13");
        registry.apply(id, Event::Deny).expect("deny");
        let second = registry
            .register(":1.13", Kind::Screenshot, Target::Output)
            .expect("register after denial");
        assert_ne!(id, second);
    }

    #[test]
    fn duplicate_rule_ignores_other_owners() {
        let (mut registry, _) = registry_with(":1.14");
        let other = registry
            .register(":1.15", Kind::Screenshot, Target::Output)
            .expect("other owner");
        assert_eq!(state_of(&registry, other), State::Requested);
    }

    #[test]
    fn fail_only_from_granted_or_capturing() {
        let (mut registry, id) = registry_with(":1.16");
        assert!(registry.apply(id, Event::Fail).is_err());
        registry.apply(id, Event::Grant).expect("grant");
        registry.apply(id, Event::Fail).expect("fail");
        assert_eq!(state_of(&registry, id), State::Denied);
        let (mut registry, id) = registry_with(":1.17");
        registry.apply(id, Event::Grant).expect("grant");
        registry.apply(id, Event::StartCapture).expect("capture");
        registry.apply(id, Event::Fail).expect("fail");
        assert_eq!(state_of(&registry, id), State::Denied);
    }

    #[test]
    fn unknown_request_errors() {
        let mut registry = Registry::new();
        assert!(registry.apply(99, Event::Deny).is_err());
        assert_eq!(registry.len(), 0);
        assert!(registry.is_empty());
    }

    #[test]
    fn terminal_states_are_recognized() {
        assert!(State::Delivered.is_terminal());
        assert!(State::Denied.is_terminal());
        assert!(State::Cancelled.is_terminal());
        assert!(State::Revoked.is_terminal());
        assert!(!State::Requested.is_terminal());
        assert!(!State::Prompting.is_terminal());
        assert!(!State::Granted.is_terminal());
        assert!(!State::Capturing.is_terminal());
    }

    #[test]
    fn ids_are_monotonic() {
        let mut registry = Registry::new();
        let a = registry
            .register(":1.18", Kind::Screenshot, Target::Window)
            .expect("a");
        let b = registry
            .register(":1.19", Kind::Screenshot, Target::Output)
            .expect("b");
        assert!(b > a);
        assert_eq!(registry.len(), 2);
        assert_eq!(registry.get(a).expect("a").target, Target::Window);
    }

    #[test]
    fn stop_revokes_granted_and_capturing() {
        for setup in [false, true] {
            let (mut registry, id) = registry_with(":1.20");
            registry.apply(id, Event::Grant).expect("grant");
            if setup {
                registry.apply(id, Event::StartCapture).expect("capture");
            }
            let changes = registry.apply_stop();
            assert_eq!(changes.len(), 1);
            assert_eq!(changes[0].to, State::Revoked);
            assert_eq!(state_of(&registry, id), State::Revoked);
            assert!(registry.get(id).expect("request").stopped);
        }
    }

    #[test]
    fn stop_is_invalid_outside_the_active_capture_states() {
        let (mut registry, id) = registry_with(":1.21");
        assert!(registry.apply(id, Event::Stop).is_err());
        registry.apply(id, Event::Prompt).expect("prompt");
        assert!(registry.apply(id, Event::Stop).is_err());
        let (mut registry, id) = registry_with(":1.22");
        registry.apply(id, Event::Deny).expect("deny");
        assert!(registry.apply(id, Event::Stop).is_err());
    }

    #[test]
    fn apply_stop_only_touches_granted_and_capturing() {
        let mut registry = Registry::new();
        let quiet = registry
            .register(":1.23", Kind::Screenshot, Target::Output)
            .expect("register");
        registry.apply(quiet, Event::Prompt).expect("prompt");
        let busy = registry
            .register(":1.24", Kind::Screenshot, Target::Output)
            .expect("register");
        registry.apply(busy, Event::Grant).expect("grant");
        let changes = registry.apply_stop();
        assert_eq!(changes.len(), 1);
        assert_eq!(changes[0].id, busy);
        assert_eq!(state_of(&registry, quiet), State::Prompting);
    }

    #[test]
    fn termination_cancels_prompting_and_revokes_capturing() {
        let mut registry = Registry::new();
        let pending = registry
            .register(":1.25", Kind::Screenshot, Target::Output)
            .expect("register");
        registry.apply(pending, Event::Prompt).expect("prompt");
        let active = registry
            .register(":1.26", Kind::Screenshot, Target::Output)
            .expect("register");
        registry.apply(active, Event::Grant).expect("grant");
        registry
            .apply(active, Event::StartCapture)
            .expect("capture");
        let changes = registry.apply_termination();
        assert_eq!(changes.len(), 2);
        assert_eq!(state_of(&registry, pending), State::Cancelled);
        assert_eq!(state_of(&registry, active), State::Revoked);
        assert!(registry.get(active).expect("request").stopped);
        assert!(!registry.get(pending).expect("request").stopped);
    }

    #[test]
    fn a_lock_keeps_the_stop_reason_clear() {
        let (mut registry, id) = registry_with(":1.27");
        registry.apply(id, Event::Grant).expect("grant");
        registry.apply(id, Event::Lock).expect("lock");
        assert!(!registry.get(id).expect("request").stopped);
    }
}
