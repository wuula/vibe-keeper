use std::{
    collections::{HashMap, HashSet},
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use vibe_core::attention::{AttentionEvent, AttentionKind};
use vibe_i18n::notification as text;
use vibe_protocol::{
    ConversationMessage, ConversationRole, ConversationTerminalReplyResult,
    ConversationTerminalStatus, Locale, TerminalReplyReason,
};

const MAX_DETAILS: usize = 4;
const MAX_SESSIONS: usize = 4096;
/// First attempt after the terminal event, so a late transcript flush is already visible.
const INITIAL_DELAY: Duration = Duration::from_millis(120);
/// Recoverable-only retries; permanent rejections never wait again.
const RETRY_DELAYS: [Duration; 2] = [Duration::from_millis(300), Duration::from_millis(800)];
/// Hard budget for preparing one batch of notifications. A single read may use all of what is
/// left: abandoning a slow read and starting it again only makes a busy computer slower (ADR0574).
const PREPARE_BUDGET: Duration = Duration::from_secs(3);

type ReplyFuture = Pin<Box<dyn Future<Output = ReplyRead> + Send>>;

/// One bounded attempt at a terminal reply, already mapped from the Service response.
pub(super) enum ReplyRead {
    /// The dedicated three-state read answered for this exact terminal turn.
    Terminal(ConversationTerminalReplyResult),
    /// The Service could not answer at all: transport failure, timeout, or an unavailable reader.
    Unavailable,
}

impl ReplyRead {
    pub(super) fn terminal(result: ConversationTerminalReplyResult) -> Self {
        Self::Terminal(result)
    }
}

/// The exact terminal identity a caller asked the Service to read.
#[derive(Clone)]
pub(super) struct TerminalTarget {
    pub session_id: String,
    pub turn_id: String,
    pub status: ConversationTerminalStatus,
}

/// Shared, repeatable reply reader used by every bounded retry of one batch.
pub(super) type ReplyReader = Arc<dyn Fn(TerminalTarget) -> ReplyFuture + Send + Sync>;
/// Returns true when preparation must stop immediately (policy change, disable, exit).
pub(super) type CancelCheck = Arc<dyn Fn() -> bool + Send + Sync>;

pub(super) struct PreparedBatch {
    pub notifications: Vec<Notification>,
    /// Non-sensitive reason codes, kept in memory only for counting and tests.
    pub reasons: Vec<TerminalReplyReason>,
}

// Notification text is transient and must not acquire a Debug/logging implementation.
#[derive(Clone)]
pub(super) struct NotificationIdentity {
    pub session_id: String,
    pub turn_id: Option<String>,
    pub completed_only: bool,
}

pub(super) struct Notification {
    pub identity: Option<NotificationIdentity>,
    pub title: String,
    pub body: String,
    pub(super) failure_only: bool,
    pub(super) without_failure: Option<NotificationContent>,
}

// A mixed failed/paused notification needs a safe variant for channels that disabled failures.
pub(super) struct NotificationContent {
    title: String,
    body: String,
}

impl Notification {
    pub(super) fn content(&self, error_enabled: bool) -> Option<(&str, &str)> {
        if error_enabled {
            return Some((&self.title, &self.body));
        }
        if let Some(content) = &self.without_failure {
            return Some((&content.title, &content.body));
        }
        (!self.failure_only).then_some((&self.title, &self.body))
    }
}

#[derive(Clone)]
struct Context {
    id: String,
    tool: String,
    name: String,
    project: String,
    status: String,
    turn_id: Option<String>,
    kinds: Vec<AttentionKind>,
}

pub(super) struct PendingNotifications {
    contexts: Vec<Context>,
    remaining: Vec<RemainingContext>,
}

struct RemainingContext {
    id: String,
    kinds: Vec<AttentionKind>,
}

/// Selects the notification contexts for one observation round.
///
/// A session with duplicate rows is ambiguous: it still counts toward the overflow summary, but
/// no private path or reply is attached to it.
pub(super) fn observe_pending(
    events: &[AttentionEvent],
    snapshot: Option<&super::SessionSnapshot>,
) -> PendingNotifications {
    let mut current = HashMap::new();
    if let Some(snapshot) = snapshot {
        for (index, row) in snapshot
            .sessions
            .iter()
            .filter(|row| super::attention::source_available(snapshot, &row.id))
            .enumerate()
        {
            // A duplicate row makes the session ambiguous, even beyond the retained capacity.
            if let Some(previous) = current.get_mut(row.id.as_str()) {
                *previous = None;
            } else if index < MAX_SESSIONS {
                current.insert(row.id.as_str(), Some(row));
            }
        }
    }
    let mut seen = HashSet::new();
    let mut contexts: Vec<Context> = Vec::new();
    let mut remaining: Vec<RemainingContext> = Vec::new();
    for event in events {
        if let Some(context) = contexts
            .iter_mut()
            .find(|context| context.id == event.session_id)
        {
            if !context.kinds.contains(&event.kind) {
                context.kinds.push(event.kind);
            }
            continue;
        }
        if let Some(context) = remaining
            .iter_mut()
            .find(|context| context.id == event.session_id)
        {
            if !context.kinds.contains(&event.kind) {
                context.kinds.push(event.kind);
            }
            continue;
        }
        if !seen.insert(event.session_id.as_str()) {
            continue;
        }
        let row = current.get(event.session_id.as_str()).copied().flatten();
        if let Some(row) = row.filter(|_| contexts.len() < MAX_DETAILS) {
            contexts.push(Context {
                id: row.id.clone(),
                tool: row.tool.clone(),
                name: row.name.clone(),
                project: row.project.clone(),
                status: row.status.clone(),
                turn_id: row.native_turn_id.clone(),
                kinds: vec![event.kind],
            });
        } else {
            remaining.push(RemainingContext {
                id: event.session_id.clone(),
                kinds: vec![event.kind],
            });
        }
    }
    PendingNotifications {
        contexts,
        remaining,
    }
}

impl PendingNotifications {
    pub fn is_empty(&self) -> bool {
        self.contexts.is_empty() && self.remaining.is_empty()
    }

    pub async fn prepare(
        self,
        read: ReplyReader,
        cancel: CancelCheck,
        locale: Locale,
    ) -> PreparedBatch {
        let mut reads = tokio::task::JoinSet::new();
        let mut snippets = vec![None; self.contexts.len()];
        for (index, context) in self.contexts.iter().enumerate() {
            if !context.can_read_reply() {
                continue;
            }
            let context = context.clone();
            let read = Arc::clone(&read);
            let cancel = Arc::clone(&cancel);
            reads.spawn(async move { (index, resolve_reply(&context, read, cancel).await) });
        }
        let mut reasons = Vec::new();
        while let Some(result) = reads.join_next().await {
            let Ok((index, resolution)) = result else {
                continue;
            };
            match resolution {
                Resolution::Snippet(snippet) => snippets[index] = snippet,
                Resolution::Reason(reason) => reasons.push(reason),
                // A policy change, disable, or exit drops the whole batch instead of delivering.
                Resolution::Cancelled => {
                    return PreparedBatch {
                        notifications: Vec::new(),
                        reasons,
                    };
                }
            }
        }
        let mut notifications: Vec<_> = self
            .contexts
            .iter()
            .zip(snippets)
            .map(|(context, snippet)| context.notification(snippet.as_deref(), locale))
            .collect();
        if !self.remaining.is_empty() {
            let total = self.remaining.len();
            let includes_failure = self
                .remaining
                .iter()
                .any(|context| context.kinds.contains(&AttentionKind::Failed));
            let without_failure = self
                .remaining
                .iter()
                .filter(|context| {
                    context
                        .kinds
                        .iter()
                        .any(|kind| *kind != AttentionKind::Failed)
                })
                .count();
            notifications.push(Notification {
                identity: None,
                title: text::summary_title(locale).into(),
                body: text::summary_body(locale).replace("{}", &total.to_string()),
                failure_only: includes_failure && without_failure == 0,
                without_failure: (includes_failure && without_failure > 0).then(|| {
                    NotificationContent {
                        title: text::summary_title(locale).into(),
                        body: text::summary_body(locale)
                            .replace("{}", &without_failure.to_string()),
                    }
                }),
            });
        }
        PreparedBatch {
            notifications,
            reasons,
        }
    }
}

enum Resolution {
    Snippet(Option<String>),
    Reason(TerminalReplyReason),
    Cancelled,
}

#[cfg(test)]
impl PendingNotifications {
    /// Prepares one batch with a permanently rejected reply, for tests that only exercise the
    /// observation and dispatch loops.
    pub(super) async fn prepare_without_reply(self, locale: Locale) -> Vec<Notification> {
        let reader: ReplyReader = Arc::new(|_| {
            Box::pin(async {
                ReplyRead::terminal(ConversationTerminalReplyResult::Rejected {
                    reason: TerminalReplyReason::IdentityMismatch,
                })
            })
        });
        self.prepare(reader, Arc::new(|| false), locale)
            .await
            .notifications
    }
}

/// Reads one terminal reply with the bounded, recoverable-only retry schedule.
async fn resolve_reply(context: &Context, read: ReplyReader, cancel: CancelCheck) -> Resolution {
    let Some(target) = context.target() else {
        return Resolution::Snippet(None);
    };
    let started = tokio::time::Instant::now();
    let mut delay = INITIAL_DELAY;
    let mut retries = RETRY_DELAYS.iter();
    loop {
        if cancel() {
            return Resolution::Cancelled;
        }
        if started.elapsed() + delay > PREPARE_BUDGET {
            return Resolution::Reason(TerminalReplyReason::Deadline);
        }
        tokio::time::sleep(delay).await;
        if cancel() {
            return Resolution::Cancelled;
        }
        let left = PREPARE_BUDGET.saturating_sub(started.elapsed());
        let outcome = tokio::time::timeout(left, read(target.clone()))
            .await
            .unwrap_or(ReplyRead::Unavailable);
        match outcome {
            ReplyRead::Terminal(ConversationTerminalReplyResult::Confirmed { message }) => {
                return Resolution::Snippet(snippet_for(&message));
            }
            ReplyRead::Terminal(ConversationTerminalReplyResult::Rejected { reason })
                if !recoverable(reason) =>
            {
                return Resolution::Reason(reason);
            }
            ReplyRead::Terminal(_) | ReplyRead::Unavailable => match retries.next() {
                Some(next) => delay = *next,
                None => return Resolution::Reason(TerminalReplyReason::Deadline),
            },
        }
    }
}

/// Only a still-flushing transcript or a temporarily unavailable reader may be retried.
fn recoverable(reason: TerminalReplyReason) -> bool {
    matches!(
        reason,
        TerminalReplyReason::TranscriptPending
            | TerminalReplyReason::ReaderUnavailable
            | TerminalReplyReason::SourceUnavailable
    )
}

/// The confirmed Service snippet is already bounded and filtered; only re-shorten here.
fn snippet_for(message: &ConversationMessage) -> Option<String> {
    if message.role != ConversationRole::Assistant {
        return None;
    }
    let snippet = shorten(&message.text, 100);
    (!snippet.is_empty()).then_some(snippet)
}

impl Context {
    fn can_read_reply(&self) -> bool {
        self.target().is_some()
    }

    /// The exact terminal identity this notification is about, when one was proven.
    fn target(&self) -> Option<TerminalTarget> {
        let status = match self.status.as_str() {
            "completed" => ConversationTerminalStatus::Completed,
            "failed" => ConversationTerminalStatus::Failed,
            _ => return None,
        };
        Some(TerminalTarget {
            session_id: self.id.clone(),
            turn_id: self.turn_id.clone()?,
            status,
        })
    }

    fn notification(&self, snippet: Option<&str>, locale: Locale) -> Notification {
        let content = self.notification_content(&self.kinds, snippet, locale);
        let has_failure = self.kinds.contains(&AttentionKind::Failed);
        let without_failure = has_failure
            .then(|| {
                self.kinds
                    .iter()
                    .copied()
                    .filter(|kind| *kind != AttentionKind::Failed)
                    .collect::<Vec<_>>()
            })
            .filter(|kinds| !kinds.is_empty())
            .map(|kinds| self.notification_content(&kinds, None, locale));
        Notification {
            identity: Some(NotificationIdentity {
                session_id: self.id.clone(),
                turn_id: self.turn_id.clone(),
                completed_only: self.kinds == [AttentionKind::Completed],
            }),
            title: content.title,
            body: content.body,
            failure_only: has_failure && without_failure.is_none(),
            without_failure,
        }
    }

    fn notification_content(
        &self,
        kinds: &[AttentionKind],
        snippet: Option<&str>,
        locale: Locale,
    ) -> NotificationContent {
        let kind = kinds
            .iter()
            .map(|kind| match kind {
                AttentionKind::Completed => text::reply_completed(locale),
                AttentionKind::Failed => text::reply_failed(locale),
                AttentionKind::GuardPaused => text::guard_paused(locale),
            })
            .collect::<Vec<_>>()
            .join(" · ");
        // ADR0366: the title names the AI tool, e.g. `[Codex] workspace · Reply completed`.
        let label = tool_label(&self.tool);
        let prefix = label.map(|label| format!("[{label}] ")).unwrap_or_default();
        let source = label
            .and_then(|label| self.name.strip_prefix(label)?.strip_prefix(" · "))
            .filter(|rest| !rest.trim().is_empty())
            .unwrap_or(&self.name);
        let name = shorten(
            source,
            80 - kind.chars().count() - 3 - prefix.chars().count(),
        );
        let name = if name.is_empty() {
            text::unknown_session_name(locale).to_owned()
        } else {
            name
        };
        NotificationContent {
            title: format!("{prefix}{name} · {kind}"),
            body: body(
                &self.project,
                snippet,
                kinds.contains(&AttentionKind::Failed),
                locale,
            ),
        }
    }
}

/// Product names are not translated; unknown tools keep a title without a tag.
fn tool_label(tool: &str) -> Option<&'static str> {
    vibe_protocol::ToolKind::parse(tool).map(vibe_protocol::ToolKind::label)
}

