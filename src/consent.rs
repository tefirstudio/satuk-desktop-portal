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
