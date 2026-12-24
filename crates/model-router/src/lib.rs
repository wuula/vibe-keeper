//! Bounded, credential-free routing policy, without transport, storage or background tasks.
//!
//! A `Turn` belongs to one logical native user turn, including all of its tool continuations.
//! Adapters must retain it across HTTP requests, call `commit` before exposing any irreversible
//! output, and use `current` for subsequent requests in the same tool chain. They must not
//! manufacture portable history or treat an HTTP response boundary as a new user turn.

mod failure;
mod types;

pub use failure::*;
pub use types::*;

use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Instant,
};

#[derive(Clone, Copy, Default)]
enum Availability {
    #[default]
    Ready,
    Until(Instant),
    Disabled,
}

struct Shared {
    catalog: Catalog,
    availability: Mutex<Vec<Availability>>,
    active: AtomicUsize,
}

/// Clones share one immutable catalog, admission counter and bounded cooldown table.
#[derive(Clone)]
pub struct Router(Arc<Shared>);

impl Router {
    /// Builds a complete immutable routing snapshot. No existing state is modified on error.
    ///
    /// # Errors
    /// Rejects invalid IDs/references, duplicates, unbounded data and invalid limits.
    pub fn new(catalog: Catalog) -> Result<Self, RouterError> {
        validate(&catalog)?;
        let availability = vec![Availability::Ready; catalog.routes.len()];
        Ok(Self(Arc::new(Shared {
            catalog,
            availability: Mutex::new(availability),
            active: AtomicUsize::new(0),
        })))
    }

    /// Starts one logical user turn. Function bindings override only a valid explicit target.
    ///
    /// # Errors
    /// Unknown targets/history, incompatible routes, capacity or unavailable shared state fail
    /// closed. There is no queue or automatic retry.
    pub fn begin(&self, request: &TurnRequest) -> Result<Turn, RouterError> {
        let catalog = &self.0.catalog;
        if !target_exists(catalog, request.target) {
            return Err(RouterError::UnknownTarget);
        }
        if request.history == History::Unknown {
            return Err(RouterError::HistoryUnavailable);
        }
        let target = request
            .function
            .and_then(|function| {
                catalog
                    .bindings
                    .iter()
                    .find(|binding| binding.function == function)
            })
            .map_or(request.target, |binding| binding.target);
        let (members, policy) = match target {
            Target::Group(id) => {
                let group = catalog
                    .groups
                    .iter()
                    .find(|group| group.id == id)
                    .ok_or(RouterError::UnknownTarget)?;
                (group.members.clone(), group.fallback)
            }
            Target::Route(id) => (vec![id], FallbackPolicy::default()),
        };
        let candidates: Vec<usize> = members
            .into_iter()
            .filter_map(|id| {
                catalog.routes.iter().position(|route| {
                    route.id == id
                        && route.apis.supports(request.api)
                        && route.capabilities.contains(request.required)
                        && match &request.history {
                            History::Pinned(source) => {
                                source.route == route.id
                                    && source.config == route.config
                                    && source.model == route.model
                                    && source.api == request.api
                            }
                            History::Portable => true,
                            History::Unknown => false,
                        }
                })
            })
            .collect();
        if candidates.is_empty() {
            return Err(RouterError::NoCompatibleRoute);
        }
        self.0
            .active
            .fetch_update(Ordering::AcqRel, Ordering::Acquire, |count| {
                (count < catalog.max_concurrent_turns).then_some(count + 1)
            })
            .map_err(|_| RouterError::Busy)?;
        Ok(Turn {
            shared: self.0.clone(),
            candidates,
            policy,
            cursor: 0,
            phase: Phase::Ready,
            admitted: true,
        })
    }

