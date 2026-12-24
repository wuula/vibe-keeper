use std::time::Duration;

use crate::FallbackPolicy;

/// Adapters whitelist structured vendor error codes. Never classify by message substring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KnownErrorCode {
    None,
    InsufficientQuota,
    InsufficientBalance,
    RateLimited,
    Overloaded,
}

#[derive(Debug, Clone, Copy)]
pub enum Failure {
    Http {
        status: u16,
        code: KnownErrorCode,
        /// Already parsed by the HTTP adapter (delta seconds or HTTP-date).
        retry_after: Option<Duration>,
    },
    /// The transport proves no request bytes were sent to any upstream.
    ConnectBeforeSend,
    /// Includes timeout after send, lost response and interrupted streams.
    TransportOutcomeUnknown,
    Cancelled,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureClass {
    Authentication,
    Quota,
    RateLimit,
    Balance,
    Overload,
    ConnectBeforeSend,
    OutcomeUnknown,
    Cancelled,
    Other,
}

impl Failure {
    #[must_use]
    pub const fn classify(self) -> FailureClass {
        match self {
            Self::ConnectBeforeSend => FailureClass::ConnectBeforeSend,
            Self::TransportOutcomeUnknown => FailureClass::OutcomeUnknown,
            Self::Cancelled => FailureClass::Cancelled,
            // Auth failures must never be hidden by another key/provider.
            Self::Http {
                status: 401 | 403, ..
            } => FailureClass::Authentication,
            Self::Http {
                status: 402 | 429,
                code: KnownErrorCode::InsufficientBalance,
                ..
            } => FailureClass::Balance,
            Self::Http {
                status: 429,
                code: KnownErrorCode::InsufficientQuota,
                ..
            } => FailureClass::Quota,
            Self::Http {
                status: 429,
                code: KnownErrorCode::None | KnownErrorCode::RateLimited,
                ..
            } => FailureClass::RateLimit,
            Self::Http {
                status: 503,
                code: KnownErrorCode::None | KnownErrorCode::Overloaded,
                ..
            } => FailureClass::Overload,
            Self::Http { .. } => FailureClass::Other,
        }
    }

    pub(crate) const fn retry_after(self) -> Option<Duration> {
        match self {
            Self::Http { retry_after, .. } => retry_after,
            _ => None,
        }
    }
}

impl FallbackPolicy {
    pub(crate) const fn permits(self, class: FailureClass) -> bool {
        match class {
            FailureClass::Quota => self.quota,
            FailureClass::RateLimit => self.rate_limit,
            FailureClass::Balance => self.balance,
            FailureClass::Overload => self.overload,
            FailureClass::ConnectBeforeSend => self.connect_before_send,
            _ => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StopReason {
    Committed,
    Policy,
    Exhausted,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FailureOutcome {
    /// Another attempt may be selected; cooldown/compatibility are rechecked then.
    TryNext,
    Stopped(StopReason),
}
