//! Checks the password of the user with PAM, the login system of Linux.

use std::path::Path;
use std::sync::Arc;

use limes_common::{EventBus, EventSink, LockAuthBackend, PamLockAuth};
use limes_proto::{AuthFailure, AuthRequest, LimesEvent, PamMessageKind};

use super::Notes;

/// The rules for the lock screen.
pub const FILE: &str = "/etc/pam.d/limes";

pub fn is_configured() -> bool {
    Path::new(FILE).exists()
}

pub struct Pam {
    events: EventBus,
    /// PAM sends its messages to the notes of the present attempt.
    notes: Notes,
}

struct Sink(Notes);

impl EventSink for Sink {
    fn emit(&self, event: &LimesEvent) {
        if let LimesEvent::AuthPamMessage { kind, message, .. } = event
            && is_useful(*kind, message)
        {
            self.0.show(message);
        }
    }
}

/// The user sees the password field, so the text "Password:" does not help.
fn is_useful(kind: PamMessageKind, message: &str) -> bool {
    let message = message.trim().trim_end_matches(':').to_ascii_lowercase();
    kind != PamMessageKind::PromptEchoOff || !matches!(message.as_str(), "password" | "passphrase")
}

impl Pam {
    pub fn new() -> Self {
        let events = EventBus::new();
        let notes = Notes::default();
        events.subscribe(Arc::new(Sink(notes.clone())));
        Self { events, notes }
    }

    /// The notes that PAM writes.
    pub fn notes(&self) -> Notes {
        self.notes.clone()
    }

    pub fn check(&self, user: &str, password: String) -> Result<(), String> {
        let request = AuthRequest::new(user, password);
        let pam = PamLockAuth::with_events(Some(self.events.clone()));
        let result = pam.authenticate(&request);
        result.map(drop).map_err(|error| describe(&error))
    }
}

fn describe(error: &AuthFailure) -> String {
    match error {
        AuthFailure::InvalidCredentials => super::WRONG.into(),
        AuthFailure::LockedOut => "The account is locked.".into(),
        AuthFailure::BackendUnavailable(reason) => format!("PAM does not work: {reason}"),
        AuthFailure::Internal(reason) => format!("Cannot check the password: {reason}"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hides_only_the_question_for_the_password() {
        assert!(!is_useful(PamMessageKind::PromptEchoOff, "Password: "));
        assert!(is_useful(PamMessageKind::PromptEchoOff, "Token: "));
        assert!(is_useful(PamMessageKind::TextInfo, "Place your finger"));
    }
}