    #[must_use]
    pub fn active_turns(&self) -> usize {
        self.0.active.load(Ordering::Acquire)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Ready,
    InFlight { index: usize, committed: bool },
    Closed,
}

/// Not cloneable: one owner serializes a turn's dispatch/commit/failure transitions.
pub struct Turn {
    shared: Arc<Shared>,
    candidates: Vec<usize>,
    policy: FallbackPolicy,
    cursor: usize,
    phase: Phase,
    admitted: bool,
}

impl Turn {
    /// Selects the next untried, currently available route. Each route is attempted at most once.
    ///
    /// # Errors
    /// Fails if already in flight/closed, all candidates are cooling down or state is poisoned.
    pub fn next_attempt(&mut self, now: Instant) -> Result<&Route, RouterError> {
        if self.phase != Phase::Ready {
            return Err(RouterError::InvalidState);
        }
        let found = (|| {
            let mut availability = self
                .shared
                .availability
                .lock()
                .map_err(|_| RouterError::StateUnavailable)?;
            for position in self.cursor..self.candidates.len() {
                let index = self.candidates[position];
                let available = match availability[index] {
                    Availability::Ready => true,
                    Availability::Until(deadline) => now >= deadline,
                    Availability::Disabled => false,
                };
                if available {
                    availability[index] = Availability::Ready;
                    return Ok(Some((position, index)));
                }
            }
            Ok(None)
        })();
        match found {
            Ok(Some((position, index))) => {
                self.cursor = position + 1;
                self.phase = Phase::InFlight {
                    index,
                    committed: false,
                };
                Ok(&self.shared.catalog.routes[index])
            }
            result => {
                self.close();
                Err(result.err().unwrap_or(RouterError::AllUnavailable))
            }
        }
    }

    /// The selected route remains fixed through successful tool continuations, even if another
    /// turn cools it down. The adapter must not call `next_attempt` to continue a tool chain.
    #[must_use]
    pub fn current(&self) -> Option<&Route> {
        match self.phase {
            Phase::InFlight { index, .. } => self.shared.catalog.routes.get(index),
            Phase::Ready | Phase::Closed => None,
        }
    }

    /// Must run BEFORE submitting downstream headers/bytes, tool events or other effects.
    /// The commitment applies to the whole user turn and never resets at an HTTP boundary.
    ///
    /// # Errors
    /// Rejects commitment without a selected in-flight route.
    pub fn commit(&mut self) -> Result<(), RouterError> {
        match &mut self.phase {
            Phase::InFlight { committed, .. } => {
                *committed = true;
                Ok(())
            }
            Phase::Ready | Phase::Closed => Err(RouterError::InvalidState),
        }
    }

    /// Records one failed attempt; only explicit eligible failures before commitment can retry.
    ///
    /// # Errors
    /// Invalid/late transitions or poisoned shared state fail closed and never schedule a retry.
    pub fn failed(
        &mut self,
        failure: Failure,
        now: Instant,
    ) -> Result<FailureOutcome, RouterError> {
        let Phase::InFlight { index, committed } = self.phase else {
            return Err(RouterError::InvalidState);
        };
        let eligible = self.policy.permits(failure.classify());
        if eligible {
            let delay = failure
                .retry_after()
                .unwrap_or(self.policy.cooldown)
                .max(self.policy.cooldown);
            let update = (|| {
                let mut availability = self
                    .shared
                    .availability
                    .lock()
                    .map_err(|_| RouterError::StateUnavailable)?;
                let value = &mut availability[index];
                if delay > MAX_COOLDOWN {
                    *value = Availability::Disabled;
                } else if let Some(deadline) = now.checked_add(delay) {
                    *value = match *value {
                        Availability::Disabled => Availability::Disabled,
                        Availability::Until(old) => Availability::Until(old.max(deadline)),
                        Availability::Ready => Availability::Until(deadline),
                    };
                } else {
                    *value = Availability::Disabled;
                }
                Ok(())
            })();
            if let Err(error) = update {
                self.close();
                return Err(error);
            }
        }
        let stop = if committed {
            Some(StopReason::Committed)
        } else if !eligible {
            Some(StopReason::Policy)
        } else if self.cursor == self.candidates.len() {
            Some(StopReason::Exhausted)
        } else {
            None
        };
        if let Some(reason) = stop {
            self.close();
            Ok(FailureOutcome::Stopped(reason))
        } else {
            self.phase = Phase::Ready;
            Ok(FailureOutcome::TryNext)
        }
    }

    /// Finish the entire native user turn, not an individual upstream HTTP request.
    pub fn complete(mut self) {
        self.close();
    }