fn normalized(value: &str) -> impl Iterator<Item = char> + '_ {
    let value = value
        .trim_end_matches(|character: char| character.is_whitespace() || character.is_control());
    let mut space = true;
    value.chars().filter_map(move |character| {
        if character.is_whitespace() {
            if space {
                None
            } else {
                space = true;
                Some(' ')
            }
        } else if character.is_control() {
            None
        } else {
            space = false;
            Some(character)
        }
    })
}

fn shorten(value: &str, limit: usize) -> String {
    let mut characters: Vec<_> = normalized(value).take(limit + 1).collect();
    if characters.len() > limit {
        characters.truncate(limit - 1);
        characters.push('…');
    }
    characters
        .into_iter()
        .collect::<String>()
        .trim_end()
        .to_owned()
}

fn project_path(value: &str, locale: Locale) -> String {
    let text: String = normalized(value).collect();
    let characters: Vec<_> = text.trim_end().chars().collect();
    if characters.is_empty() {
        text::unknown_project_path(locale).into()
    } else if characters.len() <= 160 {
        characters.into_iter().collect()
    } else {
        characters[..80]
            .iter()
            .chain(std::iter::once(&'…'))
            .chain(characters[characters.len() - 79..].iter())
            .collect()
    }
}

fn body(project: &str, snippet: Option<&str>, failed: bool, locale: Locale) -> String {
    let snippet = snippet
        .map(|value| shorten(value, 100))
        .filter(|value| !value.is_empty());
    format!(
        "{}\n{}",
        project_path(project, locale),
        snippet.as_deref().unwrap_or_else(|| if failed {
            text::failed_without_reply(locale)
        } else {
            text::no_reply_snippet(locale)
        })
    )
}

pub(super) fn test_notification(locale: Locale) -> Notification {
    Notification {
        identity: None,
        title: text::test_title(locale).into(),
        body: body(
            text::test_project(locale),
            Some(text::test_snippet(locale)),
            false,
            locale,
        ),
        failure_only: false,
        without_failure: None,
    }
}

#[cfg(test)]
mod tests;