    fn close(&mut self) {
        self.phase = Phase::Closed;
        if self.admitted {
            self.admitted = false;
            self.shared.active.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

impl Drop for Turn {
    fn drop(&mut self) {
        self.close();
    }
}

fn target_exists(catalog: &Catalog, target: Target) -> bool {
    match target {
        Target::Group(id) => catalog.groups.iter().any(|group| group.id == id),
        Target::Route(id) => catalog.routes.iter().any(|route| route.id == id),
    }
}

fn validate(catalog: &Catalog) -> Result<(), RouterError> {
    let invalid = || RouterError::InvalidCatalog;
    if catalog.routes.is_empty()
        || catalog.routes.len() > MAX_ROUTES
        || catalog.groups.len() > MAX_GROUPS
        || catalog.bindings.len() > 4
        || !(1..=MAX_CONCURRENT_TURNS).contains(&catalog.max_concurrent_turns)
    {
        return Err(invalid());
    }
    for (position, route) in catalog.routes.iter().enumerate() {
        if route.id.0 == 0
            || route.config.id == 0
            || route.model.trim().is_empty()
            || route.model.len() > 256
            || route.model.chars().any(char::is_control)
            || !(route.apis.responses || route.apis.messages)
            || catalog.routes[..position]
                .iter()
                .any(|old| old.id == route.id)
        {
            return Err(invalid());
        }
    }
    for (position, group) in catalog.groups.iter().enumerate() {
        if group.id.0 == 0
            || group.members.is_empty()
            || group.members.len() > MAX_GROUP_MEMBERS
            || group.fallback.cooldown.is_zero()
            || group.fallback.cooldown > MAX_COOLDOWN
            || catalog.groups[..position]
                .iter()
                .any(|old| old.id == group.id)
        {
            return Err(invalid());
        }
        for (index, id) in group.members.iter().enumerate() {
            if group.members[..index].contains(id) || !target_exists(catalog, Target::Route(*id)) {
                return Err(invalid());
            }
        }
    }
    for (position, binding) in catalog.bindings.iter().enumerate() {
        if !target_exists(catalog, binding.target)
            || catalog.bindings[..position]
                .iter()
                .any(|old| old.function == binding.function)
        {
            return Err(invalid());
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixture() -> (Router, TurnRequest) {
        let router = Router::new(Catalog {
            routes: vec![Route {
                id: RouteId(1),
                config: ConfigRef { id: 2, revision: 0 },
                model: "test-model".into(),
                apis: ApiSupport {
                    responses: true,
                    messages: false,
                },
                capabilities: Capabilities::default(),
            }],
            ..Catalog::default()
        })
        .unwrap();
        let request = TurnRequest {
            target: Target::Route(RouteId(1)),
            function: None,
            api: WireApi::Responses,
            required: Capabilities::default(),
            history: History::Portable,
        };
        (router, request)
    }

    fn poison(router: &Router) {
        let shared = router.0.clone();
        let result = std::thread::spawn(move || {
            let _guard = shared.availability.lock().unwrap();
            panic!("intentional shared-state failure");
        })
        .join();
        assert!(result.is_err());
    }

    #[test]
    fn poisoned_cooldown_fails_closed_and_releases_turn_admission() {
        let (router, request) = fixture();
        let mut turn = router.begin(&request).unwrap();
        poison(&router);
        assert_eq!(
            turn.next_attempt(Instant::now()),
            Err(RouterError::StateUnavailable)
        );
        assert_eq!(router.active_turns(), 0);
    }

    #[test]
    fn state_failure_while_recording_quota_never_returns_retry_available() {
        let (router, request) = fixture();
        let mut turn = router.begin(&request).unwrap();
        turn.next_attempt(Instant::now()).unwrap();
        poison(&router);
        assert_eq!(
            turn.failed(
                Failure::Http {
                    status: 429,
                    code: KnownErrorCode::None,
                    retry_after: None,
                },
                Instant::now()
            ),
            Err(RouterError::StateUnavailable)
        );
        assert_eq!(router.active_turns(), 0);
        assert!(turn.current().is_none());
    }
}
